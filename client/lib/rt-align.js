'use strict';

/**
 * RT1 直连对齐引擎 —— 密文信封 → 按键计划 → ACK 的完整状态机。
 *
 * 传输无关：本类不知道 WS / relay / HTTP 的存在。
 *   - 上层把「手机端发来的信封」（JSON 对象）喂给 handleIncoming()；
 *   - 本类发出 'op' 事件（type / backspace / commit），上层经队列注入；
 *   - 注入成功后上层回调 commitApplied()，本类构造 ACK 信封并调用
 *     构造时注入的 sendAck 回调（由传输层决定发到哪、怎么发）。
 *
 * 与 fr 侧 rt_session.dart / rt_crypto.dart 构成 RT1 协议两端，
 * 跨语言契约由两侧向量测试钉死（client/test/vectors/rt1-vectors.json）。
 *
 * 与 relay 模式的差异（直连简化）：
 *   - 无配对握手：没有广播房间要保护，「第一个能通过 GCM tag 校验的信封」
 *     即会话确立——tag 本身就是持钥证明；
 *   - 房间号不再是路由地址，但仍从 key 派生并用作 AAD 上下文标签
 *     （AAD = RT1|<派生room>|<方向>|<seq>，两端一致即可，向量保持不变）。
 *
 * 明文格式（信封解密后）：
 *   快照：{ text: string, ts: number, phoneId: string, enterMode?: string }
 *   事件：{ hotkey: string[], ts, phoneId } | { mouse: object, ts, phoneId }
 *         | { img: object, ts, phoneId }
 *   phoneId 用于 PC → 手机的 ACK 反向路由（经 server.js 转发，明文元数据，不敏感）。
 *   事件（hotkey / mouse / img）在 seq 去重之前处理：重复应重复生效（img 的
 *   chunk 本就幂等），且不碰快照状态机。例外：会编辑输入框的纯退格热键
 *   （无修饰键 click backspace）必须回退 mirror 末位 grapheme，否则后续
 *   快照 diff 仍按旧长度计算 backspace 会多删/重放（fr 空框退格热键）。
 *   快照明文（v0.9.13+）可携带 `replay: true`：不做 mirror → desired 的
 *   diff/回删，直接把 text 整段再注入一遍（PC 当前内容后面追加一份副本），
 *   commit 后 mirror = 原 mirror + text；普通快照（无 replay 字段）行为不变。
 *
 * 【img 事件（v0.7.0+ 文件模块·实时拍照）】
 *   元数据控制层 + 数据层分离的图片传输（协议详见 rt-image.js）：
 *   begin 声明元数据并预分配缓冲，chunk 纯数据直填，end 到齐交给剪贴板，
 *   abort 取消。chunk 逐条 ACK；end 的 ACK 延迟到「剪贴板写入成功」——
 *   手机端看到最后一块被确认即整图成功，失败则超时后续传（同 id 补缺口）。
 */

const EventEmitter = require('events');
const crypto = require('crypto');
const { deriveFromKey, buildAad, seal, open } = require('./rt-crypto');
const { planTransition, graphemes } = require('./rt-diff');
const { sanitize, DEFAULT_MAX_LENGTH } = require('./sanitize');
const { RtImageRx, normalizeImageOp } = require('./rt-image');

const DIR_P2C = 'p2c';
const DIR_C2P = 'c2p';

/** 同一批按键计划注入失败后的立即重试上限（超过则挂起等下一条快照） */
const PLAN_RETRIES = 3;

/**
 * 手机端可携带的 enterMode 白名单（随快照明文传输，指示 '\n' 在 PC 侧的注入方式）。
 * 'raw' 不在列——它只是老手机（不带该字段）在 PC 侧的兜底，不是手机端的合法选择。
 */
const ENTER_MODES = new Set(['enter', 'shift_enter']);

/** mouse_move 单轴增量的绝对值上限（手机端合批后的单帧量级远小于此） */
const MOUSE_MOVE_MAX = 2000;
/** mouse_scroll 单轴格数上限 */
const MOUSE_SCROLL_MAX = 30;
/** mouse_button 键名白名单 */
const MOUSE_BUTTONS = new Set(['left', 'right', 'middle']);
/** mouse_button 动作白名单 */
const MOUSE_KINDS = new Set(['click', 'press', 'release']);

/** vpad_* action 白名单（与 rust/input-agent/src/vpad.rs dispatch 对齐） */
const VPAD_ACTIONS = new Set([
  'vpad_init', 'vpad_release', 'vpad_release_all',
  'vpad_button', 'vpad_axis', 'vpad_trigger', 'vpad_dpad',
]);
/** vpad_button 键名白名单（面键/肩键/back/start/l3/r3/guide） */
const VPAD_BUTTONS = new Set(['a', 'b', 'x', 'y', 'lb', 'rb', 'back', 'start', 'l3', 'r3', 'guide']);
/** vpad_axis 轴名白名单 */
const VPAD_AXES = new Set(['lx', 'ly', 'rx', 'ry']);
/** vpad_trigger 扳机名白名单 */
const VPAD_TRIGGERS = new Set(['lt', 'rt']);
/** vpad_dpad 方向白名单（none = 回中；斜向为两个方向位并置，需 v0.7.12+ agent） */
const VPAD_DIRS = new Set(['up', 'down', 'left', 'right', 'up_left', 'up_right', 'down_left', 'down_right', 'none']);

/**
 * 校验并归一化手机端 mouse 载荷（v0.6.0+ 触摸板协议）。
 *
 * 返回归一化后的 op 载荷；非法返回 null（丢弃该信封的 mouse 部分，不影响
 * 同会话后续信封）。这里挡在 rt-align 一层，垃圾数据绝不流向 rust agent：
 *   - {a:'move',   dx, dy}        相对移动（像素）
 *   - {a:'button', button, kind}  按键（left|right|middle × click|press|release）
 *   - {a:'scroll', dx, dy}        滚轮（格，正数 = 向下/向右，与 enigo 一致）
 */
function normalizeMouseOp(m) {
  const int32 = (v) => {
    const n = Math.round(Number(v));
    return Number.isFinite(n) ? n : 0;
  };
  const clamp = (v, max) => Math.max(-max, Math.min(max, v));

  switch (m.a) {
    case 'move':
      return { a: 'move', dx: clamp(int32(m.dx), MOUSE_MOVE_MAX), dy: clamp(int32(m.dy), MOUSE_MOVE_MAX) };
    case 'button': {
      const button = String(m.button ?? '');
      const kind = String(m.kind ?? '');
      if (!MOUSE_BUTTONS.has(button) || !MOUSE_KINDS.has(kind)) return null;
      return { a: 'button', button, kind };
    }
    case 'scroll':
      return { a: 'scroll', dx: clamp(int32(m.dx), MOUSE_SCROLL_MAX), dy: clamp(int32(m.dy), MOUSE_SCROLL_MAX) };
    default:
      return null;
  }
}

/**
 * 校验并归一化手机端 vpad_* 指令（v0.7.0+ 虚拟手柄协议）。
 *
 * 返回白名单化后的 payload（可直接作为 agent.send 的 body）；非法返回 null。
 * 字段名与语义照搬 rust/input-agent/src/vpad.rs 的 parse_*：
 *   - {action:'vpad_init', vpad_slot:1..4}
 *   - {action:'vpad_release', vpad_handle} / {action:'vpad_release_all'}
 *   - {action:'vpad_button', vpad_handle, vpad_button, vpad_value_bool}
 *   - {action:'vpad_axis',   vpad_handle, vpad_axis, vpad_value:-1..1}
 *   - {action:'vpad_trigger',vpad_handle, vpad_trigger, vpad_value:0..1}
 *   - {action:'vpad_dpad',   vpad_handle, vpad_dir:up|down|left|right|up_left|up_right|down_left|down_right|none}
 * rust 端按 handle 维护「上一次」累积状态，客户端只发变化字段即可。
 */
function normalizeVpadOp(cmd) {
  if (cmd === null || typeof cmd !== 'object') return null;
  const action = String(cmd.action ?? '').toLowerCase();
  if (!VPAD_ACTIONS.has(action)) return null;
  const handle =
    typeof cmd.vpad_handle === 'string' ? cmd.vpad_handle.trim().slice(0, 32) : '';
  const out = { action };
  switch (action) {
    case 'vpad_init': {
      const slot = Math.round(Number(cmd.vpad_slot ?? 1));
      if (!(slot >= 1 && slot <= 4)) return null;
      out.vpad_slot = slot;
      return out;
    }
    case 'vpad_release':
      if (!handle) return null;
      out.vpad_handle = handle;
      return out;
    case 'vpad_release_all':
      return out;
    case 'vpad_button': {
      const button = String(cmd.vpad_button ?? '').trim().toLowerCase();
      if (!VPAD_BUTTONS.has(button) || typeof cmd.vpad_value_bool !== 'boolean') return null;
      if (!handle) return null;
      return { ...out, vpad_handle: handle, vpad_button: button, vpad_value_bool: cmd.vpad_value_bool };
    }
    case 'vpad_axis': {
      const axis = String(cmd.vpad_axis ?? '').trim().toLowerCase();
      const v = Number(cmd.vpad_value);
      if (!VPAD_AXES.has(axis) || !Number.isFinite(v)) return null;
      if (!handle) return null;
      return { ...out, vpad_handle: handle, vpad_axis: axis, vpad_value: Math.max(-1, Math.min(1, v)) };
    }
    case 'vpad_trigger': {
      const trigger = String(cmd.vpad_trigger ?? '').trim().toLowerCase();
      const v = Number(cmd.vpad_value);
      if (!VPAD_TRIGGERS.has(trigger) || !Number.isFinite(v)) return null;
      if (!handle) return null;
      return { ...out, vpad_handle: handle, vpad_trigger: trigger, vpad_value: Math.max(0, Math.min(1, v)) };
    }
    case 'vpad_dpad': {
      const dir = String(cmd.vpad_dir ?? '').trim().toLowerCase();
      if (!VPAD_DIRS.has(dir) || !handle) return null;
      return { ...out, vpad_handle: handle, vpad_dir: dir };
    }
    default:
      return null;
  }
}

/** 判断一段 text 是否形如 RT1 信封（直连模式区分加密/明文流量用）。 */
function looksLikeEnvelope(text) {
  if (typeof text !== 'string') return false;
  try {
    const o = JSON.parse(text);
    return o !== null && typeof o === 'object' &&
      typeof o.sid === 'string' &&
      typeof o.seq === 'number' &&
      typeof o.nonce === 'string' &&
      typeof o.ct === 'string';
  } catch {
    return false;
  }
}

class RtAlignSession extends EventEmitter {
  /**
   * @param {object} opts
   * @param {string} opts.key        配对 key（与手机端一致）
   * @param {object} opts.logger
   * @param {Function} opts.sendAck  (envelope: object) => void
   *                                 ACK 信封外发回调；传输层负责路由到手机
   *                                 （信封明文里有 applied_seq，phoneId 由上层记录）
   */
  constructor(opts) {
    super();
    this.logger = opts.logger;
    this._sendAckTransport = opts.sendAck;

    const derived = deriveFromKey(opts.key);
    this.key = opts.key;           // setKey() 用它判断是否真的要换
    this.room = derived.room; // 仅作 AAD 上下文标签，不再用于路由
    this.keyPhoneToPc = derived.keyPhoneToPc;
    this.keyPcToPhone = derived.keyPcToPhone;

    // 同步状态机
    this.mirror = '';          // 已注入内容模型（commit 后推进）
    this.desiredText = null;   // 最新解密全文
    this.desiredSeq = 0;
    this.lastSyncSid = '';     // 手机端会话号（换会话 = seq 域重置）
    this.phoneId = '';         // 最近一次解密信封里的手机路由标识
    this.enterMode = '';       // 最近一次快照携带的换行方式（'' = 未携带）
    this.busy = false;         // 按键计划已发出、未 commit
    this.busySince = 0;
    this.pendingFails = 0;     // 当前 desired 连续注入失败次数（成功 commit 或新快照归零）
    this.ackSeq = 0;
    this.sid = crypto.randomBytes(4).toString('hex');
    // 与 index.js 队列注入时相同的清洗规则（keepWhitespace）：mirror 必须记录
    // 「实际注入的文本」而不是手机端原文，否则零宽字符 / \r\n / 超长截断会让
    // mirror 与目标框内容永久差几个 grapheme（后续 diff 多删或重放）。
    this.maxTextLength =
      Number.isInteger(opts.maxTextLength) && opts.maxTextLength > 0
        ? opts.maxTextLength
        : DEFAULT_MAX_LENGTH;
    // 纯退格热键（无修饰键 click backspace）会真实删掉目标框末尾 1 个 grapheme，
    // 必须同步回退 mirror，否则后续快照仍按旧 mirror 长度回删（多删到本次输入之外）。
    // busy 期间到达的先记在这里，等 commit 后再兑现（见 _flushDeferredMirrorBackspaces）。
    this._deferredBackspaceCount = 0;
    // 删除量不可精确推断（按住自动重复 / 带修饰键的退格 / delete）时置位，
    // 表示 mirror 与目标框可能已脱钩；仅用于排障与告警，不影响后续 best-effort diff。
    this.mirrorUncertain = false;
    // 重放请求队列（v0.9.13+）：`replay:true` 快照不走 normal diff，直接整段
    // 追加注入。busy 期间到达的排队，等当前批次 commit 后再按序执行；当前
    // 在途的那条记在 _activeReplay（含派发时的 mirror 作为副本基线）。
    this._replayQueue = [];
    this._activeReplay = null;

    this.stats = {
      envelopesOk: 0, envelopesBad: 0, syncsApplied: 0, acksSent: 0, plaintextRejected: 0,
      mouseEvents: 0, mouseDropped: 0,
      vpadEvents: 0,
      imagesDone: 0, imagesIncomplete: 0,
      hotkeyMirrorBackspaces: 0,
      replaysApplied: 0,
    };
    this.imageRx = new RtImageRx({ logger: opts.logger });
    this.imageRx.on('image-complete', ({ id, bytes }) => {
      this.logger?.info('图片分片全部到齐，待写入剪贴板', { id, bytes: bytes.length });
    });
    this.imageRx.on('image-gc', ({ id, reason, got, total }) => {
      if (reason !== 'lru-evict' || got > 0) {
        this.logger?.info('不完整图片传输已释放', { id, reason, got, total });
      }
    });

    // 看门狗自驱动：commit 事件若因队列溢出等丢失，busy 会卡死（relay-client 时代由
    // 快照拉取定时器顺带驱动，独立成引擎后自备 30s 巡检）
    this._watchdogTimer = setInterval(() => this.busyWatchdog(), 30000);
    this._watchdogTimer.unref?.();
  }

  /**
   * 换一把配对 key（统一登录下服务端会在 registered 帧里下发权威 sessionKey）。
   *
   * 只重推导密钥、不动同步状态：mirror / desiredSeq / busy 描述的是"注入了什么"，
   * 与"用哪把 key 解密"无关；换 key 时把状态清零反而会让已注入内容被重复补打。
   * 与对端 key 不一致的表现为紧接着的 decrypt-error，日志会直说。
   */
  setKey(key) {
    if (!key || key === this.key) return false;
    const derived = deriveFromKey(key);
    this.key = key;
    this.room = derived.room;
    this.keyPhoneToPc = derived.keyPhoneToPc;
    this.keyPcToPhone = derived.keyPcToPhone;
    this.logger?.info('align 会话密钥已切换为服务端下发值');
    return true;
  }

  /** 停止内部定时器（上层优雅退出时调用；unref 下不调也不阻塞进程退出）。 */
  dispose() {
    if (this._watchdogTimer) {
      clearInterval(this._watchdogTimer);
      this._watchdogTimer = null;
    }
  }

  // ================= 入向 =================

  /**
   * 喂入手机端发来的一条 text。
   * 返回 'envelope'（已受理）| 'plaintext'（非信封，直连模式拒绝）| 'duplicate'。
   */
  handleIncoming(text) {
    if (!looksLikeEnvelope(text)) {
      this.stats.plaintextRejected += 1;
      this.logger?.warn('align 模式拒绝非信封文本', { len: String(text ?? '').length });
      return 'plaintext';
    }
    let envelope;
    try {
      envelope = JSON.parse(text);
    } catch {
      this.stats.envelopesBad += 1;
      return 'duplicate';
    }
    return this._handleEnvelope(envelope);
  }

  _handleEnvelope(envelope) {
    const seq = Number(envelope.seq) || 0;
    const sid = String(envelope.sid ?? '');

    let plain;
    try {
      plain = open(this.keyPhoneToPc, buildAad(this.room, DIR_P2C, seq), envelope);
    } catch (e) {
      this.stats.envelopesBad += 1;
      // 解密失败 = 对端 key 不一致或密文被动过；不崩溃，交给统计与事件
      this.logger?.error('input decrypt failed', { seq, error: e.message });
      this.emit('decrypt-error', { seq });
      return 'duplicate';
    }

    // 快捷键指令（v0.5.4+）：hotkey 是「事件」而非「快照」，在 seq 去重
    // 之前处理——重复点击应该重复生效，且不得碰快照状态机（不更新
    // lastSyncSid / desiredSeq / desiredText，不设 busy、不进 _dispatch）。
    // 协议：hotkey 数组末位是主键、其余是修饰键（['win','r'] = Win+R）。
    // kind（v0.9.3+ 按住原语）：click（缺省，旧手机端不携带）/ press / release
    // ——press+release 两段式组成「按住」，PC 端引擎由 OS 自动重复接管连发。
    // 与 mouse 载荷同款白名单：垃圾 kind 在这里丢弃，绝不流向 rust agent。
    if (Array.isArray(plain.hotkey) && plain.hotkey.length > 0) {
      const main = String(plain.hotkey[plain.hotkey.length - 1]);
      const modifiers = plain.hotkey.slice(0, -1).map(String);
      let kind = 'click';
      if (plain.kind !== undefined && plain.kind !== null) {
        const k = String(plain.kind).toLowerCase();
        if (k === 'click' || k === 'press' || k === 'release') {
          kind = k;
        } else {
          this.stats.envelopesBad += 1;
          this.logger?.warn('align 丢弃非法 hotkey kind', { seq, kind: String(plain.kind) });
          return 'duplicate';
        }
      }
      this.phoneId = typeof plain.phoneId === 'string' ? plain.phoneId : '';
      this.stats.envelopesOk += 1;
      // 会编辑目标输入框内容的按键（纯退格）要推进 mirror，否则手机端空框退格
      // 删掉 PC 一个字符后 mirror 仍记得旧全文，下一条快照 diff 会把多出来的
      // 长度全回删（删到本次输入之外 / 删掉之前的文字）或重放字符。
      this._noteHotkeyTextEffect(main, modifiers, kind, seq);
      this._sendAck(seq); // 直接回「已受理」：无按键计划需要 commit
      this.emit('op', { op: 'hotkey', key: main, modifiers, kind, seq });
      return 'envelope';
    }

    // 鼠标事件（v0.6.0+ 触摸板）：与 hotkey 同属「事件」语义——seq 去重之前
    // 处理、不碰快照状态机。与 hotkey 的差异：
    //   * 高频（移动 30-60Hz），不回 ACK——ACK 流量会翻倍且手机端不依赖
    //     逐笔确认（连接级 e2eConfirmed 由文字/快捷键的 ACK 建立）；
    //   * 载荷先过 normalizeMouseOp 白名单，垃圾数据在这里丢弃，绝不流向
    //     rust agent。
    if (plain.mouse !== null && typeof plain.mouse === 'object') {
      const mouse = normalizeMouseOp(plain.mouse);
      if (mouse === null) {
        this.stats.envelopesBad += 1;
        this.logger?.warn('align 丢弃非法 mouse 载荷', { seq });
        return 'duplicate';
      }
      this.phoneId = typeof plain.phoneId === 'string' ? plain.phoneId : '';
      this.stats.envelopesOk += 1;
      this.stats.mouseEvents += 1;
      this.emit('op', { op: 'mouse', mouse, seq });
      return 'envelope';
    }

    // 虚拟手柄指令（v0.7.0+ vpad_* 通道）：与 mouse 同属「事件」语义——
    // seq 去重之前处理、不碰快照状态机、不回 ACK（按键/扳机/十字键都是
    // 状态型指令，rust 端按 handle 维护累积状态，重放同值无副作用，但
    // 保序由执行器的串行链保证）。载荷先过 normalizeVpadOp 白名单
    // （字段集与 rust vpad.rs parse_* 一致），垃圾数据绝不流向 agent。
    if (plain.vpad !== null && typeof plain.vpad === 'object') {
      const cmd = normalizeVpadOp(plain.vpad);
      if (cmd === null) {
        this.stats.envelopesBad += 1;
        this.logger?.warn('align 丢弃非法 vpad 载荷', { seq });
        return 'duplicate';
      }
      this.phoneId = typeof plain.phoneId === 'string' ? plain.phoneId : '';
      this.stats.envelopesOk += 1;
      this.stats.vpadEvents += 1;
      this.emit('op', { op: 'vpad', cmd, seq });
      return 'envelope';
    }

    // 图片传输（v0.8.0+ 文件模块）：与 hotkey 同属「事件」语义——seq 去重
    // 之前处理、不碰快照状态机。ACK 策略（与 hotkey 的「已受理」不同，这里
    // ACK 有精确语义，手机端靠它驱动进度条与续传）：
    //   begin / chunk：受理即 ACK = 「这块缓冲我已落袋」，重试据此只补缺口；
    //   chunk 校验失败不 ACK：客户端超时后补发该块；
    //   end：到齐且剪贴板写入成功才 ACK（见 imageDelivered）——最后一块的
    //        ACK = 整图完成；不齐则保留缓冲等续传，同样不 ACK。
    if (plain.img !== null && typeof plain.img === 'object') {
      const img = normalizeImageOp(plain.img);
      if (img === null) {
        this.stats.envelopesBad += 1;
        this.logger?.warn('align 丢弃非法 img 载荷', { seq });
        return 'duplicate';
      }
      this.phoneId = typeof plain.phoneId === 'string' ? plain.phoneId : '';
      this.stats.envelopesOk += 1;
      switch (img.op) {
        case 'begin': {
          const r = this.imageRx.begin(img);
          if (r.ok) {
            this.logger?.info('图片传输开始', {
              id: img.id, n: img.n, size: img.size, resumed: r.resumed,
            });
            this._sendAck(seq);
          } else {
            this.logger?.warn('图片 begin 被拒', { id: img.id });
          }
          break;
        }
        case 'chunk': {
          const r = this.imageRx.chunk(img);
          if (r.ok) {
            // debug：排障「手机端进度不动」时的关键流向——每块的受理与确认
            this.logger?.debug('img chunk 已确认落袋', {
              seq, i: img.i, got: r.got, total: r.total,
            });
            this._sendAck(seq);
          }
          break;
        }
        case 'end': {
          const r = this.imageRx.end(img);
          if (r.complete) {
            this.stats.imagesDone += 1;
            // 完整载荷交给上层落剪贴板（图片）或落盘+复制（文件）；
            // 成功后上层回调 imageDelivered(seq)
            this.emit('op', {
              op: 'image', image: r.bytes, seq,
              mime: r.mime ?? 'image/jpeg', name: r.name ?? null,
            });
          } else {
            this.stats.imagesIncomplete += 1;
            this.logger?.warn('图片传输不完整，保留缓冲等待续传', {
              id: img.id, got: r.got, total: r.total,
            });
          }
          break;
        }
        case 'abort': {
          this.imageRx.abort(img);
          this._sendAck(seq);
          break;
        }
        default:
          break;
      }
      return 'envelope';
    }

    // 手机端重启会换 sid 且 seq 归零：新会话无条件接受
    if (sid !== this.lastSyncSid) {
      this.logger?.info('input session detected', { sid, prev: this.lastSyncSid });
      this.lastSyncSid = sid;
      this.desiredSeq = 0;
    } else if (seq <= this.desiredSeq) {
      // 只按会话内单调 seq 去重：发送模式 Enter 提交后 desiredText 归零为 null，
      // 旧条件「desiredText !== null 才去重」在归零后放行了任何旧 seq 快照——
      // 迟到/重发的旧快照会按 mirror='' 整条重新注入（重放字符 / 重发一次 Enter）。
      return 'duplicate';
    }

    if (typeof plain.text !== 'string') return 'duplicate';

    // 与注入队列（index.js sanitize）保持同一口径：mirror / desired 必须是
    // 「实际注入的文本」（去零宽字符、统一换行、超长截断），否则 mirror 与目标框
    // 永久差几个字符，之后每次删改都会多删或重放。
    const cleaned = sanitize(plain.text, {
      keepWhitespace: true,
      maxLength: this.maxTextLength,
    });
    if (cleaned.truncated) {
      this.logger?.warn('align 快照文本超长已截断', {
        originalLength: cleaned.originalLength,
        maxLength: this.maxTextLength,
      });
    }

    this.stats.envelopesOk += 1;
    this.phoneId = typeof plain.phoneId === 'string' ? plain.phoneId : '';
    this.enterMode = ENTER_MODES.has(plain.enterMode) ? plain.enterMode : '';
    this.desiredSeq = seq;
    this.pendingFails = 0; // 新快照 / 重放 = 新的尝试机会

    // v0.9.13+ 重放标志：严格布尔 true 才生效；非法值忽略并告警（按普通快照处理）。
    let isReplay = false;
    if (plain.replay !== undefined && plain.replay !== null) {
      if (plain.replay === true) {
        isReplay = true;
      } else if (plain.replay !== false) {
        this.logger?.warn('align 忽略非法 replay 字段（仅接受布尔）', {
          seq,
          replay: plain.replay,
        });
      }
    }

    if (isReplay) {
      // 重放是独立的整段追加动作：不进入普通快照 coalescing / diff；清掉
      // pending desired，避免它在重放 commit 后按旧 desired 把副本回删。
      this.desiredText = null;
      if (cleaned.text === '') {
        // 空文本重放 = 无操作，只回 ACK
        this._sendAck(seq);
        return 'envelope';
      }
      this._replayQueue.push({ text: cleaned.text, seq, enterMode: this.enterMode });
      this._dispatch();
      return 'envelope';
    }

    this.desiredText = cleaned.text;
    this._dispatch();
    return 'envelope';
  }

  /**
   * 会改动目标输入框内容的 hotkey 对 mirror 的影响。
   *
   * 纯退格（无修饰键 click backspace，如 fr 虚拟字符空框退格 / 退格快捷键）
   * 必定删掉末尾 1 个 grapheme，可以精确回退 mirror；按住（kind=press，由 OS
   * 自动重复接管次数）按 1 个估算并标 uncertain；带修饰键的退格（Ctrl+Backspace
   * 删词）与 delete 删除量不可知，只标 uncertain 并告警。
   */
  _noteHotkeyTextEffect(key, modifiers, kind, seq) {
    const hasModifiers = modifiers.length > 0;
    if (key === 'backspace') {
      if (kind === 'click') {
        if (hasModifiers) {
          this.mirrorUncertain = true;
          this.logger?.warn('align：带修饰键的退格热键无法精确推进 mirror', {
            seq,
            modifiers,
          });
        } else {
          this.stats.hotkeyMirrorBackspaces += 1;
          this._scheduleMirrorBackspaces(1);
        }
        return;
      }
      if (kind === 'press') {
        if (!hasModifiers) {
          this.stats.hotkeyMirrorBackspaces += 1;
          this._scheduleMirrorBackspaces(1);
        }
        this.mirrorUncertain = true;
        this.logger?.warn('align：按住退格的自动重复次数不可知，mirror 仅按 1 个估算', {
          seq,
          modifiers,
        });
      }
      // release 只松键，不再改文本；若 press 已被估算过则无需重复处理。
      return;
    }
    if (key === 'delete' && kind !== 'release') {
      this.mirrorUncertain = true;
      this.logger?.warn('align：delete 热键的删除位置不可知，mirror 不推进', { seq, modifiers });
    }
  }

  /**
   * 安排一次「PC 实际删掉末尾 1 个 grapheme」。
   *
   * 非 busy：此刻没有在途快照计划，队列里该热键排在后续快照之前，立即回退
   * mirror 可让紧随其后的快照 diff 从真实内容出发。
   * busy：在途计划尚未 commit，后来的快照会在 commitApplied 里重算计划；
   * 先计数，等 commit 把 mirror 推进到在途文本后再统一兑现（队列顺序也是
   * commit → 热键 → 下一批快照按键，正好对齐）。
   */
  _scheduleMirrorBackspaces(n) {
    if (n <= 0) return;
    if (this.busy) {
      this._deferredBackspaceCount += n;
      return;
    }
    this._popMirrorBackspaces(n);
  }

  /** 把 mirror 末尾回退 n 个 grapheme（空 mirror 则无操作）。 */
  _popMirrorBackspaces(n) {
    let left = n;
    while (left > 0 && this.mirror) {
      const gs = graphemes(this.mirror);
      if (gs.length === 0) break;
      gs.pop();
      this.mirror = gs.join('');
      left -= 1;
    }
  }

  /** 兑现 busy 期间排队的热键退格（commitApplied / commitFailed / 看门狗调用）。 */
  _flushDeferredMirrorBackspaces() {
    if (this._deferredBackspaceCount <= 0) return;
    const n = this._deferredBackspaceCount;
    this._deferredBackspaceCount = 0;
    this._popMirrorBackspaces(n);
  }

  /**
   * 发出一个重放批次：整段 type（不回删、不看 mirror diff）+ commit。
   * 调用方保证当前 !busy 且重放文本非空。
   */
  _emitReplay(item) {
    this.busy = true;
    this.busySince = Date.now();
    this._activeReplay = {
      text: item.text,
      seq: item.seq,
      enterMode: item.enterMode,
      // 副本要接在「派发这一刻目标框已有内容」之后；commit 后 mirror 用
      // baseMirror + text 记录真实目标内容，保证 mirror 仍是已注入内容模型。
      baseMirror: this.mirror,
    };
    this.stats.syncsApplied += 1;
    this.stats.replaysApplied += 1;
    const op = { op: 'type', text: item.text, seq: item.seq, replay: true };
    if (item.enterMode) op.enterMode = item.enterMode;
    this.emit('op', op);
    this.emit('op', { op: 'commit', seq: item.seq, text: item.text, replay: true });
  }

  /**
   * 把 mirror → desiredText 的按键计划发出去（普通快照路径）；
   * 有排队中的重放请求时优先按序执行重放（整段追加，不回删）。
   * busy 期间只更新 desiredText / replay 队列，commit 后自动续跑。
   */
  _dispatch() {
    if (this.busy) return;
    if (this._replayQueue.length > 0) {
      const next = this._replayQueue.shift();
      this._emitReplay(next);
      return;
    }
    if (this.desiredText === null) return;
    const plan = planTransition(this.mirror, this.desiredText);
    if (plan.backspaces === 0 && plan.insert === '') {
      // 目标已达成（重复快照），仍需补 ACK 推进手机端确认
      this._sendAck(this.desiredSeq);
      return;
    }
    this.busy = true;
    this.busySince = Date.now();
    const seq = this.desiredSeq;
    const text = this.desiredText;
    this.stats.syncsApplied += 1;
    if (plan.backspaces > 0) {
      this.emit('op', { op: 'backspace', count: plan.backspaces, seq });
    }
    if (plan.insert !== '') {
      // enterMode 随最新快照切换：busy 期间来了新快照，commit 后的续跑用新模式
      const op = { op: 'type', text: plan.insert, seq };
      if (this.enterMode) op.enterMode = this.enterMode;
      this.emit('op', op);
    }
    // commit 是「本批计划完成」的界碑：上层在注入成功后回调 commitApplied
    this.emit('op', { op: 'commit', seq, text });
  }

  // ================= 出向 / 推进 =================

  /**
   * 上层确认某批按键已成功注入。推进 mirror、发 ACK、续跑剩余 desired / 重放。
   *
   * 发送模式（enter）下快照以 '\n' 结尾 = 手机端「发送」：目标 IM 发出消息后
   * 输入框清空，mirror 必须归零与手机端的清空对齐——否则下一条会先回删整条
   * 已发送内容。归零时若没有更新的快照在途，同时清 desiredText：否则
   * 「mirror 归零 vs desired 仍是刚发文本」会触发重打，造成重复发送。
   */
  commitApplied(seq, text) {
    if (!this.busy) return;
    const activeReplay = this._activeReplay;
    this._activeReplay = null;
    if (activeReplay) {
      // 重放：目标框原有内容后面多了一份 text 副本（若 enter 发送导致清空则归零）
      this.mirror = activeReplay.baseMirror + text;
      if (
        activeReplay.enterMode === 'enter' &&
        typeof text === 'string' &&
        text.endsWith('\n')
      ) {
        this.mirror = '';
      }
    } else {
      this.mirror = text;
      if (this.enterMode === 'enter' && typeof text === 'string' && text.endsWith('\n')) {
        this.mirror = '';
        if (this.desiredText === text) this.desiredText = null;
      }
    }
    // busy 期间收到的退格热键在 commit 之后执行（队列顺序），此刻把它们的
    // 删除量从刚推进的 mirror 里扣掉，再重算下一批快照计划。
    this._flushDeferredMirrorBackspaces();
    this.busy = false;
    this.busySince = 0;
    this.pendingFails = 0;
    this._sendAck(seq);
    if (
      this._replayQueue.length > 0 ||
      (this.desiredText !== null && this.desiredText !== this.mirror)
    ) {
      this._dispatch();
    }
  }

  /**
   * 上层报告本批按键注入失败（如 rust agent 拒绝 backspace）。
   * mirror 必须保持不动——它代表屏幕真实状态，假推进会造成永久错位。
   * 立即重试至多 PLAN_RETRIES 次（agent 可能只是瞬时故障），超过后挂起，
   * 等下一条快照到来时按真实 mirror 重新 diff 自愈。
   */
  commitFailed(seq) {
    if (!this.busy) return;
    this.busy = false;
    this.busySince = 0;
    // 失败重试的按键计划会排在已入队的退格热键之后执行，先把 deferred 兑现，
    // 让重试计划按热键删过之后的真实 mirror 计算。
    this._flushDeferredMirrorBackspaces();
    this.pendingFails += 1;
    if (this.pendingFails <= PLAN_RETRIES) {
      this.logger?.warn('按键计划注入失败，重试', { seq, attempt: this.pendingFails });
      if (this._activeReplay) {
        // 重放失败：原样重试同一段 text（baseMirror 保持首次派发时的值）
        this._emitReplay(this._activeReplay);
        return;
      }
      this._dispatch();
      return;
    }
    this._activeReplay = null;
    this.logger?.error('按键计划连续注入失败，挂起等待下一条快照', {
      seq,
      attempts: this.pendingFails,
    });
    this.emit('plan-stalled', { seq, attempts: this.pendingFails });
  }

  /**
   * 上层报告「剪贴板写入成功」。补发该图 end 信封的 ACK——手机端收到
   * 最后一块的确认即认为整图成功。失败时上层不调用本方法，手机端超时
   * 后按同 id 续传（缓冲仍在，只补缺口）。
   */
  imageDelivered(seq) {
    this._sendAck(seq);
  }

  _sendAck(appliedSeq) {
    if (typeof this._sendAckTransport !== 'function') return;
    this.ackSeq += 1;
    const envelope = seal(
      this.keyPcToPhone,
      buildAad(this.room, DIR_C2P, this.ackSeq),
      { applied_seq: appliedSeq, ts: Date.now() },
      { sid: this.sid, seq: this.ackSeq },
    );
    try {
      this._sendAckTransport(envelope);
      this.stats.acksSent += 1;
      this.emit('ack-sent', { appliedSeq });
    } catch (e) {
      this.logger?.warn('ack send failed', { appliedSeq, error: e.message });
    }
  }

  /**
   * busy 看门狗：commit 事件若因队列溢出等原因丢失，busy 会永久卡住。
   * 超过 2 分钟未 commit 就强制复位，按 mirror → 最新 desired 重新 diff（自愈）。
   */
  busyWatchdog() {
    // 看门狗每次巡检顺带检查图片半成品的保留期（不另起定时器）
    this.imageRx.gc();
    if (!this.busy || !this.busySince) return;
    if (Date.now() - this.busySince < 120000) return;
    this.logger?.warn('busy watchdog fired, resetting pending ops', {
      seq: this.desiredSeq,
      stuckMs: Date.now() - this.busySince,
    });
    this.busy = false;
    this.busySince = 0;
    this._flushDeferredMirrorBackspaces();
    this._dispatch();
  }
}

module.exports = { RtAlignSession, looksLikeEnvelope, normalizeMouseOp, normalizeVpadOp };
