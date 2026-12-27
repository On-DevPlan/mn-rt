# Changelog

所有对外发布的版本变更记录。版本号即 npm 包 `nx-rt` 的版本，与 git tag
（`v<版本>`）和 GitHub Release 三者同步（发版流程见 README「发布」一节）。

本文件自 v0.6.1 起维护；此前版本由 git tag / commit 历史回溯补录。

## [0.9.13] — 2026-12-27

### feat(rt-align): 新增重放协议能力（replay：不清理、整段再输出一遍）

手机端「重放」按钮偏好关时要求「不清理电脑已有内容，直接把当前内容再输出一遍」，
但全文快照与 mirror 等值时 diff 为 no-op（发等值快照 PC 什么都不做）。两端配合新增
重放协议能力：

- **协议**：快照明文新增可选字段 `replay: true`（严格布尔；非布尔值忽略并告警，
  按普通快照处理）。fr 偏好关点重放时只发一条 `replay:true` 的完整文本快照，
  不再先发空快照清 mirror。
- **rt-align**：收到 `replay:true` 时不做 `planTransition` diff / 不回删，直接对
  目标框整段 `type` 全文（只 emit `type` + `commit`，无 `backspace`），等于在 PC
  当前内容后面再追加一份副本；commit 后 `mirror = 原 mirror + text`（enter 模式
  句尾 `\n` 发送清空则归零），保证 mirror 仍是已注入内容的真实模型。仍按会话 seq
  去重、可连续点击重复追加；busy 期间到达的排队到当前批次 commit 后按序执行，
  失败走既有重试；空文本重放只回 ACK。
- **不改普通快照路径**：无 `replay` 字段的普通快照仍按 mirror → desired 最小 diff
  走，等值仍 no-op；seq 去重与 7ebb140 对齐修复、0.9.9 引擎版本上报、0.9.10 doctor
  修正全部保留。
- **纯 JS 变更**：Rust 源码未改动，捆绑引擎不重建（继续上报 v0.9.12 构建版本）；
  旧 PC（< 0.9.13）忽略未知 `replay` 字段退化为普通快照（安全 no-op）。
- 测试：`client/test/unit.js` 新增 7 条（普通等值快照 no-op、replay 整段追加与
  mirror=原+文本、mirror 不同时也只追加不回删、replay seq 去重/连续点击/后续普通
  diff、busy 排队、enter 换行归零、非布尔忽略 + 空文本 ACK）；`npm test` 188 通过。

## [0.9.12] — 2026-12-27

### revert(input-agent): 回退 0.9.8 标点独立成片（微信适配版）

0.9.11 之后仍复现「输入重复 / 整句全量重打 / Enter 前重放 / 标点或空格触发重复」，
owner 拍板回退 0.9.8 的标点独立成片改动（commit `9da2131`），恢复 v0.9.7 的注入行为：

- **回退内容**：`split_pieces` 不再按全角 CJK 标点 / 通用标点 / ASCII 标点切分独立成片；
  去掉 `TypePacing` / `PacingBudget` 与 `RT_TYPE_CHUNK` / `RT_TYPE_GAP_MS` 环境变量、
  `type pacing` / `pieces/isolate_punct` 日志；`type_text` / `type_text_keyed_enter`
  恢复为连续文本按 `CHUNK_SIZE`（32 字）分片 + 25/45ms 自适应片间延时。
- **保留后续有效改动**：0.9.9 引擎版本上报（`build.rs` / `AGENT_VERSION` / ping `version` /
  启动日志版本）、0.9.10 doctor 版本口径修正、0.9.11（7ebb140）rt-align 对齐修复
  （退格热键回退 mirror / 发送归零后 seq 去重 / mirror 清洗口径）全部保留。
- **捆绑引擎刷新**：win32-x64 / linux-x64 二进制由回退后源码经 CI MSVC 产物重建，
  启动日志不再有 `type pacing` / `pieces` / `isolate_punct`，ping 仍上报版本号。
- 测试：`cargo test` 与 `cd client && npm test` 全过。

## [0.9.11] — 2026-12-27

### fix(client): 对齐失准——退格热键推进 mirror / 发送归零后 seq 去重 / mirror 文本归一化

手机端反馈「输入完全无法对齐：点击删除会多删几个字、输入 enter 会重放几个字符、
输入时还会清理并删除之前的内容」。排查确认不是 v0.9.8 的标点独立成片（`split_pieces`
拼接即原文，只影响注入节奏），而是 fr #38「空框退格 → backspace 热键」撞上 PC 侧
mirror 盲区，另有两处既有缺口叠加放大：

- **纯退格热键回退 mirror 末位 grapheme**：fr 输入框可见文本为空时按退格会发
  `hotkey:["backspace"]`（click、无修饰键）真实删掉 PC 目标框 1 个 grapheme，但
  `rt-align` 把 hotkey 当纯事件、mirror 不跟进。手机快速删空（防抖空快照尚未发出）
  时热键先到，mirror 仍记旧全文 → 下一条快照按旧长度 diff 出过多 backspace，删到
  本次输入之外甚至之前的内容；随后继续输入便出现「清理之前的 / 溢出 / 重放」。
  现在：无修饰键 click backspace 立即回退 mirror 末位 grapheme（`graphemes` 粒度，
  组合字符整簇算 1 个）；busy 期间到达的先计数，在 `commitApplied` / `commitFailed` /
  看门狗里、重算下一批计划之前统一兑现。按住 `press` 只按 1 个估算并标
  `mirrorUncertain`（OS 自动重复次数不可知）；带修饰键的退格与 `delete` 删除量不可知，
  不猜着推进只标 uncertain 告警。
- **发送模式归零后仍按 seq 去重**：`commitApplied` 在 enter 模式句尾 `\n` 时把
  `desiredText` 置 null 与手机端清空对齐；旧去重条件 `seq <= desiredSeq && desiredText !== null`
  在归零后失效，迟到 / 重发的旧 seq 快照会被按 `mirror=''` 整条重新注入（重放几个字符）。
  改为会话内只按 `seq <= desiredSeq` 去重（换 sid 仍重置 seq 域）。
- **mirror 记录与注入同口径的清洗文本**：`sanitize(text, { keepWhitespace: true,
  maxLength })` 的结果同时作为 `desiredText` / mirror（去零宽字符、统一 `\r\n`、
  按 `maxTextLength` 截断），此前 mirror 存原文而实际注入的是清洗后文本，含零宽 /
  CRLF / 超长时二者永久差几个字符，后续删改必错位。`RtAlignSession` 新增
  `maxTextLength` 选项，`bin/index.js` 传入 `cfg.maxTextLength`。
- 测试：`client/test/unit.js` 新增 8 条（退格热键回退 grapheme / 组合字符整簇、
  busy 传递延、按住与修饰键 uncertain、目标框模型验证空框退格 + 未同步快照不删前缀
  哨兵、清洗归一化、maxTextLength 截断、发送归零后旧 seq 去重）。`npm test` 181 通过。
- 本次为纯 JS 变更，捆绑引擎不重建（继续上报 v0.9.9 构建版本）。

## [0.9.10] — 2026-12-24

### fix(client): serve 启动日志显示引擎版本 + doctor 版本展示口径修正

0.9.9 的引擎版本握手探测打在 debug 级，默认 info 级下 `serve` 启动输出里完全看不到
（实测 `npx nx-rt@latest serve` 只有「注入引擎已就绪」路径，无版本号）。

- **AgentManager**：握手探测改 info 级，输出 `注入引擎已握手（vX.Y.Z）`；
  旧版引擎显示「旧版引擎，未上报版本号」。
- **doctor**：标题带客户端版本（`RemoteType 环境自检 vX.Y.Z`）；引擎版本与客户端
  不一致从 warn 改为说明——引擎仅随 Rust 变更重建，纯 JS 发版时两版本不同属正常。
- 本次为纯 JS 变更，捆绑引擎不重建（继续上报 v0.9.9 构建版本）。

## [0.9.9] — 2026-12-24

### feat(engine): 注入引擎携带版本号 + doctor 显示版本

`nx-rt doctor` 的「注入引擎」行之前只有路径，npx 缓存里躺着旧二进制时看不出来。

- **引擎版本号**：新增 `build.rs`，构建时从 `client/package.json` 读发布版本注入
  `INPUT_AGENT_VERSION`（单一来源，发版 bump 自动跟随；单独构建回退 crate 版本）。
  ping 应答新增 `version` 字段；启动 stderr 日志改为 `input-agent vX.Y.Z started`。
- **doctor**：先 ping 再打印路径行 `✓ 注入引擎：<path>（vX.Y.Z）`；旧版引擎无
  `version` 字段显示「（版本未知）」；引擎版本与客户端版本不一致时 warn。
- **AgentManager**：启动探测与心跳记录 `version`（debug 日志带版本）。
- 测试：cargo 新增版本号用例（56 passed）；client 全量 173 passed。
- **引擎**（win32/linux 捆绑二进制刷新为 CI MSVC 产物，run 51557450907，SHA256 校验通过：
  win32 `b5447ecb…` / linux `f2cae00a…`）：新鲜度探针过——ping 应答带 `version:0.9.9`，
  doctor 显示 `✓ 注入引擎：<path>（v0.9.9）`。

## [0.9.8] — 2026-12-24

### feat(input-agent): 标点独立成片 + 文本注入节流环境变量（微信适配）

> 注：本版本改动已在 v0.9.12 回退（见 [0.9.12]）。

现象（客户机实测，仅微信输入框复现）：注入 `测试一下，在打字可以吗？不能使用？`
变成 `测试一下，，在打字可以吗？？不能使用？`——微信自绘输入框在中文输入法下把全角
标点重复提交了一次；Node 侧 `开始注入` preview 正确，问题在 target/IME 层。

- **标点始终独立成片**：`split_pieces` 在全角 CJK 标点 / 通用标点 / ASCII 标点处
  截断，标点单独一次 `SendInput`，前后各隔一次片间延时；连续标点也各占一片
  （`！！` → `！` + `！`）。
- **节流环境变量**（启动时读一次）：`RT_TYPE_CHUNK` 每片最大字符数（默认 32，
  范围 1–256）；`RT_TYPE_GAP_MS` 片间延时（默认沿用 25/45ms 长文本自适应，
  范围 0–5000）。微信机器推荐 `RT_TYPE_CHUNK=4 RT_TYPE_GAP_MS=10`；非法值告警并回退默认。
- **等待预算封顶**：单条 `type_text` 片间等待累计不超过 20s，超出后剩余分片不再
  sleep（仍逐片注入），避免长文本 + 小分片撞 Node 侧 30s 请求超时。
- 默认分片大小与延时不变；启动日志打印 `type pacing: chunk=… gap=… isolate_punct=true`。
- **引擎**（win32/linux 捆绑二进制刷新为 CI MSVC 产物，run 51553253249，SHA256 校验通过：
  win32 `7bd72b98…` / linux `414cfb2d…`）：新鲜度探针过（ping 正常、`RT_TYPE_CHUNK=4
  RT_TYPE_GAP_MS=10` 启动日志生效、本地 WinForms 文本框逐字注入一致）。

## [0.9.7] — 2026-12-09

### fix(config): 显式 --url 压过持久化旧 serverHttp + 旧服务端地址确认式迁移

现象（迁移期另一台已登录设备真实踩到）：`auth login --url ws://43.143.58.89:8790/ws`
仍打向旧机 ECONNREFUSED——帮助页写「serverHttp 默认从 --url 推导」，但优先级链里
持久化的 `file.serverHttp` 排在推导之前，旧值存在时推导永远轮不到。

- **loadConfig**：显式 `--url` 时 serverHttp 直接从它推导，插在 env 与
  `file.serverHttp` 之前；`--server-http` 仍最优先，无 `--url` 时行为逐字节不变。
- **确认式旧地址迁移**：任何命令启动前扫配置（url / serverHttp / accounts 键 /
  deviceIds 键 / activeAccount），检出 `1.94.101.189` 就展示替换处数并 Y/n 确认
  （15s 无输入跳过、非 TTY 跳过、解析不了的文件不碰），确认后整份原子重写——
  凭据与账号记录原样保留，只改指向。改「连哪台服务器」是这类客户端信任级别
  最高的重定向（设备会向新地址出示 deviceToken、接受它下发的会话密钥），
  所以是确认式而非静默式。
- 修 0.9.5 起一直红着的默认地址断言（DEFAULT_SERVE_URL 已改新机，测试没跟上）。

## [0.9.6] — 2026-12-09

### fix(update-check): 裸命令 / --help / --version 也提示新版本——本地安装遮蔽不再静默

现象：服务器迁移改默认地址发了 0.9.5，裸 `npx nx-rt` 仍显示 0.9.4 和旧地址，
且**毫无提示**。根因不在 npx 的缓存，而在解析顺序：npx 优先用当前目录 /
全局里**已装**的包（本机 `~/node_modules/nx-rt@0.9.4`），registry 出新版它
根本不看；而原有的启动自更新检查只挂在 `serve` 路径上——看帮助页的人
（恰恰是想知道版本的人）永远撞不到它。

- `maybeUpdateCheck` 新增 `noticeOnly`（只提示、不提问、不安装）与 `quick`
  （逐源各试一次、不重试）两种模式；裸命令 / `--help` / `--version` 打印完
  帮助后接一次。10 分钟缓存照旧；已最新时零提示零额外耗时（实测 0.36s）。
- 提示内容按**本机安装方式**给升级命令（global 给 `npm i -g`，local 给
  项目目录 `npm i`），外加一条 `npx nx-rt@latest`——带版本意图的 spec 不吃
  本地遮蔽，总是解析到最新。
- `quick` 模式必须留镜像兜底：实测国内直连 npmjs ~1.9s 贴着 2s 超时线，
  高频抖动失败；npmmirror ~0.1s。只试首选源会静默跳过（第一版就栽在这）。
- 落后机器的提示路径多付一次 `npm root -g`（~2s）判定安装方式，属可接受成本。

## [0.9.5] — 2026-12-09

### chore: 默认服务端地址迁移至 43.143.58.89（服务器搬迁）

mn-rt 公网部署从华为云 1.94.101.189 迁到腾讯云 43.143.58.89（2026-12-09 完成，
数据卷与设备登记原样迁移，已登录设备无需重新 auth login）。PC 端内置默认地址
`DEFAULT_SERVE_URL` 与 README 示例同步更新。

- 装了旧版本且配置里显式存过旧地址的设备，需改 `~/.nx-rt/config.json`
  里的 `url` / `serverHttp`（或重跑一次 `auth login --url ws://43.143.58.89:8790/ws`）。
- 已有 GitHub Actions secrets（HOST / USERNAME / PORT / SSH_KEY）已在迁移时指向新机。
- 旧服务器 1.94.101.189 服务已停、数据保留作回滚。

## [0.9.4] — 2026-11-04

### fix(vpad): 手柄左右方向偶发失灵——句柄失效后引擎侧自愈重建

现象：手机端游戏时十字键的左右方向偶发「按了没反应」，且整个虚拟手柄同时
失灵（按钮/扳机一起死），退出画布重进或重连后恢复。根因不在按键判定，
而在**虚拟手柄句柄的生命周期**：PC 端 rust agent 的句柄表里没有手机端命令
带的那个句柄名，此后每条 vpad 指令都撞 `unknown handle: pad1`（本机
`~/.nx-rt/data/records.jsonl` 有成串的 `vpad_failed` 实证，见
docs/VIGEM_FINDINGS.md「已知坑 6」）。

三条脱钩路径各自都能触发「有时失灵」：PC 端 agent/引擎重启（新进程句柄表
为空）；手机端任一页面实例退出画布（会 release 掉 pad1，而同一台 PC 只有
一份虚拟手柄）；手机端初始化链自身失败（失败被缓存成「已完成」，此后裸发）。

- **引擎**（本次唯一的必改项）：新增 `client/lib/vpad-pump.js`——vpad 指令泵
  （专用串行 Promise 链，自 `bin/index.js` 抽出，形状对齐既有 MousePump）。
  链内检测到 `unknown handle` 时自动 `release_all` + `init` 重建句柄，并
  **重放原指令一次**；自愈失败按原失败上报。`init`/`release`/`release_all`
  自身的 unknown-handle 不触发自愈（释放路径没有可重建的东西，自愈会凭空
  造出没人 release 的幽灵手柄）。
- **手机端**（fr 1.6.1+，纵深防御，非必需）：初始化链失败不再被缓存（下一条
  指令重新 init）；重连 / 接管托管会话后重置初始化链——此前 `connected` 事件
  在 `await session.connect()` 期间就发出，而事件订阅在其后才建立（events
  是无 replay 的广播流），事件先于订阅即丢失，链不会重置。
- **兼容**：协议未变。旧手机端配新引擎同样受益（自愈在引擎侧，不依赖手机端
  同步升级）；新手机端配旧引擎则只剩手机端加固那部分效果。

## [0.9.3] — 2026-11-02

### feat(input-agent): 真·按住原语——长按退格持续删除

引擎此前只有 Click 语义：主键永远是「按下+松开」一气呵成，OS 从未看到
「键被按住」，Windows 键盘自动重复（重复延迟/重复率）根本不介入——手机端
⌫ 键一击一删，长按完全无效。文本快照通道的连续删除是 diff 算出的离散
Click 爆发，语义与真实按住不同（无速率曲线、次数发指令时就定死）。

- **引擎**（win32/linux 捆绑二进制同步刷新，CI MSVC 产物 run 41441832864，
  SHA256 校验通过：win32 `930b8de9…` / linux `f0a51e42…`）：
  hotkey 支持 kind=click（缺省，兼容旧客户端）/ press / release，复用
  mouse_button 的动作白名单。press 时修饰键与主键按下不松，OS 自动重复
  接管连发；release 按「按下那一刻」注册的修饰键集合逆序松干净——手机端
  信封漏带修饰键也不会卡死修饰键。引擎记录按住中的组合键，20s 内收不到
  release（手机断线/崩溃）强制松开：否则 OS 会无限重复按键（退格 = 一直
  删字）。ping 应答新增 proto:2 协议代数标记（客户端据此判断按住能力）。
- **客户端**：rt-align 白名单校验 kind 后透传（非法 kind 丢弃且不 ACK）；
  启动探测引擎 proto，旧引擎自动降级（press→单击、release 跳过），保持
  旧版「一击一键」行为，不会双删。队列 handler 透传 kind + 日志带 kind。
- **手机端**（fr 1.6.0+）：画布键盘 ⌫/Del 切按住模式——按下发 press、松手
  发 release，长按退格持续删除；Ctrl+⌫ 按住 = 连续按词删除。粘滞修饰键在
  按下时定格，release 复用同一 chord（否则漏修饰键，PC 端修饰键卡住）。
- 升级顺序：先升 PC 端到 0.9.3，手机端（fr）再上 1.6.0 的包——旧 PC 端不
  认识 kind，会把 press/release 都当单击，点按退格变双删。

## [0.9.2] — 2026-10-31

### fix(image): 图库截图 PNG 解码失败（Illegal start bytes:8950）

手机图库截图是 PNG（≤2560px 时 image_picker 原样返回原始字节、不重编码），
手机端按 image/jpeg 声明发送，引擎 zune-jpeg 解码直接失败且无 ACK、
手机无限续传重试。

- **引擎**（win32/linux 捆绑二进制同步刷新，CI MSVC 产物 + SHA256 校验）：
  set_clipboard_image 按字节魔数嗅探真实格式（FF D8→JPEG /
  89 50 4E 47→PNG），PNG 经 png crate 解码（调色板/灰度/16bit 归一，
  alpha 保留——透明截图粘贴仍透明）；协议 format 字段降级为提示，
  声明与实际不符时以字节为准。
- **客户端**：img 通道 mime 白名单 +image/png（规范声明的 PNG 也路由到
  剪贴板）；按 mime 传 format 提示。
- 误标（PNG 字节 + jpeg 声明）与规范声明两种形态 e2e 冒烟均过。
- 升级顺序：先升 PC 端到 0.9.2，手机端（fr）再上「按魔数声明真实 mime」
  的包——旧 PC 白名单会静默丢弃 image/png（无 ACK 重试循环）。

## [0.9.1] — 2026-10-31

### feat(client): `--debug` 启动参数——排障观察事件与日志流向

- `serve --debug` = `--log-level debug` 的快捷别名（显式 `--log-level`
  优先级更高）。
- 补三类关键流向的 debug 日志，排障不再靠猜：
  - **ws-client**：PC → serve 的每条帧（register / ping / **ack**，ack 带
    applied_seq）+ 手机 → PC 的 text 帧入流（长度 + clientId）；
  - **rt-align**：img 通道**逐块受理并确认落袋**（seq/i/got/total）——
    「手机端进度不动」这类问题按帧对账；
  - **agent**：发往注入引擎的每条指令（action / 长度 / 路径 / 组合键）。
- 排障用法：`npx nx-rt serve --debug` 后手机发一张图，应能看到
  `text frame ← → img chunk 已确认落袋 → frame → serve(ack)` 的完整闭环；
  断在哪一环，问题就在哪一端。

## [0.9.0] — 2026-10-31

### feat(rt): 文件上传——手机任意文件 → PC 系统 temp 落盘 + CF_HDROP 复制（img 通道扩展）

文件模块第二个能力：手机选任意文件（≤10MB），复用同一条 img 加密分片
通道上传，PC 端落盘到**系统 temp**（`os.tmpdir()/RemoteType`，可用
`--receive-dir` 覆盖）后以 CF_HDROP 复制进剪贴板。传输属临时性质：temp
可被系统与清理工具安全回收，每次落盘的完整路径都写在日志里，想留档
自行移出 temp。剪贴板里的「文件」是**磁盘引用而非字节**——必须先有
实体文件，Ctrl+V 在资源管理器/微信/QQ 粘贴为文件。ACK 语义不变：
end 的 ACK = 落盘 + 复制完成。

- input-agent 新增 `set_clipboard_files`（仅 Windows）：DROPFILES +
  UTF-16 双 NUL 路径列表，≤16 条路径，时序与剪贴板图片同款。
- rt-image begin 白名单扩展 mime `application/octet-stream` + 可选 `name`
  （清洗路径分隔符/非法字符，≤200 字符）；end 完整回传 mime/name 供路由。
- 图片/文件泵按 mime 路由：`image/jpeg` → 剪贴板图片（CF_DIB）；
  `octet-stream` → 落盘接收目录 + `set_clipboard_files`。
- 手机端（fr 1.3.0）文件面板加「上传文件」图标入口（file_picker 既有依赖），
  动作区改双图标弱化色。
- e2e 冒烟扩展为图片+文件双传输，断言接收目录里文件真实存在。

## [0.8.1] — 2026-10-31

- fix: 随包 linux-x64 二进制补到含图片通道的产物。0.8.0 的 npm 包里
  `binaries/linux-x64` 还是 vpad 时代的引擎（图片 action 在 Linux 上本就
  明确报错，行为无碍，但版本错位）；本版随包引擎对齐 CI 产物
  （run 41099764305）。同版本号重出 GitHub Release（0.8.0 的 tag 由 CI
  创建，受防递归机制保护未触发 Release 工作流）。

## [0.8.0] — 2026-10-31

### feat(rt): 图片通道三端贯通——手机拍照直进电脑剪贴板（RT1 v0.8.0 协议）

文件模块第一个能力：手机拍一张照片，端到端加密分片上传，PC 端解码后写进
系统剪贴板，Ctrl+V 即贴。支持 ≤10MB，逐块 ACK 驱动进度条，失败重试只补
缺失块（同 id 续传）。48KB 分片的信封帧 ≈64KB，天然穿过 serve 默认
100KB maxPayload——**服务端零改动**。

- **input-agent** 新增 `set_clipboard_image` action（仅 Windows，其余平台
  明确报错不静默）：base64 JPEG → zune-jpeg 解码成 BGRA → 手工拼 CF_DIB
  （BITMAPINFOHEADER + 自底向上 32bpp，与 Ditto 的主粘贴路径同款，全消费方
  都认）→ SetClipboardData；OpenClipboard 被占用短重试（写剪贴板幂等）；
  防御上限 12MB 字节 / 60MP 像素。release 二进制 307KB（+107KB）。
- **rt-align** 新增 `plain.img` 事件分支（seq 去重之前处理、不碰快照状态
  机）+ 独立重组器 `lib/rt-image.js`：**元数据控制层与数据层分离**——begin
  一次声明 n/size/mime、PC 端一次性预分配缓冲；chunk 纯数据按 offset 直填、
  重复块幂等覆写；end 到齐交剪贴板、abort 释放。半成品保留 10 分钟、
  LRU ≤4 张，等续传。
- **ACK 语义精确化**：begin/chunk 受理即 ACK（= 分片落袋，续传对账依据）；
  **end 的 ACK 延迟到剪贴板写入成功**——手机端看到最后一块被确认即整图
  成功，失败则超时补发缺失块。
- **图片泵**（bin/index.js）：与 MousePump/dispatchVpad 同理绕过串行注入
  队列（10MB 图的 JPEG 解码不能卡打字）；同一时刻只处理一张，忙时丢弃
  整图（手机端可续传重试）。
- 手机端（fr）配套文件模块：实时拍照（image_picker 系统相机）→ 分片上传，
  进度条 + 取消 + 重试。
- 新增端到端冒烟 `client/test/e2e-image-smoke.js`：一条命令本地起 serve +
  真 PC 客户端（写真系统剪贴板）+ 假手机端分片发图，全链路自检。

## [0.7.12] — 2026-10-27

### feat(vpad): 十字键八向放行——斜向 vpad_dir 不再被客户端白名单丢弃

`d363570` 的八向支持此前只进了仓库、没进任何发布版本：0.7.11 的
`rt-align` 白名单仍是「四向 + none」，手机端八向轮盘发出的
`up_left/up_right/down_left/down_right` 全部在 align 层被拒
（`align 丢弃非法 vpad 载荷` WARN）；四向与回中倒是能过、但只落 DEBUG
日志——日志看起来像「方向全被丢弃」，实际只有斜向阵亡，游戏里表现为
斜向走位失灵。

- 客户端 `VPAD_DIRS` 放行四个下划线拼写斜向（`up-left` 连字符仍拒收）。
- 捆绑 win32 引擎回填为含斜向的 CI MSVC 产物（run 39744747038），
  冒烟验证 `up_left` 可达句柄解析、`upleft` 仍按九向白名单拒收；
  linux/mac 引擎不受本次变更影响（vpad 模块 windows-only，产物与
  0.7.9 以来字节一致），维持原件。

## [0.7.11] — 2026-10-21

### chore(client): 移除平台分包依赖——安装时不再触发 deprecated 警告

`nx-rt` 此前把 `@ondevplann/input-agent-*@0.2.0` 挂在 `optionalDependencies`
上：这些包在 npm 上已被标记 deprecated，用户 `npm i -g nx-rt` 时会看到
「npm warn deprecated」——而实际上**主包 `binaries/` 内置的引擎才是运行时
唯一使用的二进制**（`findBinary` 解析顺序：包内副本 → 分包 → 缓存），分包
从未被真正用到，还停留在 0.2.0 旧引擎。

- `optionalDependencies` 整组移除：安装不再拉分包，警告消失。
- 分包作为独立渠道保留并刷新至 0.7.10（与 Release 同源、四平台齐备），
  0.2.0 的 deprecated 标记已清除；直装分包的用户拿到的也是新引擎。
- `findBinary` 的分包回退分支保留（无害）：分包缺失时静默跳过。

## [0.7.10] — 2026-10-21

### feat(vpad): 驱动安装进度可视化 + 隐藏提权控制台窗口

此前装 ViGEmBus 驱动会弹出一个独立的 PowerShell 黑窗口，安装输出全在那里，
nx-rt 自己的窗口毫无反馈。现在：

- **不弹窗**：CLI 提权调用与 rust 惰性路径的提权调用均加 `-WindowStyle
  Hidden`（实测提权进程 `MainWindowHandle == 0`）；安装脚本另做自我隐藏
  （`ShowWindow(SW_HIDE)`）兜底任何漏传参数的启动路径。
  UAC 确认框无法隐藏（Windows 安全边界），它本来也不是那个黑窗口。
- **进度可见**：安装脚本按 `<百分比>|<阶段>` 写进度文件，CLI `install-driver`
  在终端渲染单行进度条（█░ + 百分比 + 阶段 + 秒数），serve 期间手机触发的
  惰性安装则以日志行实时显示（`⏳ 虚拟手柄驱动：45% 正在静默安装驱动…`）。
  Windows 安装器无可读字节进度，故为阶段进度。
- 内嵌安装器不变：正常情况优先用包内自带副本（零下载），仅包内缺失/哈希
  不符才退化到官方源下载。

捆绑引擎刷新为本轮 CI 产物（含 rust 侧 `-WindowStyle Hidden`，惰性路径
零闪现）。

## [0.7.9] — 2026-10-21

### fix(client): vpad 入站解析补发——此前**从未进入任何已发布版本**

`3d169be` 给 rt-align 加了 vpad 入站分支（手机 `vpad_*` 信封 → op → 引擎），
但版本号没跟着 bump，代码没进过 npm：已发布的 0.7.0–0.7.8 里
`lib/rt-align.js` 一行 vpad 都没有。手机发的 vpad 包被当未知字段**静默丢弃**
——无 op、无日志、无报错，PC 端 `records.jsonl` 里一条 vpad 记录都不会出现，
虚拟手柄永远不出现，Steam 也就识别不到。

症状与排查成本都极不对称：引擎无罪（ViGEmBus 正常、捆绑二进制含 vpad 通道），
驱动无罪（`vpad_status` 正常应答），服务端也无罪（转发记录全是 `forwarded`），
唯一断点在客户端解析层，且**不打任何日志**。

### fix(client): vpad 句名映射——手机写死 `pad1`，引擎发的名字未必是它

rust 端句柄名由单调自增的 `next_index` 生成（`pad1`→`pad2`→…），且
`release_all` 清表时**不复位**。手机端把句柄写死 `pad1`（fr `rt_page.dart`
的 `_vpadHandle`，依赖「release_all → init 必得 pad1」这条契约），于是
**第二次** init 拿到 `pad2` 之后，手机后续所有按钮/十字键指令全撞
`unknown handle: pad1`——表现为「init 成功但手柄完全没反应」。

客户端现在记住 `vpad_init` 应答里的真实句柄（`handle` 字段），后续命令一律
重写到它；`vpad_release` / `vpad_release_all` 成功后清空，下次 init 重新学。
rust 侧同时治本：全部句柄释放后 `next_index` 归 1，引擎自己兑现那条契约。

### feat(client): vpad 指令成功不再静默

`dispatchVpad` 此前只在失败时打 warn，成功只落盘不打印——排障时无法区分
「没收到」和「收到了但静默」。现在 `vpad_init` / `vpad_release` 走 INFO
（「虚拟手柄已插上/拔下」一眼可见），按钮/轴/扳机等高频动作走 DEBUG，
避免游戏时刷屏。

### fix(client): `install-driver` 的提权包装此前**必然失败**

`Start-Process -Verb RunAs` 与 `-NoNewWindow` 是互斥参数集（PowerShell 报
`AmbiguousParameterSet`）。原代码两个都写上了，又用 `-ErrorAction SilentlyContinue`
把错误吞掉 → 管道无输出 → 落到 `exit 99` → 上层打印「UAC 被拒 / 取消 / 脚本报错」。
真相是**安装压根没执行、UAC 压根没弹**，而 `vpad_status` 之类的前置检查看起来
一切正常。

现在：去掉 `-NoNewWindow`（提权只能新开控制台），并把子进程退出码读出来，
按 98=提权被拒 / 2=安装器失败 / 3=非管理员 / 1=服务未起 分别给出原因。

### fix(client): 惰性安装路径此前**必然失败**（`\\?\` verbatim 路径）

`std::env::current_exe()` 在 Windows 上返回带 `\\?\` 前缀的 verbatim 路径，
拼出来的 `install-vigembus.ps1` 路径也带着它。而 PowerShell 的
`Join-Path $PSScriptRoot ...` 解析不了 verbatim 路径（报「参数 drive 的值为空」），
脚本在该行直接终止、退出码 1；提权子进程在另一个控制台里跑，调用方拿不到输出，
最终只表现为「install-vigembus.ps1 exited with code 1」。

三处同时修：
- rust `locate_script()` 剥掉 `\\?\`（含 `\\?\UNC\`）前缀再交给 PowerShell；
- 脚本改用字符串拼接（`"$ScriptDir\xxx.exe"`）而非 `Join-Path`——**脚本随 npm 包
  发布，这一处改完，已发布版本的惰性路径立刻可用，不必等二进制重出**；
- `locate_script()` 补 `client/scripts/`、`node_modules/nx-rt/scripts/` 候选，
  开发布局不再退化成「联网下载安装器」（国内网络下必挂）。

### fix(input-agent): `vpad_init` 一次分配两个手柄 → 系统里留幽灵设备

`try_init()` 建驱动连接时顺手建了第一个手柄，`execute(Parsed::Init)` 又建一个，
于是一次 init 占两个驱动 slot，其中一个手机端永远不会 release——进程被 kill 时
ViGEmBus 也不自动 unplug，系统里就留下 `Status=Unknown` 的幽灵手柄，Steam 枚举
时可能挑到错的那个。现在手柄一律只由 `vpad_init` 分配。

### fix(input-agent): 句柄名不复位 + 脚本留痕

- 全部句柄释放后 `next_index` 归 1，`vpad_init` 重新拿回 `pad1`（与手机端
  写死的 `_vpadHandle` 一致）
- 安装脚本把执行输出转录到 `%TEMP%\mn-rt-vigembus-install.log`：提权子进程在
  另一个控制台跑，调用方拿不到 stdout，此前失败原因彻底黑盒

### chore: 驱动安装脚本收敛为唯一源

`scripts/install-vigembus.ps1`（仓库根）是过期副本——它写死的 MSI 地址在任何
release 里都不存在（必 404），且与随包分发的 `client/scripts/` 那份已经分叉。
删除根目录副本，唯一脚本源为 `client/scripts/install-vigembus.ps1`。

### feat(client): 本地记录补 `action` 字段

`LocalStore.append` 是固定 9 字段 schema，调用方传的 `action` / `seq` 被丢弃，
`records.jsonl` 看不出是哪条 vpad 指令、也看不出 seq。schema 增加 `action`，
seq 仍不落盘（快照类记录靠 text 关联）。

## [0.7.3] — 2026-10-19

### feat(client): 新增 `install-driver` 子命令——一键装 ViGEmBus

`remotetype install-driver [--check]` 主动提供驱动安装入口，
之前只能被动等 `vpad_*` 首次触发时的 lazy 自动安装。

- `--check`（只查不装）：打印 ViGEmBus.sys 是否存在；若没装，提示
  下次跑 `npx remotetype install-driver` 或等 vpad_* 首次触发自动装。
- 默认（尝试装）：检测到驱动缺失时通过 PowerShell
  `Start-Process -Verb RunAs` 提升运行包内 scripts/install-vigembus.ps1，
  弹一次 UAC；UAC 拒/超时则脚本不会运行、也不会无限次弹。
- 完成后用 `fs.statSync` 复检 ViGEmBus.sys——这是权威判定，不依赖
  PS 子进程返回码（拒绝 UAC 时 PS 默认返回 0）。
- `--check` 是非交互的；交互只在用户主动跑不带 flag 的 `install-driver` 时发生。

无 vpad 业务不会触发任何 UAC；本命令是显式 opt-in。

## [0.7.2] — 2026-10-19

### fix(client): 捆绑引擎刷至含 vpad 通道的 CI MSVC 构建 + 打包 ViGEmBus 安装脚本

- 0.7.0 / 0.7.1 只发了 JS 层，`binaries/` 里捆绑的还是 0.6.0 的旧引擎
  （v0.6.0 触摸板版）——npx 用户的 `vpad_status` 会得到
  `unknown action`，vpad 功能完全不可用。本次把 `win32-x64` 与
  `linux-x64` 两份捆绑副本刷至 d417d74 的 CI 产物（含 vpad_* 全部
  协议 + 三轮 CI 修复）。0.6.1 曾为 linux-x64 修过同款坑（"随包
  linux-x64 二进制补到含鼠标通道的产物"），win32 这次一并补齐。
- `scripts/install-vigembus.ps1` 打进 npm 包（`client/scripts/` +
  package.json `files` 加 `scripts/`）：此前该脚本只在仓库根目录，
  npx 场景下 `locate_script()` 向上搜索找不到，自动安装链路断在
  最后一步。打包后路径为 `node_modules/nx-rt/scripts/install-vigembus.ps1`，
  恰好落在 exe 向上搜索的第 3 层，自动安装闭环。
- 新引擎冒烟：`vpad_status` → `{"ok":true,"platform":"windows",…}`；
  缺参 `vpad_button` → 清晰校验错误；`ping` → pong。
- bump 0.7.1 → 0.7.2。

## [0.7.1] — 2026-10-19

### feat(client): VPadClient SDK——Node 端 vpad_* 调用入口

- `client/lib/vpad.js` 新增 `VPadClient` 类，完成 v0.7.0 协议在客户端的
  使用面：
  - 生命周期：`init({slot, label})` / `release(handle|label)` /
    `releaseAll()` / `dispose()`；
  - 输入：`button` / `axis` / `trigger` / `dpad`（await 版）+ `*Now`
    （fire-and-forget 高频版，摇杆流推荐）；
  - 探测：`status()` / `list()`（透传 rust 原始 shape，不抛）；
  - 句柄缓存：rust 端命名（`pad1`）↔ 用户 label 双向索引；
  - autoInit：首次操作未 init 时按 `defaultSlot` 自动分配。
- `client/lib/index.js` 导出 `VPadClient`。
- `client/test/unit.js` 新增 14 条 VPadClient 单测（147 全过）。
- 导出的 `stats` 计数器：`inits/releases/buttons/axes/triggers/dpad/
  listQueries/statusQueries/failed`——业务侧便于观测。

### fix(input-agent): vpad_init 早 slot 校验 + 单次 install 风暴防御

- `vpad_init` 的 slot 范围检查从 driver connect 之后挪到参数解析前——
  与既有「参数全部先解析、后建连」惯例一致。此前 `slot:5` 会先尝试连
  驱动（驱动不在时还会先弹 install-vigembus.ps1 + UAC），最后才报错。
- `INSTALL_ATTEMPTED` 进程级标志：上游若在启动期异常循环连发
  `vpad_init`，把 UAC 弹窗次数压到最多 1 次；后续短路返明确提示
  「已尝试，请重启进程再试」。

### chore

- `client/package.json` 0.7.0 → 0.7.1。

## [0.7.0] — 2026-10-19

### feat(input-agent): Windows 虚拟 Xbox 360 手柄通道

- input-agent 新增 9 个 `vpad_*` 指令族——`vpad_init` / `vpad_release` /
  `vpad_release_all` / `vpad_button` / `vpad_axis` / `vpad_trigger` /
  `vpad_dpad` / `vpad_list` / `vpad_status`。
- 协议层承载于既有 stdin/stdout JSON 通道，**Node 端无任何改动**——后续要做
  Node 端 SDK 时只需 `import agent.js + send('vpad_button', ...)`。
- Windows 端依赖 `vigem-client 0.1.4`（CasualX 维护）通过 ViGEmBus 内核驱动
  暴露虚拟 XInput 设备，**与 enigo 鼠标通道完全独立**——延迟、开销、错误处理
  都各自隔离。
- 缺失 ViGEmBus 时首次 `vpad_init` 自动调 `scripts/install-vigembus.ps1` 触发
  UAC 安装；幂等；exit code 0/1/2/3 分级清晰。
- 非 Windows 端编译为 stub：`vpad_status` / `vpad_list` 返回平台标识，
  其他 `vpad_*` 返 `vpad requires Windows`，不破坏既有 Linux/macOS 的编译
  与测试。

### docs

- `docs/VIGEM_FINDINGS.md`：选型依据、API 摘要、坑点（admin 安装 / Drop
  不自动 unplug / TargetNotReady 重试）；与 `ENIGO_FINDINGS.md` 同调研笔记
  风格。

### chore

- `rust/input-agent/Cargo.toml` 版本 0.1.0 → 0.2.0（伴随 `input-agent` 协议表面扩展）。
- `scripts/install-vigembus.ps1` 新增脚本（幂等、admin 提升、ViGEmBus 服务管理）。

> 注：`@ondevplann/input-agent-*` 子包仍在 0.2.0（手发路径，绕 2FA 单独处理）；
> 本次仅 bump 主包 `nx-rt` 0.6.1 → 0.7.0，rust 二进制刷新随 GH Release tag 同步生效。

## [0.6.1] — 2026-10-18

- fix: 随包 linux-x64 二进制补到含鼠标通道的产物。0.6.0 的 npm 包里
  `binaries/linux-x64` 还是键盘-only 的旧引擎，而 findBinary 把随包二进制
  排在运行时下载回退之前——Linux npx 用户的触摸板会被旧引擎静默接管。

## [0.6.0] — 2026-10-18

- feat: **触摸板鼠标通道（RT1 v0.6.0 协议）三端贯通**——
  - input-agent 新增 `mouse_move` / `mouse_button` / `mouse_scroll` 三个
    action（enigo `Coordinate::Rel` 相对移动，Windows 不受系统指针加速干扰）；
  - rt-align 新增 `plain.mouse` 事件分支：seq 去重之前处理、不碰快照状态机、
    不回 ACK（高频通道），载荷白名单校验；
  - 新增 MousePump：鼠标指令绕过串行注入队列直通子进程，移动增量 8ms 合批，
    按键前先冲刷移动保住「先到位后点击」。
  - 手机端（fr）触摸板模式：单指移动/点按、长按拖拽、双指滚轮（惯性）/
    右键、三指 Alt+Tab，libinput 风格加速度曲线 + 灵敏度可调。

## [0.5.8] — 2026-10-14

- fix: `auth login --new-account`——换人登录强制认证中心重新登录，不再复用
  上一账号的会话。

## [0.5.7] — 2026-10-14

- fix: 登出不丢设备标识——同账号重登恢复原设备登记；换人登录先退出认证中心。

## [0.5.6] — 2026-10-14

- feat: 同一设备多账号——账号簿 + `auth list` / `auth switch` +
  `serve --account`，多人共用一台电脑各登各的。
- feat(server): 死设备自动驱逐（注册表长期不上线的记录定时清理）；
  `/my/devices` 只返回在线设备。

## [0.5.5] — 2026-10-12

- feat: 快捷键指令——RT1 信封新增 `hotkey` 字段，手机端可触发 PC 组合键
  （单 chord 与序列宏，手机端可编排）。
- fix: auth login Windows 不再借道 cmd——URL 里的 `&` 被当成命令分隔符，
  浏览器只收到首段。
- feat(server): 设备令牌有效期 30 天 → 365 天。

## [0.5.4] — 2026-10-11

- fix!: 内置默认服务地址换成真实部署——零参数 `auth login` 之前必然失败。

## [0.5.3] — 2026-10-11

- feat: 统一登录 CLI（`auth login` / `auth status`）——服务端按属主下发
  会话密钥，手机登录同一账号即可直连，两端不再有任何人工复制。
- fix(server): OIDC redirectUri / idpError 透传等系列修复；属主路由单测。

## [0.5.2] — 2026-10-11

- feat!: 配置目录迁移到 `~/.nx-rt`——与 npm 新包名一致（`REMOTETYPE_CACHE`
  等旧环境变量仍兼容）。

## [0.5.1] — 2026-10-11

- feat: 连接记忆——连通后自动保存 url/key/token，之后裸命令直连。
- chore!: npm 包更名 `@ondevplann/remotetype` → **`nx-rt`**。

## [0.5.0] — 2026-10-11

- feat: 手机端回车注入双模式——发送（Enter）/ 换行（Shift+Enter）随每条
  快照即时切换；发送模式提交后 mirror 归零，与手机端「发后清空」对齐，
  不再重复注入。
- ci: linux 冒烟测试补 Xvfb（hotkey / enter_mode 步骤需要 X server）。

## [0.4.0] — 2026-10-10

- feat!: 取消焦点绑定——总是跟随 PC 当前焦点注入（v0.3 的 `expect_focus`
  校验停用，字段保留兼容旧客户端报文）。

## [0.3.1] — 2026-10-10

- chore: 仓内二进制刷至 v0.3.0 release 资产。

## [0.3.0] — 2026-10-10

- feat: 焦点识别与 `expect_focus` 校验——电脑切窗口时拒绝注入并回
  `focus_drift`（Windows / Linux X11；macOS 优雅降级）。
- fix(input-agent): linux 焦点查询三连修（x11rb 0.13 的 focus 字段即裸
  u32、补 ConnectionExt trait import、Screen.root 同样是裸 u32）。

## [0.2.1] — 2026-10-10

- fix: 对齐模式保留纯空白按键计划——IME 自动插入的换行不再把整批计划挂起。

## [0.2.0] — 2026-10-10

- feat!: serve 默认对齐模式（RT1 端到端加密），明文模式降级为 `--plain`。
- ci: fuck-npm 补 id-token 权限（`--provenance` 需要）；win32 引擎二进制入库。

## [0.1.3] — 2026-10-10

- docs: README 同步 npm 发布信息，发布走 CI（fuck-npm 自动化）。

## [0.1.2] — 2026-10-10

- fix(client): RT1 对齐修复——注入失败误推进 mirror、后缀优化错位、
  二进制下载版本号拼错。

## [0.1.1] — 2026-10-08

- fix(release): 修复 GitHub Release 产物同名互相覆盖——4 平台只剩 2 个
  文件，资产统一加平台前缀。

[0.6.1]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.6.1
[0.6.0]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.6.0
[0.5.8]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.8
[0.5.7]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.7
[0.5.6]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.6
[0.5.5]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.5
[0.5.4]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.4
[0.5.3]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.3
[0.5.2]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.2
[0.5.1]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.1
[0.5.0]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.5.0
[0.4.0]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.4.0
[0.3.1]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.3.1
[0.3.0]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.3.0
[0.2.1]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.2.1
[0.2.0]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.2.0
[0.1.3]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.1.3
[0.1.2]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.1.2
[0.1.1]: https://github.com/On-DevPlan/mn-rt/releases/tag/v0.1.1
