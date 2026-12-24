//! RemoteType input-agent
//!
//! 一个极简的「字符注入」子进程。设计约束（见需求文档 4.3）：
//!   * 只从 stdin 逐行读取 JSON 指令，`\n` 分隔；
//!   * 支持 `type_text` / `backspace` / `hotkey` / `ping` / `focus` 指令；
//!   * 不含任何网络 / 业务逻辑；
//!   * 每条指令向 stdout 输出一行结果 JSON；
//!   * 解析失败或注入异常写 stderr，然后继续等待下一条指令（不退出）；
//!   * 长文本自动分片 + 片间延时，规避部分软件的丢字符问题；
//!   * 标点始终单独成片；可用环境变量 `RT_TYPE_CHUNK` / `RT_TYPE_GAP_MS`
//!     进一步缩小分片、拉大片间延时（微信等自绘输入框 + 中文输入法会把
//!     全角标点重复提交，见 `TypePacing`）；
//!   * 收到 SIGTERM / SIGINT 时安全退出。
//!   * 对齐模式（v0.3.0+）支持 `expect_focus` 校验：焦点漂移时拒绝注入
//!     并回 `focus_drift` + 当前焦点，让 Node 端暂停会话保护目标输入框。
//!     仅 Windows / Linux（X11）支持；macOS 暂时无法识别焦点，行为同旧版
//!     ——优雅降级，绝不因识别能力缺失而阻塞合法注入。
//!
//! 协议（Node -> Rust，stdin）:  {"action":"type_text","text":"..."}
//!       （Node -> Rust，stdin）:  {"action":"type_text","text":"...","enter_mode":"shift_enter"}
//!       （Node -> Rust，stdin）:  {"action":"backspace","count":N}
//!       （Node -> Rust，stdin）:  {"action":"hotkey","key":"return","modifiers":["shift"]}
//!       （Node -> Rust，stdin）:  {"action":"hotkey","key":"backspace","kind":"press"}
//!       （kind: 缺省 click 单击 / press 按下不松 / release 松开——press 后
//!        由 OS 键盘自动重复接管连发，如长按退格持续删除）
//!       （Node -> Rust，stdin）:  {"action":"mouse_move","dx":12,"dy":-5}
//!       （Node -> Rust，stdin）:  {"action":"mouse_button","button":"left","kind":"click"}
//!       （Node -> Rust，stdin）:  {"action":"mouse_scroll","dx":0,"dy":3}
//!       （Node -> Rust，stdin）:  {"action":"set_clipboard_image","data":"<base64 图片字节>","format":"jpeg|png"}
//!       （Node -> Rust，stdin）:  {"action":"set_clipboard_files","paths":["C:\\...\\a.txt"]}
//!       （Node -> Rust，stdin）:  {"action":"ping"}
//! 协议（Rust -> Node，stdout）: {"ok":true,"msg":"input complete"}
//!                               {"ok":true,"msg":"backspace complete","count":N}
//!                               {"ok":true,"msg":"hotkey complete","combo":"shift+return"}
//!                               {"ok":true,"msg":"mouse_move complete","dx":12,"dy":-5}
//!                               {"ok":true,"msg":"mouse_button complete","button":"left","kind":"click"}
//!                               {"ok":true,"msg":"mouse_scroll complete","dx":0,"dy":3}
//!                               {"ok":true,"msg":"clipboard image complete","bytes":N}
//!                               {"ok":true,"msg":"clipboard files complete","count":N}
//!                               {"ok":false,"msg":"reason"}
//!
//! 【剪贴板文件（v0.9.0+，文件模块·上传文件）】
//! ─────────────────────────────────────
//! * Windows 剪贴板里的「文件」是磁盘引用（CF_HDROP）而非字节——Node 侧
//!   先把收到的文件落盘到接收目录，本指令把绝对路径挂上剪贴板
//!   （见 clipboard_files.rs，DROPFILES + UTF-16 双 NUL 路径列表）。
//! * 仅 Windows 实现；其余平台回 ok:false 明确错误。
//!
//! 【剪贴板图片（v0.8.0+，文件模块·实时拍照）】
//! ─────────────────────────────────────
//! * Node 侧把分片重组完成的完整图片（base64，JPEG 或 PNG）经一条 stdin 指令
//!   送进来，Rust 侧按字节魔数嗅探真实格式（协议 format 声明仅作提示，手机端
//!   曾把图库 PNG 按 image/jpeg 发来）解码成 BGRA 像素后拼 CF_DIB 写入系统
//!   剪贴板（见 clipboard_image.rs，与 Ditto 的主粘贴路径同款）。图片写入是
//!   幂等动作，失败可整条重试。
//! * 仅 Windows 实现；其他平台回 ok:false 的明确错误，不静默成功。
//! * 大小防御：解码字节 ≤ 12MB、像素 ≤ 60MP，超限报错不写剪贴板。
//!
//! 【鼠标指令（v0.6.0+，触摸板模式）】
//! ─────────────────────────────────────
//! * mouse_move 是相对位移（Coordinate::Rel）。Windows 上 enigo 默认设置
//!   `windows_subject_to_mouse_speed_and_acceleration_level = false`，相对移动
//!   会在内部换算成绝对坐标下发，不受系统「提高指针精确度」加速度曲线干扰
//!   ——触摸板自己的加速度曲线（手机端）因此是唯一真相，双曲线叠加会失控。
//! * mouse_scroll 的 dx/dy 单位是「格」（滚轮 notch），enigo 语义正数 = 向下/
//!   向右（Windows win_impl 对 WHEEL_DELTA 取负、X11 xdo 映射 Button5/7，
//!   两端一致）。
//! * 鼠标指令与按键指令共用「宁少勿多」：失败不重试（失败的点击可能已实际
//!   送达，重试 = 双击），移动天然可丢（下一帧自愈）。
//!
//! 关于 enigo 版本：需求文档写的 0.1.30 不存在，本项目使用 0.6.1。
//! 0.6.x 的 API 为 `Enigo::new(&Settings::default())` + `Keyboard::text()`。
//! 实测（X11 + Xvfb + xev）确认 `text()` 可正确注入中文等 Unicode 字符。
//! 详见 docs/ENIGO_FINDINGS.md。
//!
//! 【重要】绕过 xkeysym 的 Unicode 映射缺陷
//! ────────────────────────────────────────
//! enigo 对 `Key::Unicode(c)` 会调用 `xkeysym::Keysym::from_char(c)`。
//! 而 xkeysym 0.2.1 的 KEYSYMTAB 里存在这样一条「历史遗留」映射：
//!
//!     CodePair { keysym: 0x04a1, ucs: 0x3002 }   // kana_fullstop 。 IDEOGRAPHIC FULL STOP
//!
//! 也就是说，**中文句号「。」(U+3002) 会被错误地映射成 0x04a1
//! (kana_fullstop，日文假名句点)**，而不是正确的 Unicode keysym 0x01003002。
//! 实测中「。」在目标窗口里变成错误字符或直接丢失。
//!
//! 由于「。」在中文写作里出现频率极高，这里通过一段自实现的注入逻辑绕过：
//! 对这类字符直接使用 enigo 的底层 `key(_, Direction)` 无解（同样走转换表），
//! 因此改为**逐字符发送 Unicode keysym**，并在发送前对已知错误表项做纠正。
//!
//! 具体做法见 `keysym_for_char()`：优先采用 X11 规范的
//! 「Unicode keysym = 0x01000000 + codepoint」编码，
//! 仅对确实需要传统 keysym 的字符（拉丁字母、常用标点）保留原表映射，
//! 从而彻底回避 KEYSYMTAB 中 U+3002 等错误条目。
//!
//! 【换行与组合键】
//! ────────────────
//! 「Enter=发送」的输入框（IM、部分 Web 聊天框）里，把 '\n' 当普通字符注入
//! 会被目标程序当成「发送」。因此 v0.5.0 起 type_text 支持 enter_mode：
//! '\n' 不再混入字符流，而是按段注入后在段间显式敲键：
//!   * "enter"       → 单击 Enter；
//!   * "shift_enter" → 按住 Shift 单击 Enter（多数 IM 的换行快捷键）；
//!   * 缺省 "raw"    → 维持旧行为，老客户端完全不受影响。
//!
//! 另提供独立的 hotkey 指令注入任意「修饰键 + 主键」组合（Ctrl+A、
//! Shift+Enter…）。时序：修饰键 Press → 小延时 → 主键 Click → 逆序 Release。
//! 与 backspace 同理，键事件失败不做重试：失败的按键可能实际已送达，
//! 重试有多发风险（聊天框里 = 误发消息），宁少勿多，由上层决定整条重发。
//!
//! 【按住原语】
//! ────────────────
//! hotkey 支持 kind=press / release 两段式：press（修饰键 Press → 主键
//! Press，均不松开）后由 OS 键盘自动重复接管连发——长按退格持续删除、
//! 重复延迟/重复率完全走系统键盘设置，与真实按住手感一致。release 信封
//! 只用来匹配主键名；松开时按按下时注册的修饰键集合逆序松干净，手机端
//! 漏带修饰键也不会卡键。安全性兜底：引擎在注册表里记录按住中的组合键，
//! 主循环每 200ms 检查，超过 HOTKEY_HOLD_TIMEOUT_MS 仍无 release（手机
//! 断线/崩溃）则强制松开——否则 OS 会一直重复按键（退格 = 一直删字）。

use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
// AtomicUsize 仅 unix 信号处理用到，其他平台不引入避免 unused 警告
#[cfg(unix)]
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde::Deserialize;
use serde_json::json;

#[cfg(windows)]
mod clipboard_files;
#[cfg(windows)]
mod clipboard_image;
mod focus;
mod vpad;

/// 注入引擎版本号：build.rs 从 client/package.json 读入（与 nx-rt 发布版本同步），
/// 读不到时回退 Cargo.toml 的 crate 版本。ping 应答和启动日志都会带上，
/// 供客户端 / doctor 显示「注入引擎：<path>（vX.Y.Z）」，识别 npx 缓存旧二进制。
const AGENT_VERSION: &str = env!("INPUT_AGENT_VERSION");

/// 单次注入的最大字符数。超过则分片，片间让出时间给目标程序的消息循环。
/// 取值偏小是刻意的：部分 IDE / 终端在一口气注入大量字符时会丢字。
/// 可用环境变量 RT_TYPE_CHUNK 覆盖（范围 1..=MAX_TYPE_CHUNK）。
const CHUNK_SIZE: usize = 32;
/// RT_TYPE_CHUNK 允许的上限：防环境变量写错把单片撑得过大。
const MAX_TYPE_CHUNK: usize = 256;
/// 分片之间的基础延时（毫秒）。
const CHUNK_DELAY_MS: u64 = 25;
/// 超过该长度的文本被认为「较长」，使用更高的片间延时。
const LONG_TEXT_THRESHOLD: usize = 400;
/// 长文本使用的片间延时（毫秒）。
const LONG_TEXT_DELAY_MS: u64 = 45;
/// RT_TYPE_GAP_MS 允许的上限（毫秒）：只拦明显写错的值，实际等待总量
/// 还受 MAX_PACING_SLEEP_MS 总预算约束。
const MAX_TYPE_GAP_MS: u64 = 5_000;
/// 单条 type_text 的片间等待总预算（毫秒）。长文本 + 小分片 + 自定义延时
/// 叠加时，等待总量不能撞上 Node 侧 30s 请求超时（30000ms）；预算用完后
/// 剩余分片不再 sleep（仍逐片注入）。留约 10s 给 enigo 注入与管道往返。
const MAX_PACING_SLEEP_MS: u64 = 20_000;
/// 环境变量：type_text 每片最多字符数（非标点连续段），缺省 CHUNK_SIZE。
const ENV_TYPE_CHUNK: &str = "RT_TYPE_CHUNK";
/// 环境变量：type_text 片间延时（毫秒），缺省按文本长度走 25/45ms 策略；
/// 显式设 0 = 不等待（标点仍然单独成片）。
const ENV_TYPE_GAP_MS: &str = "RT_TYPE_GAP_MS";
/// 单个分片注入失败时的重试次数。
const CHUNK_RETRY: usize = 3;
/// backspace 单条指令的最大次数上限（防御异常大值，10k 次 ≈ 足够清空任何合理文本）。
const BACKSPACE_MAX: usize = 10_000;
/// 相邻两次退格之间的延时（毫秒）：目标程序需要时间处理删除。
const BACKSPACE_DELAY_MS: u64 = 10;
/// 组合键里相邻按键事件之间的延时（毫秒）。
/// 修饰键按下 / 主键敲击 / 松开之间留出间隙：部分应用（Electron、IME
/// 活跃时）对同一毫秒内连发的键事件处理不稳。
const HOTKEY_DELAY_MS: u64 = 15;
/// hotkey 按住（kind=press）的兜底超时（毫秒）：手机断线/崩溃收不到
/// release 时，OS 自动重复会一直按键（退格 = 一直删字）。超过此时长
/// 主循环强制松开。取值远大于正常按住时长（OS 重复率 30 次/秒 × 20s
/// ≈ 600 次触发），只兜异常，不干扰正常长按。
const HOTKEY_HOLD_TIMEOUT_MS: u64 = 20_000;
/// 主循环无指令时的等待粒度（毫秒）：按住超时兜底的检查间隔，
/// 也是退出信号（running 标志）的响应延迟上界。
const HOLD_POLL_MS: u64 = 200;
/// mouse_move 单条指令 |dx|/|dy| 的上限。正常触摸板单帧增量远小于此；
/// 异常大值只可能是上游 bug 或恶意报文，截断防指针飞出屏幕。
const MOUSE_MOVE_MAX: i32 = 2000;
/// mouse_scroll 单条指令每个轴的格数上限（防御异常大值）。
const MOUSE_SCROLL_MAX: i32 = 30;

/// type_text 中 '\n' 的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EnterMode {
    /// 缺省：维持旧行为，'\n' 作为普通字符混在分片里由 enigo 处理。
    #[default]
    Raw,
    /// '\n' 处显式单击 Enter 键。
    Enter,
    /// '\n' 处敲 Shift+Enter：「Enter=发送」的输入框里换行的标准手法。
    ShiftEnter,
}

impl EnterMode {
    /// 解析 enter_mode 字段。未知取值报错而非静默回退——
    /// Node 侧拼错单词时宁可立即失败，也不能误以为换行已正确处理。
    fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("") | Some("raw") => Ok(Self::Raw),
            Some("enter") => Ok(Self::Enter),
            Some("shift_enter") => Ok(Self::ShiftEnter),
            Some(other) => Err(format!(
                "invalid enter_mode: {other:?} (expected raw | enter | shift_enter)"
            )),
        }
    }
}

/// 来自 Node 的指令。使用 `Option` 兜底可选字段。
///
/// `pub(crate)` 字段：vpad 子模块需要读取全部字段。
#[derive(Debug, Deserialize)]
pub(crate) struct Command {
    pub(crate) action: String,
    #[serde(default)]
    pub(crate) text: Option<String>,
    #[serde(default)]
    pub(crate) count: Option<usize>,
    /// 对齐模式：期望的焦点标识（首条成功注入的窗口）。与 `focus::current_focus()`
    /// 不符则拒绝注入，避免打进用户已经切走的输入框。空 / None = 不校验。
    /// v0.4.0 起校验逻辑停用（见 handle_line 的 type_text 分支），字段仅为
    /// 兼容旧版客户端的报文而保留，故允许 dead_code。
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) expect_focus: Option<String>,
    /// type_text：'\n' 的换行方式，见 `EnterMode`。缺省 raw（旧行为）。
    #[serde(default)]
    pub(crate) enter_mode: Option<String>,
    /// hotkey：主键名（"return" / "tab" / "a" / "f5" …），见 `parse_key_name`。
    #[serde(default)]
    pub(crate) key: Option<String>,
    /// hotkey：修饰键列表（shift / ctrl / alt / meta，顺序无关，别名见
    /// `parse_modifier_name`）。
    #[serde(default)]
    pub(crate) modifiers: Option<Vec<String>>,
    /// mouse_move / mouse_scroll：各轴增量（move 单位像素，scroll 单位格）。
    #[serde(default)]
    pub(crate) dx: Option<i32>,
    #[serde(default)]
    pub(crate) dy: Option<i32>,
    /// mouse_button：目标键（left / right / middle）。
    #[serde(default)]
    pub(crate) button: Option<String>,
    /// 动作（click / press / release）。mouse_button 必填；hotkey 可选——
    /// 缺省 click（旧客户端兼容），press / release 组成「按住」原语
    /// （见 HeldCombo 与 handle_line 的 hotkey 分支）。
    #[serde(default)]
    pub(crate) kind: Option<String>,
    // ── vpad_*（v0.7.0+ Windows 虚拟 Xbox 360 手柄）────────────────
    // 全部 `#[cfg(target_os = "windows")]`：这些字段是 Windows-only 协议
    // 表面（非 Windows 上 vpad.rs 只读 action 就返回「requires Windows」）。
    // 若不加 gate，Linux 编译会因 dead_code 报错——字段无处被读。
    // 非 Windows 客户端多传的 vpad_* 键会被 serde 静默忽略（本结构体未开
    // deny_unknown_fields），所以 wire 层依旧宽容。
    //
    // JSON 字段名沿用 Rust 字段名（vpad_ 前缀）——vpad_button 与 mouse_button
    // 这种碰撞没法用 serde rename 解决（同名冲突会让 rename 变 unreachable），
    // 直接用 vpad_ 前缀更直白。
    /// vpad_init：驱动 slot（1..=4，缺省 1）。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_slot: Option<u8>,
    /// vpad_release / vpad_button / vpad_axis / vpad_trigger / vpad_dpad：手柄标识。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_handle: Option<String>,
    /// vpad_button：按钮名（a/b/x/y/lb/rb/back/start/l3/r3/guide）。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_button: Option<String>,
    /// vpad_axis：轴名（lx/ly/rx/ry）。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_axis: Option<String>,
    /// vpad_trigger：扳机名（lt/rt）。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_trigger: Option<String>,
    /// vpad_dpad：方向（up/down/left/right/up_left/up_right/down_left/down_right/none）。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_dir: Option<String>,
    /// vpad_axis / vpad_trigger：数值。
    ///   axis ∈ [-1.0, 1.0]；trigger ∈ [0.0, 1.0]。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_value: Option<f64>,
    /// vpad_button：按键 true/false。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) vpad_value_bool: Option<bool>,
    /// set_clipboard_image：完整图片字节（base64 编码的 JPEG/PNG，v0.8.0+）。
    /// Windows-only 协议表面，cfg 门与 vpad_* / paths 字段同理（Linux 无处被读，
    /// 不加 gate 会 dead_code 报错）。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) data: Option<String>,
    /// set_clipboard_image：图片格式声明（jpeg / png）。仅作提示——引擎按
    /// 字节魔数嗅探真实格式解码，声明与实际不符时以字节为准。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) format: Option<String>,
    /// set_clipboard_files：待复制的绝对路径列表（v0.9.0+ 文件上传）。
    /// Windows-only 协议表面，cfg 门与 vpad_* 字段同理（Linux 无处被读，
    /// 不加 gate 会 dead_code 报错）。
    #[cfg(target_os = "windows")]
    #[serde(default)]
    pub(crate) paths: Option<Vec<String>>,
}

/// 注入前的焦点校验。
/// v0.4.0 起废弃：用户切焦点时直接注入到当前焦点（不再有 drift 拒绝）。
/// 保留函数体以备未来重新引入校验逻辑（比如按应用白名单、按进程等）。
#[allow(dead_code)]
fn check_focus(expect: &Option<String>) -> Option<String> {
    let expected = expect.as_deref()?;
    if expected.is_empty() {
        return None;
    }
    match focus::current_focus() {
        Some(cur) if cur != expected => Some(cur),
        _ => None,
    }
}

/// 向 stdout 写一行 JSON 结果。
/// stdout 是本进程的协议通道，必须立即 flush，否则 Node 侧会等到超时。
fn emit(value: serde_json::Value) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let line = serde_json::to_string(&value)
        .unwrap_or_else(|_| String::from(r#"{"ok":false,"msg":"serialize error"}"#));
    let _ = writeln!(lock, "{}", line);
    let _ = lock.flush();
}

/// 向 stderr 打印一条诊断日志（不影响协议通道）。
fn log_err(msg: &str) {
    let stderr = io::stderr();
    let mut lock = stderr.lock();
    let _ = writeln!(lock, "[input-agent] {}", msg);
    let _ = lock.flush();
}

/// 判断某个字符是否应被丢弃。
///
/// 换行与制表符保留（语音文本里通常是有效分隔）；其余 Unicode 控制字符
/// 属于不可见字符，既无输入价值，也可能触发目标程序的特殊行为。
fn is_droppable(c: char) -> bool {
    match c {
        '\n' | '\t' => false,
        _ => c.is_control(),
    }
}

/// 创建 Enigo 实例。
///
/// `fast_text` 在 X11 上不可用（enigo 会返回 None 并自动回退到逐字符
/// `key(Key::Unicode(c), Click)`），因此 `text()` 对中文同样有效。
fn new_enigo() -> Result<Enigo, String> {
    // open_prompt_to_get_permissions 仅在 macOS 有意义，默认 true 已是所需行为。
    let settings = Settings::default();
    Enigo::new(&settings).map_err(|e| format!("enigo init failed: {e}"))
}

/// 懒初始化并复用 Enigo 连接。
///
/// 每次新建会重新建立 X11 连接（较慢），而长时间存活本身是安全的。
/// 若实例不可用（如注入过程中连接失效），上层会销毁实例并在下一条指令重建。
fn ensure_enigo(slot: &mut Option<Enigo>) -> Result<&mut Enigo, String> {
    if slot.is_none() {
        *slot = Some(new_enigo()?);
    }
    Ok(slot.as_mut().expect("enigo just initialized"))
}

/// 按文本总长度选择片间延时（毫秒）。
fn chunk_delay_ms(total: usize) -> u64 {
    if total > LONG_TEXT_THRESHOLD {
        LONG_TEXT_DELAY_MS
    } else {
        CHUNK_DELAY_MS
    }
}

/// type_text 的节流配置（v0.9.8+）。
///
/// 背景：微信等自绘输入框在中文输入法开启时，连续注入全角标点会被重复
/// 提交一次（`，在` → `，，在`、`？不` → `？？不`，公开的 PC 微信自动化
/// 实践也记录过「SendInput 逐字符中文被 IME 干扰，符号重复」）。标点始终
/// 单独成片（见 `split_pieces`），前后各隔一次片间延时；特殊机器上还可用
/// 环境变量进一步放慢：
///   * `RT_TYPE_CHUNK=4`   非标点连续段每片最多 4 个字；
///   * `RT_TYPE_GAP_MS=10` 片间等 10ms（覆盖 25/45ms 自适应策略）。
///
/// 两个变量只在进程启动时读一次（Node spawn 子进程时继承环境变量）。
/// 缺省行为：分片大小与延时沿用旧版（32 字 / 25/45ms），仅新增标点独立成片。
#[derive(Debug, Clone, Copy)]
struct TypePacing {
    /// 非标点连续段每片的最大字符数（≥1）。
    chunk_size: usize,
    /// 片间延时覆盖值；None = 沿用 25/45ms 的长文本自适应策略。
    gap_ms: Option<u64>,
}

impl TypePacing {
    /// 默认配置：与旧版分片大小/延时一致，仅额外启用标点独立成片。
    fn defaults() -> Self {
        Self {
            chunk_size: CHUNK_SIZE,
            gap_ms: None,
        }
    }

    /// 从环境变量读取配置。非法值不致命：打印告警并回退默认值，注入不中断。
    fn from_env() -> Self {
        let (cfg, warnings) = Self::from_values(
            std::env::var(ENV_TYPE_CHUNK).ok().as_deref(),
            std::env::var(ENV_TYPE_GAP_MS).ok().as_deref(),
        );
        for w in warnings {
            log_err(&w);
        }
        cfg
    }

    /// 纯函数版本（便于单测）：None / 空串视为未设置。
    fn from_values(chunk: Option<&str>, gap: Option<&str>) -> (Self, Vec<String>) {
        let mut cfg = Self::defaults();
        let mut warnings = Vec::new();

        if let Some(raw) = chunk.map(str::trim).filter(|s| !s.is_empty()) {
            match raw.parse::<usize>() {
                Ok(n) if (1..=MAX_TYPE_CHUNK).contains(&n) => cfg.chunk_size = n,
                Ok(n) => warnings.push(format!(
                    "{ENV_TYPE_CHUNK}={n} 超出范围 (1..={MAX_TYPE_CHUNK})，沿用默认 {CHUNK_SIZE}"
                )),
                Err(_) => warnings.push(format!(
                    "{ENV_TYPE_CHUNK}={raw:?} 不是正整数，沿用默认 {CHUNK_SIZE}"
                )),
            }
        }

        if let Some(raw) = gap.map(str::trim).filter(|s| !s.is_empty()) {
            match raw.parse::<u64>() {
                Ok(n) if n <= MAX_TYPE_GAP_MS => cfg.gap_ms = Some(n),
                Ok(n) => warnings.push(format!(
                    "{ENV_TYPE_GAP_MS}={n} 超出范围 (0..={MAX_TYPE_GAP_MS})，沿用默认片间延时"
                )),
                Err(_) => warnings.push(format!(
                    "{ENV_TYPE_GAP_MS}={raw:?} 不是非负整数，沿用默认片间延时"
                )),
            }
        }

        (cfg, warnings)
    }

    /// 本条文本实际使用的片间延时：环境变量优先，否则走旧的按长度自适应。
    fn gap_for(&self, total_chars: usize) -> u64 {
        self.gap_ms.unwrap_or_else(|| chunk_delay_ms(total_chars))
    }
}

/// 单条 type_text 的片间等待预算：累计等待超过 MAX_PACING_SLEEP_MS 后
/// 不再 sleep（分片注入照常进行）。防「5000 字 × 4 字/片 + 10ms」这类
/// 组合把一条指令拖过 Node 侧 30s 请求超时。
struct PacingBudget {
    remaining_ms: u64,
}

impl PacingBudget {
    fn new() -> Self {
        Self {
            remaining_ms: MAX_PACING_SLEEP_MS,
        }
    }

    /// 等待 min(ms, 剩余预算)；不等待时直接返回。
    fn sleep(&mut self, ms: u64) {
        let wait = ms.min(self.remaining_ms);
        if wait > 0 {
            thread::sleep(Duration::from_millis(wait));
            self.remaining_ms -= wait;
        }
    }
}

/// 判断字符是否属于「标点」：全角 CJK 标点、通用标点与 ASCII 标点。
///
/// 这些字符在注入时单独成片（见 `split_pieces`）。微信等自绘输入框在
/// 中文输入法开启时会把全角标点重复提交一次；独立成片并前后隔开延时，
/// 让标点不与相邻文字挤在同一次 SendInput / 同一批 WM_CHAR 里。
fn is_punctuation(c: char) -> bool {
    let cp = c as u32;
    c.is_ascii_punctuation()
        || matches!(
            cp,
            0x00B7                       // · 间隔号
            | 0x2010..=0x2027            // — – ‘ ’ “ ” … • 等通用标点
            | 0x2030..=0x205E            // ‰ ′ ″ ※ ‼ 等
            | 0x3001..=0x3003            // 、 。 〃
            | 0x3008..=0x3011            // 〈 〉 《 》 「 」 『 』 【 】
            | 0x3014..=0x301F            // 〔 〕 〖 〗 〜 〝 〞 〟 等
            | 0x3030 | 0x303D | 0x30FB   // 〰 〽 ・
            | 0xFE10..=0xFE19            // 竖排标点
            | 0xFE30..=0xFE4F            // CJK 兼容形式
            | 0xFF01..=0xFF0F            // ！ ＂ ＃ ＄ ％ ＆ ＇ （ ） ＊ ＋ ， － ． ／
            | 0xFF1A..=0xFF20            // ： ； ＜ ＝ ＞ ？ ＠
            | 0xFF3B..=0xFF40            // ［ ＼ ］ ＾ ＿ ｀
            | 0xFF5B..=0xFF65            // ｛ ｜ ｝ ～ ｟ ｠ ｡ ｢ ｣ ､ ･
        )
}

/// 把一段已过滤的文本切成注入片：
///   * 标点字符单独成片（连续多个标点也各占一片，`！！` → `！` + `！`）；
///   * 其余连续文字按 `chunk_size` 切分。
///
/// 返回的片按顺序拼接即原文；空输入返回空 Vec。
fn split_pieces(chars: &[char], chunk_size: usize) -> Vec<String> {
    let chunk_size = chunk_size.max(1);
    let mut pieces = Vec::new();
    let mut buf = String::new();
    let mut buf_len = 0usize;

    for &c in chars {
        if is_punctuation(c) {
            if !buf.is_empty() {
                pieces.push(std::mem::take(&mut buf));
                buf_len = 0;
            }
            pieces.push(c.to_string());
            continue;
        }
        buf.push(c);
        buf_len += 1;
        if buf_len >= chunk_size {
            pieces.push(std::mem::take(&mut buf));
            buf_len = 0;
        }
    }
    if !buf.is_empty() {
        pieces.push(buf);
    }
    pieces
}

/// 注入单个分片（≤ CHUNK_SIZE 个字符），失败重试 CHUNK_RETRY 次。
/// 文本重试是安全的：enigo 报错通常意味着该片根本没送达。
fn type_piece(enigo: &mut Enigo, piece: &str, delay_ms: u64, offset: usize) -> Result<(), String> {
    let mut attempt = 0;
    loop {
        match enigo.text(piece) {
            Ok(()) => return Ok(()),
            Err(e) => {
                attempt += 1;
                if attempt >= CHUNK_RETRY {
                    return Err(format!(
                        "inject failed at offset {offset} after {attempt} attempts: {e}"
                    ));
                }
                log_err(&format!(
                    "chunk at offset {offset} failed ({e}), retry {attempt}/{CHUNK_RETRY}"
                ));
                thread::sleep(Duration::from_millis(delay_ms * 2));
            }
        }
    }
}

/// 执行一次文本注入。返回注入的字符数。
fn type_text(
    enigo: &mut Enigo,
    raw: &str,
    mode: EnterMode,
    pacing: &TypePacing,
) -> Result<usize, String> {
    match mode {
        EnterMode::Raw => type_text_raw(enigo, raw, pacing),
        EnterMode::Enter | EnterMode::ShiftEnter => type_text_keyed_enter(enigo, raw, mode, pacing),
    }
}

/// 旧版路径：'\n' 作为普通字符混在分片里注入（标点仍单独成片）。
fn type_text_raw(enigo: &mut Enigo, raw: &str, pacing: &TypePacing) -> Result<usize, String> {
    // 1) 过滤不可见控制字符
    let cleaned: String = raw.chars().filter(|c| !is_droppable(*c)).collect();
    if cleaned.is_empty() {
        return Err("empty text after filtering".to_string());
    }

    let chars: Vec<char> = cleaned.chars().collect();
    let total = chars.len();
    let delay_ms = pacing.gap_for(total);
    let pieces = split_pieces(&chars, pacing.chunk_size);
    let mut budget = PacingBudget::new();

    // 2) 分片注入：标点独立成片，其余按 chunk_size 切
    let mut injected = 0usize;
    for (i, piece) in pieces.iter().enumerate() {
        type_piece(enigo, piece, delay_ms, injected)?;

        injected += piece.chars().count();
        // 最后一片不必再等；总等待受预算约束，长文本不会撞 30s 请求超时
        if i + 1 < pieces.len() {
            budget.sleep(delay_ms);
        }
    }

    log_err(&format!(
        "typed {total} chars (pieces={}, chunk={}, delay={}ms, isolate_punct=true)",
        pieces.len(),
        pacing.chunk_size,
        delay_ms
    ));
    Ok(total)
}

/// 显式敲键的换行路径：按 '\n' 切段，段内沿用分片注入，段间 `inject_enter`。
///
/// 连续多个 '\n' 会产生空段 → 对应「空行」，正好是预期语义；
/// 只包含换行的指令（如 text="\n"）也合法：不输入字符、仅敲换行键。
fn type_text_keyed_enter(
    enigo: &mut Enigo,
    raw: &str,
    mode: EnterMode,
    pacing: &TypePacing,
) -> Result<usize, String> {
    let segments: Vec<&str> = raw.split('\n').collect();
    let last = segments.len() - 1;
    let delay_ms = pacing.gap_for(raw.chars().filter(|c| !is_droppable(*c)).count());
    let mut budget = PacingBudget::new();

    let mut injected = 0usize;
    let mut piece_count = 0usize;
    for (i, segment) in segments.iter().enumerate() {
        // 逐段过滤：'\n' 已是分隔符，不会进入任何段
        let cleaned: String = segment.chars().filter(|c| !is_droppable(*c)).collect();
        let chars: Vec<char> = cleaned.chars().collect();
        let pieces = split_pieces(&chars, pacing.chunk_size);
        piece_count += pieces.len();

        for (j, piece) in pieces.iter().enumerate() {
            type_piece(enigo, piece, delay_ms, injected)?;

            injected += piece.chars().count();
            // 段内片间照常让出时间；段尾由下面的敲键动作自然停顿，不再额外等待
            if j + 1 < pieces.len() {
                budget.sleep(delay_ms);
            }
        }

        if i < last {
            inject_enter(enigo, mode)?;
        }
    }

    log_err(&format!(
        "typed {injected} chars + {last} enter(s) (mode={mode:?}, pieces={piece_count}, chunk={}, delay={}ms, isolate_punct=true)",
        pacing.chunk_size,
        delay_ms
    ));
    Ok(injected)
}

/// 敲一次换行键；ShiftEnter 模式先按住 Shift 再敲 Return。
///
/// 与 backspace 同理不做重试：失败的按键可能实际已送达目标程序，
/// 重试会造成多发（聊天框里 = 误发消息）。宁少勿多，由上层决定整条重发。
/// 无论主键结果如何都必须松开 Shift——卡死的修饰键会污染后续所有输入。
fn inject_enter(enigo: &mut Enigo, mode: EnterMode) -> Result<(), String> {
    if mode != EnterMode::ShiftEnter {
        return enigo
            .key(Key::Return, Direction::Click)
            .map_err(|e| format!("enter failed: {e}"));
    }

    enigo
        .key(Key::Shift, Direction::Press)
        .map_err(|e| format!("press shift failed: {e}"))?;
    thread::sleep(Duration::from_millis(HOTKEY_DELAY_MS));

    let result = enigo
        .key(Key::Return, Direction::Click)
        .map_err(|e| format!("enter failed: {e}"));

    if let Err(e) = enigo.key(Key::Shift, Direction::Release) {
        // 松开失败说明底层连接已坏：上报让上层丢弃实例重建
        //（Enigo 的 Drop 也会兜底松开按住的键）
        let msg = format!("release shift failed: {e}");
        log_err(&msg);
        return Err(msg);
    }
    thread::sleep(Duration::from_millis(HOTKEY_DELAY_MS));

    result
}

/// 防御性收敛 backspace 次数：缺失按 0 处理，超上限截断。
fn clamp_backspace_count(count: Option<usize>) -> usize {
    count.unwrap_or(0).min(BACKSPACE_MAX)
}

/// 执行 N 次退格（relay 对齐模式的删除原语）。
///
/// 不做重试：重试会导致多删（宁少勿多，上层 mirror 会自愈）。
/// 返回实际发送的退格次数。
fn backspace_n(enigo: &mut Enigo, count: usize) -> Result<usize, String> {
    for i in 0..count {
        enigo
            .key(Key::Backspace, Direction::Click)
            .map_err(|e| format!("backspace {}/{} failed: {e}", i + 1, count))?;
        if i + 1 < count {
            thread::sleep(Duration::from_millis(BACKSPACE_DELAY_MS));
        }
    }
    log_err(&format!("sent {count} backspaces"));
    Ok(count)
}

/// hotkey 主键名 → enigo Key。命名风格贴近 W3C KeyboardEvent 的常用小写
/// 叫法，Node 侧可直接透传。字母 / 数字走 Key::Unicode——修饰键组合下
/// 行为正确（如 Ctrl + "a" = 全选）。
fn parse_key_name(name: &str) -> Result<Key, String> {
    match name {
        "return" | "enter" => Ok(Key::Return),
        "tab" => Ok(Key::Tab),
        "escape" | "esc" => Ok(Key::Escape),
        "backspace" => Ok(Key::Backspace),
        "delete" | "del" => Ok(Key::Delete),
        "space" => Ok(Key::Space),
        // 注意：不映射 "insert"——enigo 0.6.1 的 Key::Insert 仅 Windows/Linux 有，
        // macOS 侧编译直接报 E0599；当前也无任何调用方使用。
        "home" => Ok(Key::Home),
        "end" => Ok(Key::End),
        "pageup" => Ok(Key::PageUp),
        "pagedown" => Ok(Key::PageDown),
        "up" => Ok(Key::UpArrow),
        "down" => Ok(Key::DownArrow),
        "left" => Ok(Key::LeftArrow),
        "right" => Ok(Key::RightArrow),
        other => {
            if let Some(key) = function_key(other) {
                return Ok(key);
            }
            // 单字符：字母 / 数字 / 常用符号，统一小写。
            // 想要大写请走 modifiers:["shift"]，而不是传 "A"。
            let mut chars = other.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if c.is_ascii_graphic() {
                    return Ok(Key::Unicode(c.to_ascii_lowercase()));
                }
            }
            Err(format!("unknown hotkey key: {other:?}"))
        }
    }
}

/// "f1".."f12" → 功能键。显式枚举而非算术转换：enigo 的 Key 没有数值语义。
fn function_key(name: &str) -> Option<Key> {
    let n: usize = name.strip_prefix('f')?.parse().ok()?;
    Some(match n {
        1 => Key::F1,
        2 => Key::F2,
        3 => Key::F3,
        4 => Key::F4,
        5 => Key::F5,
        6 => Key::F6,
        7 => Key::F7,
        8 => Key::F8,
        9 => Key::F9,
        10 => Key::F10,
        11 => Key::F11,
        12 => Key::F12,
        _ => return None,
    })
}

/// hotkey 修饰键名 → enigo Key。提供常用别名，Node 侧可直接透传
/// KeyboardEvent 里的叫法。
fn parse_modifier_name(name: &str) -> Result<Key, String> {
    match name {
        "shift" => Ok(Key::Shift),
        "ctrl" | "control" => Ok(Key::Control),
        "alt" | "option" => Ok(Key::Alt),
        "meta" | "cmd" | "win" | "super" => Ok(Key::Meta),
        other => Err(format!("unknown hotkey modifier: {other:?}")),
    }
}

/// 当前按住中的 hotkey（kind=press 时注册，release / 超时兜底时注销）。
///
/// 修饰键集合以按下那一刻的信封为准：release 信封只用来匹配主键名，
/// 松开时按注册集合逆序松干净——手机端 release 漏带修饰键也不会卡死
/// 修饰键。`started` 供主循环超时兜底判断。
struct HeldCombo {
    main: Key,
    /// 主键名（规范化小写）。与 `main` 并存是因为 release 匹配按名字做，
    /// 不依赖 enigo Key 的 PartialEq。
    main_name: String,
    modifiers: Vec<Key>,
    started: Instant,
}

/// 按下不松开（kind=press）：修饰键依次按下 → 主键按下。
///
/// 修饰键留待 release / 超时兜底松开；主键按下后由 OS 键盘自动重复
/// 接管连发（重复延迟 / 重复率走系统键盘设置），引擎不再参与。
/// 任一步失败即返回 Err：调用方丢弃实例，Drop 兜底松开已按下的键。
fn hold_combo(enigo: &mut Enigo, main: Key, modifiers: &[Key]) -> Result<(), String> {
    for m in modifiers {
        enigo
            .key(*m, Direction::Press)
            .map_err(|e| format!("press modifier failed: {e}"))?;
        thread::sleep(Duration::from_millis(HOTKEY_DELAY_MS));
    }
    enigo
        .key(main, Direction::Press)
        .map_err(|e| format!("hotkey press failed: {e}"))
}

/// 松开一次按住（kind=release）：主键先松 → 修饰键逆序后松。
///
/// 修饰键松开失败必须上报（比主键失败更严重：卡死的修饰键会污染
/// 后续所有输入），调用方会丢弃实例让 Enigo 的 Drop 兜底。
fn release_combo(enigo: &mut Enigo, main: Key, modifiers: &[Key]) -> Result<(), String> {
    enigo
        .key(main, Direction::Release)
        .map_err(|e| format!("hotkey release failed: {e}"))?;
    thread::sleep(Duration::from_millis(HOTKEY_DELAY_MS));

    for m in modifiers.iter().rev() {
        if let Err(e) = enigo.key(*m, Direction::Release) {
            return Err(format!("release modifier failed: {e}"));
        }
        thread::sleep(Duration::from_millis(HOTKEY_DELAY_MS));
    }
    Ok(())
}

/// 注入一次组合键（kind=click）：修饰键依次按下 → 主键单击 → 修饰键逆序松开。
///
/// 修饰键松开失败必须上报（比主键失败更严重：卡死的修饰键会污染
/// 后续所有输入），Enigo 的 Drop 亦会兜底松键。
fn press_combo(enigo: &mut Enigo, main: Key, modifiers: &[Key]) -> Result<(), String> {
    for m in modifiers {
        enigo
            .key(*m, Direction::Press)
            .map_err(|e| format!("press modifier failed: {e}"))?;
        thread::sleep(Duration::from_millis(HOTKEY_DELAY_MS));
    }

    let result = enigo
        .key(main, Direction::Click)
        .map_err(|e| format!("hotkey click failed: {e}"));

    for m in modifiers.iter().rev() {
        if let Err(e) = enigo.key(*m, Direction::Release) {
            let msg = format!("release modifier failed: {e}");
            log_err(&msg);
            return Err(msg);
        }
        thread::sleep(Duration::from_millis(HOTKEY_DELAY_MS));
    }

    result
}

/// mouse_button 的目标键名 → enigo Button。
fn parse_mouse_button(name: &str) -> Result<Button, String> {
    match name {
        "left" => Ok(Button::Left),
        "right" => Ok(Button::Right),
        "middle" => Ok(Button::Middle),
        other => Err(format!("unknown mouse button: {other:?}")),
    }
}

/// mouse_button 的动作名 → enigo 方向。
fn parse_button_kind(name: &str) -> Result<Direction, String> {
    match name {
        "click" => Ok(Direction::Click),
        "press" => Ok(Direction::Press),
        "release" => Ok(Direction::Release),
        other => Err(format!("unknown mouse button kind: {other:?}")),
    }
}

/// 防御性收敛 mouse_move 增量：缺失按 0 处理，超限截断。
fn clamp_mouse_delta(v: Option<i32>) -> i32 {
    v.unwrap_or(0).clamp(-MOUSE_MOVE_MAX, MOUSE_MOVE_MAX)
}

/// 防御性收敛 mouse_scroll 格数：缺失按 0 处理，超限截断。
fn clamp_scroll_ticks(v: Option<i32>) -> i32 {
    v.unwrap_or(0).clamp(-MOUSE_SCROLL_MAX, MOUSE_SCROLL_MAX)
}

/// 执行一次相对移动（像素）。
///
/// 不做重试：移动天然可丢，下一帧增量自愈；重试反而放大滞后。
fn mouse_move(enigo: &mut Enigo, dx: i32, dy: i32) -> Result<(), String> {
    enigo
        .move_mouse(dx, dy, Coordinate::Rel)
        .map_err(|e| format!("mouse_move failed: {e}"))
}

/// 注入一次鼠标按键动作（click / press / release）。
///
/// 不做重试（与 hotkey 同理）：失败的点击可能已实际送达，重试 = 误双击。
fn mouse_button(enigo: &mut Enigo, button: Button, kind: Direction) -> Result<(), String> {
    enigo
        .button(button, kind)
        .map_err(|e| format!("mouse_button failed: {e}"))
}

/// 滚动滚轮（单位：格，正数 = 向下 / 向右）。
///
/// 垂直与水平分开注入（目标程序对两轴的处理常常不同）；单轴为 0 时跳过，
/// 避免向只支持垂直滚动的老程序发无意义的 HWHEEL。
fn mouse_scroll(enigo: &mut Enigo, dx: i32, dy: i32) -> Result<(), String> {
    if dy != 0 {
        enigo
            .scroll(dy, Axis::Vertical)
            .map_err(|e| format!("mouse_scroll vertical failed: {e}"))?;
    }
    if dx != 0 {
        enigo
            .scroll(dx, Axis::Horizontal)
            .map_err(|e| format!("mouse_scroll horizontal failed: {e}"))?;
    }
    Ok(())
}

/// 处理 set_clipboard_image：base64 图片（JPEG/PNG）→ CF_DIB 写入系统剪贴板。
///
/// 参数全部先校验、后解码，无效指令不触碰剪贴板。写剪贴板是幂等动作
/// （与按键注入的「宁少勿多」相反），失败可整条重试。format 声明只做
/// 枚举校验（拦明显乱来的调用方），真实格式由字节魔数决定。
#[cfg(windows)]
fn handle_clipboard_image(cmd: &Command) {
    let Some(data) = cmd.data.as_deref().filter(|s| !s.is_empty()) else {
        let msg = "set_clipboard_image requires data (base64 jpeg/png)";
        log_err(msg);
        emit(json!({ "ok": false, "msg": msg }));
        return;
    };
    let format = cmd
        .format
        .as_deref()
        .unwrap_or("jpeg")
        .trim()
        .to_ascii_lowercase();
    if format != "jpeg" && format != "jpg" && format != "png" {
        let msg = format!("unsupported image format: {format:?} (expected jpeg/png)");
        log_err(&msg);
        emit(json!({ "ok": false, "msg": msg }));
        return;
    }

    match clipboard_image::set_image(data) {
        Ok(n) => emit(json!({ "ok": true, "msg": "clipboard image complete", "bytes": n })),
        Err(reason) => {
            log_err(&reason);
            emit(json!({ "ok": false, "msg": reason }));
        }
    }
}

/// 非 Windows 平台的占位实现：明确报错，绝不静默成功。
#[cfg(not(windows))]
fn handle_clipboard_image(cmd: &Command) {
    let _ = cmd;
    let msg = "set_clipboard_image is only implemented on Windows";
    log_err(msg);
    emit(json!({ "ok": false, "msg": msg }));
}

/// 处理 set_clipboard_files：把绝对路径列表以 CF_HDROP 挂上剪贴板
/// （v0.9.0+ 文件上传）。Node 侧负责把分片重组的字节先落盘到接收目录，
/// 本指令只做「复制引用」——与资源管理器里复制文件同语义。
#[cfg(windows)]
fn handle_clipboard_files(cmd: &Command) {
    let Some(paths) = cmd.paths.as_ref().filter(|p| !p.is_empty()) else {
        let msg = "set_clipboard_files requires paths (non-empty array)";
        log_err(msg);
        emit(json!({ "ok": false, "msg": msg }));
        return;
    };

    match clipboard_files::set_clipboard_files(paths) {
        Ok(()) => emit(json!({
            "ok": true, "msg": "clipboard files complete", "count": paths.len()
        })),
        Err(reason) => {
            log_err(&reason);
            emit(json!({ "ok": false, "msg": reason }));
        }
    }
}

/// 非 Windows 平台的占位实现：明确报错，绝不静默成功。
#[cfg(not(windows))]
fn handle_clipboard_files(cmd: &Command) {
    let _ = cmd;
    let msg = "set_clipboard_files is only implemented on Windows";
    log_err(msg);
    emit(json!({ "ok": false, "msg": msg }));
}

/// 处理单条指令。所有错误都转成结果 JSON，保证主循环不因单条指令退出。
/// `hold` 为当前按住中的 hotkey 注册表（kind=press 注册，主循环据此兜底）。
fn handle_line(
    line: &str,
    enigo: &mut Option<Enigo>,
    vpad: &mut Option<vpad::VPadState>,
    hold: &mut Option<HeldCombo>,
    pacing: &TypePacing,
) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return; // 空行直接忽略
    }

    let cmd: Command = match serde_json::from_str(trimmed) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("invalid json: {e}");
            log_err(&msg);
            emit(json!({ "ok": false, "msg": msg }));
            return;
        }
    };

    match cmd.action.as_str() {
        "type_text" => {
            // v0.4.0 起去掉焦点校验：用户手动切焦点时直接注入到当前焦点（alignment
            // 安全网被有意关闭）。expect_focus 字段保留兼容旧版客户端，忽略即可。
            // enter_mode 先于 Enigo 初始化校验：参数错误不值得付出建连成本。
            let mode = match EnterMode::parse(cmd.enter_mode.as_deref()) {
                Ok(m) => m,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };
            let text = cmd.text.unwrap_or_default();

            let instance = match ensure_enigo(enigo) {
                Ok(e) => e,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            match type_text(instance, &text, mode, pacing) {
                Ok(n) => emit(json!({ "ok": true, "msg": "input complete", "chars": n })),
                Err(reason) => {
                    log_err(&reason);
                    // 注入失败可能意味着底层连接已损坏，丢弃实例以便下条重建
                    *enigo = None;
                    emit(json!({ "ok": false, "msg": reason }));
                }
            }
        }
        "backspace" => {
            let count = clamp_backspace_count(cmd.count);
            if count == 0 {
                emit(json!({ "ok": true, "msg": "backspace complete", "count": 0 }));
                return;
            }

            let instance = match ensure_enigo(enigo) {
                Ok(e) => e,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            match backspace_n(instance, count) {
                Ok(n) => emit(json!({ "ok": true, "msg": "backspace complete", "count": n })),
                Err(reason) => {
                    log_err(&reason);
                    *enigo = None;
                    emit(json!({ "ok": false, "msg": reason }));
                }
            }
        }
        "hotkey" => {
            // 任意「修饰键 + 主键」组合：Ctrl+A 全选、Shift+Enter 换行等。
            // 参数全部先解析、后建连，无效指令不产生任何按键。
            let key_name = cmd.key.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let Some(key_name) = key_name else {
                let msg = "hotkey requires key";
                log_err(msg);
                emit(json!({ "ok": false, "msg": msg }));
                return;
            };
            let key_name = key_name.to_ascii_lowercase();

            let mut mod_names: Vec<String> = Vec::new();
            let mut modifiers: Vec<Key> = Vec::new();
            for name in cmd.modifiers.unwrap_or_default() {
                let norm = name.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    continue;
                }
                match parse_modifier_name(&norm) {
                    Ok(k) => {
                        mod_names.push(norm);
                        modifiers.push(k);
                    }
                    Err(msg) => {
                        log_err(&msg);
                        emit(json!({ "ok": false, "msg": msg }));
                        return;
                    }
                }
            }

            let main_key = match parse_key_name(&key_name) {
                Ok(k) => k,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            // kind：click（缺省，兼容旧客户端）/ press / release。press+release
            // 组成「按住」原语：press 按下后 OS 自动重复接管连发（长按退格持续
            // 删除），release 结束；与 mouse_button 共用 parse_button_kind。
            let dir = match cmd.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None => Direction::Click,
                Some(k) => match parse_button_kind(&k.to_ascii_lowercase()) {
                    Ok(d) => d,
                    Err(msg) => {
                        log_err(&msg);
                        emit(json!({ "ok": false, "msg": msg }));
                        return;
                    }
                },
            };

            let instance = match ensure_enigo(enigo) {
                Ok(e) => e,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            let combo_label = if mod_names.is_empty() {
                key_name.clone()
            } else {
                format!("{}+{}", mod_names.join("+"), key_name)
            };

            let result = match dir {
                Direction::Press => {
                    // 同键重复按住（异常报文/手抖连点）：先松掉旧的再按新的。
                    // 注册表只留最新一条，不先松旧的会让更早的按键永久卡住
                    // （只能等超时兜底）。
                    if let Some(old) = hold.take() {
                        let _ = release_combo(instance, old.main, &old.modifiers);
                    }
                    match hold_combo(instance, main_key, &modifiers) {
                        Ok(()) => {
                            *hold = Some(HeldCombo {
                                main: main_key,
                                main_name: key_name.clone(),
                                modifiers,
                                started: Instant::now(),
                            });
                            Ok(())
                        }
                        Err(reason) => Err(reason),
                    }
                }
                Direction::Release => {
                    // 匹配注册表：主键名一致 → 按按下时注册的修饰键集合松干净
                    //（release 信封漏带修饰键也能完整松开）；不一致 / 注册表为空
                    //（如引擎重启后 release 单独到达）→ 按信封盲松，多余 keyup
                    // 无副作用。注册表不匹配时保留原注册（它仍真实按住中，
                    // 超时兜底仍然有效）。
                    let matched = match hold.as_ref() {
                        Some(h) if h.main_name == key_name => Some((h.main, h.modifiers.clone())),
                        _ => None,
                    };
                    let result = match &matched {
                        Some((main, mods)) => release_combo(instance, *main, mods),
                        None => release_combo(instance, main_key, &modifiers),
                    };
                    if matched.is_some() {
                        *hold = None;
                    }
                    result
                }
                _ => press_combo(instance, main_key, &modifiers),
            };

            match result {
                Ok(()) => emit(json!({
                    "ok": true,
                    "msg": "hotkey complete",
                    "combo": combo_label
                })),
                Err(reason) => {
                    log_err(&reason);
                    *enigo = None;
                    emit(json!({ "ok": false, "msg": reason }));
                }
            }
        }
        "mouse_move" => {
            let dx = clamp_mouse_delta(cmd.dx);
            let dy = clamp_mouse_delta(cmd.dy);
            if dx == 0 && dy == 0 {
                // 零位移是触摸板合批后的常态（抖动抵消），不是错误
                emit(json!({ "ok": true, "msg": "mouse_move complete", "dx": 0, "dy": 0 }));
                return;
            }

            let instance = match ensure_enigo(enigo) {
                Ok(e) => e,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            match mouse_move(instance, dx, dy) {
                Ok(()) => emit(json!({
                    "ok": true, "msg": "mouse_move complete", "dx": dx, "dy": dy
                })),
                Err(reason) => {
                    log_err(&reason);
                    *enigo = None;
                    emit(json!({ "ok": false, "msg": reason }));
                }
            }
        }
        "mouse_button" => {
            // 参数全部先解析、后建连，无效指令不产生任何点击。
            let Some(button) = cmd
                .button
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                let msg = "mouse_button requires button";
                log_err(msg);
                emit(json!({ "ok": false, "msg": msg }));
                return;
            };
            let Some(kind) = cmd.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                let msg = "mouse_button requires kind";
                log_err(msg);
                emit(json!({ "ok": false, "msg": msg }));
                return;
            };
            let button = match parse_mouse_button(&button.to_ascii_lowercase()) {
                Ok(b) => b,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };
            let kind = match parse_button_kind(&kind.to_ascii_lowercase()) {
                Ok(k) => k,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            let instance = match ensure_enigo(enigo) {
                Ok(e) => e,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            match mouse_button(instance, button, kind) {
                Ok(()) => emit(json!({
                    "ok": true, "msg": "mouse_button complete",
                    "button": format!("{button:?}").to_ascii_lowercase(),
                })),
                Err(reason) => {
                    log_err(&reason);
                    *enigo = None;
                    emit(json!({ "ok": false, "msg": reason }));
                }
            }
        }
        "mouse_scroll" => {
            let dx = clamp_scroll_ticks(cmd.dx);
            let dy = clamp_scroll_ticks(cmd.dy);
            if dx == 0 && dy == 0 {
                emit(json!({ "ok": true, "msg": "mouse_scroll complete", "dx": 0, "dy": 0 }));
                return;
            }

            let instance = match ensure_enigo(enigo) {
                Ok(e) => e,
                Err(msg) => {
                    log_err(&msg);
                    emit(json!({ "ok": false, "msg": msg }));
                    return;
                }
            };

            match mouse_scroll(instance, dx, dy) {
                Ok(()) => emit(json!({
                    "ok": true, "msg": "mouse_scroll complete", "dx": dx, "dy": dy
                })),
                Err(reason) => {
                    log_err(&reason);
                    *enigo = None;
                    emit(json!({ "ok": false, "msg": reason }));
                }
            }
        }
        // ── vpad_*（v0.7.0+ Windows 虚拟 Xbox 360 手柄）────────────────
        // 单个 arm 覆盖所有 vpad_* action；具体解析与执行都在
        // `vpad::dispatch` 内（详情见 src/vpad.rs 模块顶部注释）。
        // 非 Windows：vpad::dispatch 对 status / list 走 stub 返平台，
        // 其他动作返 `vpad requires Windows`。
        "vpad_init" | "vpad_release" | "vpad_release_all" | "vpad_button" | "vpad_axis"
        | "vpad_trigger" | "vpad_dpad" | "vpad_list" | "vpad_status" => {
            match vpad::dispatch(vpad, &cmd) {
                Ok(value) => emit(value),
                Err(msg) => {
                    log_err(&msg);
                    // 失败时保留 vpad state（不是致命错误——下一条 vpad_* 仍可走 init 重试）；
                    // 与 enigo 失败时 *enigo = None 不同，因为 vpad 状态是累积手柄表。
                    emit(json!({ "ok": false, "msg": msg }));
                }
            }
        }
        "set_clipboard_image" => handle_clipboard_image(&cmd),
        "set_clipboard_files" => handle_clipboard_files(&cmd),
        "ping" => {
            // 心跳指令：仅用于 Node 侧判断子进程是否卡死。proto 告知协议代数：
            // 2 = hotkey 支持 kind 按住原语；旧引擎无此字段（按 1 处理），
            // Node 客户端据此把 press 降级为单击、release 跳过。
            // 注意：这里不构造 Enigo，避免在无图形环境下心跳也失败。
            emit(json!({
                "ok": true,
                "msg": "pong",
                "proto": 2,
                "version": AGENT_VERSION
            }));
        }
        "focus" => {
            // 旧版焦点轮询指令的兼容保留：v0.4.0 客户端不再调用此 action，
            // 但若旧版客户端连上来，回 ok 让其健康检查过——查询返回 null 也无害
            emit(json!({ "ok": true, "focus": focus::current_focus() }));
        }
        other => {
            let msg = format!("unknown action: {other}");
            log_err(&msg);
            emit(json!({ "ok": false, "msg": msg }));
        }
    }
}

/// 注册 SIGTERM / SIGINT 处理：置位运行标志，让主循环自然退出。
///
/// 刻意不引入 `ctrlc` / `signal-hook` 依赖，直接用 libc `signal()`，
/// 保持二进制体积最小、依赖最少。
#[cfg(unix)]
fn install_signal_handlers(flag: Arc<AtomicBool>) {
    static FLAG_PTR: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn on_signal(_sig: i32) {
        let ptr = FLAG_PTR.load(Ordering::SeqCst) as *const AtomicBool;
        if !ptr.is_null() {
            let flag = unsafe { &*ptr };
            flag.store(true, Ordering::SeqCst);
        }
    }

    let raw = Arc::into_raw(flag) as usize;
    FLAG_PTR.store(raw, Ordering::SeqCst);

    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    unsafe {
        signal(SIGTERM, on_signal as *const () as usize);
        signal(SIGINT, on_signal as *const () as usize);
    }
}

#[cfg(not(unix))]
fn install_signal_handlers(_flag: Arc<AtomicBool>) {
    // Windows 下由 Node 侧关闭 stdin / TerminateProcess 处理，无需额外逻辑。
}

fn main() {
    let running = Arc::new(AtomicBool::new(true));
    install_signal_handlers(running.clone());

    // stdin 阻塞读搬进独立线程，主循环用带超时的 channel 收行：
    // 按住中的 hotkey（kind=press）在没有新指令时也能被超时兜底检查到，
    // 退出信号的响应延迟也从「下一条指令到达时」收紧到 HOLD_POLL_MS。
    let (line_tx, line_rx) = mpsc::channel::<Option<String>>();
    thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let send = match line {
                Ok(l) => line_tx.send(Some(l)),
                Err(_) => line_tx.send(None), // 读错误 ≈ 管道关闭，通知主循环退出
            };
            if send.is_err() {
                break; // 主循环已退出
            }
        }
        // 正常 EOF（父进程关闭管道）也通知主循环退出
        let _ = line_tx.send(None);
    });

    log_err(&format!(
        "input-agent v{AGENT_VERSION} started, waiting for commands on stdin"
    ));

    // 文本注入节流配置：环境变量只在启动时读一次（子进程继承 Node 进程环境）。
    let pacing = TypePacing::from_env();
    log_err(&format!(
        "type pacing: chunk={}, gap={}, isolate_punct=true",
        pacing.chunk_size,
        pacing
            .gap_ms
            .map_or_else(|| "auto(25/45ms)".to_string(), |n| format!("{n}ms"))
    ));

    let mut enigo: Option<Enigo> = None;
    let mut vpad: Option<vpad::VPadState> = None;
    // 按住中的 hotkey 注册表：kind=press 注册、release 注销，
    // 超时兜底（手机断线收不到 release 时强制松开，防 OS 无限重复按键）。
    let mut hold: Option<HeldCombo> = None;

    loop {
        if !running.load(Ordering::SeqCst) {
            log_err("termination signal received, exiting");
            break;
        }

        // 按住超时兜底：先取出注册再松，松开失败（底层连接已坏）才丢实例，
        // Drop 兜底松键；实例本就不可用（上一条指令失败已置 None）时
        // 注册表清掉即可——新指令会重建实例。
        let expired = hold
            .as_ref()
            .is_some_and(|h| h.started.elapsed() >= Duration::from_millis(HOTKEY_HOLD_TIMEOUT_MS));
        if expired {
            log_err(&format!(
                "hotkey hold exceeded {HOTKEY_HOLD_TIMEOUT_MS}ms without release, auto-releasing"
            ));
            let held = hold.take();
            let mut release_failed = false;
            if let (Some(instance), Some(h)) = (enigo.as_mut(), held.as_ref()) {
                if release_combo(instance, h.main, &h.modifiers).is_err() {
                    release_failed = true;
                }
            }
            if release_failed {
                enigo = None;
            }
        }

        match line_rx.recv_timeout(Duration::from_millis(HOLD_POLL_MS)) {
            Ok(Some(l)) => handle_line(&l, &mut enigo, &mut vpad, &mut hold, &pacing),
            Ok(None) => {
                log_err("stdin closed, exiting");
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // reader 线程异常消亡（且未发出 EOF 哨兵）：无法再收指令，退出
                log_err("stdin reader gone, exiting");
                break;
            }
        }
    }

    // 释放 Enigo：其 Drop 会松开仍按住的按键，避免遗留按键状态。
    drop(enigo);
    // 释放所有 vpad：每个 PadEntry 的 Drop 会调 Xbox360Wired 的 unplug，
    // 避免进程退出时残留虚拟手柄残留进「设备与打印机」（ViGEmBus 文档说明
    // "process is killed 状态下不会自动 unplug"）。
    // 仅 Windows drop：非 Windows 上 VPadState 是不含字段的 ZST，不实现
    // Drop，drop() 无意义——clippy dropping_copy_types 会报错（-D warnings）。
    #[cfg(target_os = "windows")]
    drop(vpad);
    log_err("input-agent stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backspace_count_defaults_to_zero_when_missing() {
        assert_eq!(clamp_backspace_count(None), 0);
    }

    #[test]
    fn backspace_count_passes_through_normal_values() {
        assert_eq!(clamp_backspace_count(Some(1)), 1);
        assert_eq!(clamp_backspace_count(Some(BACKSPACE_MAX)), BACKSPACE_MAX);
    }

    #[test]
    fn backspace_count_caps_absurd_values() {
        assert_eq!(clamp_backspace_count(Some(usize::MAX)), BACKSPACE_MAX);
        assert_eq!(clamp_backspace_count(Some(999_999)), BACKSPACE_MAX);
    }

    #[test]
    fn command_parses_backspace_action() {
        let cmd: Command =
            serde_json::from_str(r#"{"action":"backspace","count":42}"#).expect("parse ok");
        assert_eq!(cmd.action, "backspace");
        assert_eq!(clamp_backspace_count(cmd.count), 42);
    }

    #[test]
    fn command_parses_without_optional_fields() {
        let cmd: Command = serde_json::from_str(r#"{"action":"ping"}"#).expect("parse ok");
        assert_eq!(cmd.action, "ping");
        assert!(cmd.text.is_none());
        assert!(cmd.count.is_none());
    }

    // ── enter_mode ──────────────────────────────────────────────────────

    #[test]
    fn enter_mode_defaults_to_raw() {
        assert_eq!(EnterMode::parse(None), Ok(EnterMode::Raw));
        assert_eq!(EnterMode::parse(Some("")), Ok(EnterMode::Raw));
        assert_eq!(EnterMode::parse(Some("raw")), Ok(EnterMode::Raw));
    }

    #[test]
    fn enter_mode_parses_keyed_variants() {
        assert_eq!(EnterMode::parse(Some("enter")), Ok(EnterMode::Enter));
        assert_eq!(
            EnterMode::parse(Some("shift_enter")),
            Ok(EnterMode::ShiftEnter)
        );
    }

    #[test]
    fn enter_mode_rejects_unknown_values() {
        // 常见拼写错误必须报错而不是静默回退，否则换行会打进「发送」
        for bad in ["shift+enter", "shiftenter", "Shift_Enter", "newline"] {
            assert!(EnterMode::parse(Some(bad)).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn command_parses_enter_mode() {
        let cmd: Command = serde_json::from_str(
            r#"{"action":"type_text","text":"a\nb","enter_mode":"shift_enter"}"#,
        )
        .expect("parse ok");
        assert_eq!(cmd.enter_mode.as_deref(), Some("shift_enter"));
    }

    // ── hotkey 键名解析 ─────────────────────────────────────────────────

    #[test]
    fn key_names_map_to_enigo_keys() {
        assert_eq!(parse_key_name("return"), Ok(Key::Return));
        assert_eq!(parse_key_name("enter"), Ok(Key::Return));
        assert_eq!(parse_key_name("esc"), Ok(Key::Escape));
        assert_eq!(parse_key_name("pageup"), Ok(Key::PageUp));
        assert_eq!(parse_key_name("up"), Ok(Key::UpArrow));
        assert_eq!(parse_key_name("f12"), Ok(Key::F12));
        assert_eq!(parse_key_name("space"), Ok(Key::Space));
    }

    #[test]
    fn single_chars_map_to_unicode_keys() {
        assert_eq!(parse_key_name("a"), Ok(Key::Unicode('a')));
        // 大写字母统一归一化为小写：大写语义交给 shift 修饰键表达
        assert_eq!(parse_key_name("A"), Ok(Key::Unicode('a')));
        assert_eq!(parse_key_name("5"), Ok(Key::Unicode('5')));
    }

    #[test]
    fn key_names_reject_unknown() {
        // "shift" 是修饰键不是主键
        assert!(parse_key_name("shift").is_err());
        assert!(parse_key_name("f13").is_err());
        assert!(parse_key_name("").is_err());
        assert!(parse_key_name("foobar").is_err());
    }

    #[test]
    fn modifier_names_map_with_aliases() {
        assert_eq!(parse_modifier_name("shift"), Ok(Key::Shift));
        assert_eq!(parse_modifier_name("ctrl"), Ok(Key::Control));
        assert_eq!(parse_modifier_name("control"), Ok(Key::Control));
        assert_eq!(parse_modifier_name("option"), Ok(Key::Alt));
        assert_eq!(parse_modifier_name("win"), Ok(Key::Meta));
        assert_eq!(parse_modifier_name("cmd"), Ok(Key::Meta));
    }

    #[test]
    fn hotkey_kind_defaults_to_click_when_absent() {
        // 缺省（旧客户端报文）：kind 缺失 → hotkey 分支按 Click 处理
        let cmd: Command =
            serde_json::from_str(r#"{"action":"hotkey","key":"backspace"}"#).expect("parse ok");
        assert_eq!(cmd.kind, None);
    }

    #[test]
    fn hotkey_kind_parses_press_and_release() {
        // 与 mouse_button 共用同一动作白名单（click/press/release）
        for raw in ["press", "release", "click"] {
            let payload = format!(r#"{{"action":"hotkey","key":"backspace","kind":"{raw}"}}"#);
            let cmd: Command = serde_json::from_str(&payload).expect("parse ok");
            assert_eq!(cmd.kind.as_deref(), Some(raw), "kind={raw}");
            assert!(parse_button_kind(raw).is_ok(), "kind={raw} 应过白名单");
        }
        // 大小写归一在 handle_line 内做：这里确认原值原样进结构体
        let cmd: Command =
            serde_json::from_str(r#"{"action":"hotkey","key":"backspace","kind":"PRESS"}"#)
                .expect("parse ok");
        assert_eq!(cmd.kind.as_deref(), Some("PRESS"));
    }

    #[test]
    fn modifier_names_reject_unknown() {
        assert!(parse_modifier_name("return").is_err());
        assert!(parse_modifier_name("hyper").is_err());
    }

    #[test]
    fn command_parses_hotkey_fields() {
        let cmd: Command =
            serde_json::from_str(r#"{"action":"hotkey","key":"return","modifiers":["shift"]}"#)
                .expect("parse ok");
        assert_eq!(cmd.key.as_deref(), Some("return"));
        assert_eq!(cmd.modifiers, Some(vec!["shift".to_string()]));
    }

    // ── 鼠标指令 ────────────────────────────────────────────────────────

    #[test]
    fn mouse_delta_defaults_to_zero_when_missing() {
        assert_eq!(clamp_mouse_delta(None), 0);
        assert_eq!(clamp_mouse_delta(Some(12)), 12);
        assert_eq!(clamp_mouse_delta(Some(-12)), -12);
    }

    #[test]
    fn mouse_delta_caps_absurd_values() {
        assert_eq!(clamp_mouse_delta(Some(i32::MAX)), MOUSE_MOVE_MAX);
        assert_eq!(clamp_mouse_delta(Some(i32::MIN)), -MOUSE_MOVE_MAX);
    }

    #[test]
    fn scroll_ticks_default_and_cap() {
        assert_eq!(clamp_scroll_ticks(None), 0);
        assert_eq!(clamp_scroll_ticks(Some(3)), 3);
        assert_eq!(
            clamp_scroll_ticks(Some(MOUSE_SCROLL_MAX + 1)),
            MOUSE_SCROLL_MAX
        );
        assert_eq!(clamp_scroll_ticks(Some(-999)), -MOUSE_SCROLL_MAX);
    }

    #[test]
    fn mouse_buttons_map_to_enigo() {
        assert_eq!(parse_mouse_button("left"), Ok(Button::Left));
        assert_eq!(parse_mouse_button("right"), Ok(Button::Right));
        assert_eq!(parse_mouse_button("middle"), Ok(Button::Middle));
        assert!(parse_mouse_button("back").is_err());
        assert!(parse_mouse_button("").is_err());
    }

    #[test]
    fn mouse_button_kinds_map_to_directions() {
        assert_eq!(parse_button_kind("click"), Ok(Direction::Click));
        assert_eq!(parse_button_kind("press"), Ok(Direction::Press));
        assert_eq!(parse_button_kind("release"), Ok(Direction::Release));
        assert!(parse_button_kind("double").is_err());
        assert!(parse_button_kind("").is_err());
    }

    #[test]
    fn command_parses_mouse_actions() {
        let mv: Command =
            serde_json::from_str(r#"{"action":"mouse_move","dx":12,"dy":-5}"#).expect("parse ok");
        assert_eq!(mv.dx, Some(12));
        assert_eq!(mv.dy, Some(-5));

        let click: Command =
            serde_json::from_str(r#"{"action":"mouse_button","button":"right","kind":"click"}"#)
                .expect("parse ok");
        assert_eq!(click.button.as_deref(), Some("right"));
        assert_eq!(click.kind.as_deref(), Some("click"));

        let scroll: Command =
            serde_json::from_str(r#"{"action":"mouse_scroll","dy":3}"#).expect("parse ok");
        assert_eq!(scroll.dx, None);
        assert_eq!(scroll.dy, Some(3));
    }

    // ── 剪贴板图片（字段为 windows-only 表面，测试同门）────────────────────

    #[test]
    #[cfg(windows)]
    fn command_parses_clipboard_image_action() {
        let cmd: Command = serde_json::from_str(
            r#"{"action":"set_clipboard_image","data":"aGVsbG8=","format":"jpeg"}"#,
        )
        .expect("parse ok");
        assert_eq!(cmd.data.as_deref(), Some("aGVsbG8="));
        assert_eq!(cmd.format.as_deref(), Some("jpeg"));
    }

    #[test]
    #[cfg(windows)]
    fn command_clipboard_image_fields_optional() {
        // format 缺省 = jpeg；data 缺失由 handler 报错
        let cmd: Command =
            serde_json::from_str(r#"{"action":"set_clipboard_image","data":"aGVsbG8="}"#)
                .expect("parse ok");
        assert_eq!(cmd.format, None);
    }

    // ── 版本号（build.rs 从 client/package.json 注入）────────────────────

    #[test]
    fn agent_version_is_embedded() {
        // 版本号来自 client/package.json（x.y.z），不能是空串/回退占位
        assert!(!AGENT_VERSION.is_empty());
        assert!(
            AGENT_VERSION
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit()),
            "AGENT_VERSION={AGENT_VERSION}"
        );
        assert!(AGENT_VERSION.contains('.'), "AGENT_VERSION={AGENT_VERSION}");
    }

    // ── 文本注入节流（标点独立成片 + RT_TYPE_CHUNK / RT_TYPE_GAP_MS）──────

    #[test]
    fn punctuation_detection_covers_cjk_and_ascii() {
        for c in [
            '，', '。', '？', '！', '、', '；', '：', '（', '）', '《', '》', '“', '”', '…', '—',
            '·', ',', '?', '!', '.', '(', ')', ':', ';',
        ] {
            assert!(is_punctuation(c), "{c:?} 应判为标点");
        }
        // 汉字 / 字母 / 数字 / 空白 / 〇（U+3007 是数字零，不是标点）都不算标点
        for c in ['字', 'a', 'Z', '1', ' ', '\n', '\t', '〇', '々'] {
            assert!(!is_punctuation(c), "{c:?} 不应判为标点");
        }
    }

    #[test]
    fn split_pieces_isolates_every_punctuation() {
        // 微信场景复现句：chunk=4 时标点各自独立成片
        let chars: Vec<char> = "测试一下，在打字可以吗？不能使用？".chars().collect();
        assert_eq!(
            split_pieces(&chars, 4),
            vec!["测试一下", "，", "在打字可", "以吗", "？", "不能使用", "？"]
        );
    }

    #[test]
    fn split_pieces_consecutive_punctuation_each_own_piece() {
        let chars: Vec<char> = "你好！！世界".chars().collect();
        assert_eq!(split_pieces(&chars, 32), vec!["你好", "！", "！", "世界"]);

        // 开头 / 结尾的标点同样独立
        let chars: Vec<char> = "，开头和结尾，".chars().collect();
        assert_eq!(split_pieces(&chars, 32), vec!["，", "开头和结尾", "，"]);
    }

    #[test]
    fn split_pieces_respects_chunk_size_for_text_only() {
        let chars: Vec<char> = "abcdefghij".chars().collect();
        assert_eq!(split_pieces(&chars, 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(
            split_pieces(&chars, 1),
            vec!["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
        );
        assert!(split_pieces(&[], 4).is_empty());
    }

    #[test]
    fn split_pieces_preserves_text_when_joined() {
        let text = "测试一下，在打字可以吗？不能使用？\n第二行，带标点。";
        let chars: Vec<char> = text.chars().collect();
        let pieces = split_pieces(&chars, 4);
        assert_eq!(pieces.concat(), text);
        // 多字符片里绝不能混入标点
        for p in &pieces {
            if p.chars().count() > 1 {
                assert!(p.chars().all(|c| !is_punctuation(c)), "片中含标点: {p:?}");
            }
        }
    }

    #[test]
    fn pacing_defaults_match_legacy() {
        let (cfg, warnings) = TypePacing::from_values(None, None);
        assert!(warnings.is_empty());
        assert_eq!(cfg.chunk_size, CHUNK_SIZE);
        assert_eq!(cfg.gap_ms, None);
        // 缺省沿用旧策略：短文本 25ms，长文本 45ms
        assert_eq!(cfg.gap_for(27), CHUNK_DELAY_MS);
        assert_eq!(cfg.gap_for(LONG_TEXT_THRESHOLD), CHUNK_DELAY_MS);
        assert_eq!(cfg.gap_for(LONG_TEXT_THRESHOLD + 1), LONG_TEXT_DELAY_MS);
    }

    #[test]
    fn pacing_env_overrides_chunk_and_gap() {
        // 特殊机器推荐组合：RT_TYPE_CHUNK=4 RT_TYPE_GAP_MS=10
        let (cfg, warnings) = TypePacing::from_values(Some("4"), Some("10"));
        assert!(warnings.is_empty());
        assert_eq!(cfg.chunk_size, 4);
        assert_eq!(cfg.gap_ms, Some(10));
        // 覆盖值不受长文本自适应策略影响
        assert_eq!(cfg.gap_for(5000), 10);
    }

    #[test]
    fn pacing_env_zero_gap_is_valid() {
        let (cfg, warnings) = TypePacing::from_values(Some(" 4 "), Some("0"));
        assert!(warnings.is_empty());
        assert_eq!(cfg.chunk_size, 4);
        assert_eq!(cfg.gap_ms, Some(0));
        assert_eq!(cfg.gap_for(27), 0);
    }

    #[test]
    fn pacing_env_invalid_values_fall_back_with_warning() {
        let (cfg, warnings) = TypePacing::from_values(Some("0"), Some("-1"));
        assert_eq!(cfg.chunk_size, CHUNK_SIZE);
        assert_eq!(cfg.gap_ms, None);
        assert_eq!(warnings.len(), 2);

        let (cfg, warnings) = TypePacing::from_values(Some("abc"), Some("1.5"));
        assert_eq!(cfg.chunk_size, CHUNK_SIZE);
        assert_eq!(cfg.gap_ms, None);
        assert_eq!(warnings.len(), 2);

        // 超过上限同样回退默认
        let (cfg, warnings) = TypePacing::from_values(Some("999"), Some("6000"));
        assert_eq!(cfg.chunk_size, CHUNK_SIZE);
        assert_eq!(cfg.gap_ms, None);
        assert_eq!(warnings.len(), 2);

        // 空串 / 纯空白视为未设置，不告警
        let (cfg, warnings) = TypePacing::from_values(Some(""), Some("  "));
        assert_eq!(cfg.chunk_size, CHUNK_SIZE);
        assert_eq!(cfg.gap_ms, None);
        assert!(warnings.is_empty());
    }
}
