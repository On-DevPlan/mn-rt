'use strict';

/**
 * Rust input-agent 子进程管理器。
 *
 * 关键设计（需求文档 4.2.2 第 4 条）：
 *   * Node 业务层 <-> Rust 子进程通过 stdio 管道通信，单行 JSON，`\n` 分隔；
 *   * 刻意不使用 FFI/ABI，子进程崩溃不会拖垮 Node 主进程（故障隔离）；
 *   * exit/close 事件触发自动重启（等待 2s）；
 *   * 心跳检测（ping）判定卡死，超时强制重启；
 *   * 正常退出时优雅关闭子进程。
 *
 * 由于「一条输入完成再处理下一条」（串行队列在 queue.js），
 * 这里对每条指令采用独立 Promise 的方式按顺序调用即可，
 * 同时仍保留 inFlight 标记防止误用。
 */

const { spawn } = require('child_process');
const path = require('path');
const fs = require('fs');

/** 子进程状态 */
const STATE = {
  STOPPED: 'stopped',
  STARTING: 'starting',
  READY: 'ready',
  RESTARTING: 'restarting',
  STOPPING: 'stopping',
};

class AgentManager {
  /**
   * @param {object} opts
   * @param {string} opts.binaryPath        Rust 二进制绝对路径
   * @param {object} opts.logger
   * @param {number} [opts.restartDelayMs]  崩溃后重启延迟，默认 2000
   * @param {number} [opts.requestTimeoutMs]单条指令超时（作为心跳兜底），默认 30000
   * @param {number} [opts.heartbeatMs]     空闲心跳间隔，默认 15000
   * @param {number} [opts.maxRestarts]     连续快速重启上限，超过则停止并告警，默认 10
   */
  constructor(opts) {
    this.binaryPath = opts.binaryPath;
    this.logger = opts.logger;
    this.restartDelayMs = opts.restartDelayMs ?? 2000;
    this.requestTimeoutMs = opts.requestTimeoutMs ?? 30000;
    this.heartbeatMs = opts.heartbeatMs ?? 15000;
    this.maxRestarts = opts.maxRestarts ?? 10;

    this.child = null;
    this.state = STATE.STOPPED;
    this.shuttingDown = false;
    this.restartCount = 0;
    this.lastStartAt = 0;
    this.heartbeatTimer = null;
    this.restartTimer = null;
    // 引擎协议代数：1 = 无 kind 支持（hotkey 只有单击），2+ = 支持
    // kind=press/release「按住」原语。启动探测 + 心跳持续刷新；
    // 探测未回来前按 1 处理（宁可降级，不赌新特性）。
    this.proto = 1;
    // 注入引擎版本号（ping 应答的 version 字段，由 build.rs 从 client/package.json
    // 写入）；旧引擎不上报 → null。供 doctor / 排障判断是否跑着 npx 缓存里的旧二进制。
    this.version = null;

    this._stdoutBuffer = '';
    /** 等待中的请求：FIFO，子进程按序应答，因此队首即当前请求 */
    this._pending = [];

    this.stats = { spawned: 0, restarts: 0, crashes: 0, timeouts: 0, commands: 0, failures: 0 };
  }

  /** 启动子进程。若已启动则直接返回。 */
  start() {
    if (this.child) return this.child;

    if (!fs.existsSync(this.binaryPath)) {
      throw new Error(`input-agent binary not found: ${this.binaryPath}`);
    }
    try {
      fs.accessSync(this.binaryPath, fs.constants.X_OK);
    } catch {
      // 从 npm 包解压后可能丢失可执行位，这里自动补上
      try {
        fs.chmodSync(this.binaryPath, 0o755);
        this.logger?.debug('restored executable bit', { binaryPath: this.binaryPath });
      } catch (e) {
        this.logger?.warn('binary is not executable and chmod failed', {
          binaryPath: this.binaryPath,
          error: e.message,
        });
      }
    }

    this.state = STATE.STARTING;
    this.lastStartAt = Date.now();
    this._stdoutBuffer = '';

    this.logger?.info('spawning rust input-agent', { binaryPath: this.binaryPath });

    this.child = spawn(this.binaryPath, [], {
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
      // 不继承 shell，避免注入风险
      shell: false,
    });
    this.stats.spawned += 1;

    this.child.stdout.setEncoding('utf8');
    this.child.stdin.setDefaultEncoding?.('utf8');

    this.child.stdout.on('data', (chunk) => this._onStdout(chunk));

    this.child.stderr.setEncoding('utf8');
    this.child.stderr.on('data', (chunk) => {
      const text = String(chunk).trimEnd();
      if (text) this.logger?.debug(`[input-agent] ${text}`);
    });

    this.child.on('error', (e) => {
      this.logger?.error('failed to spawn input-agent', { error: e.message });
      this._failAllPending(new Error(`input-agent spawn error: ${e.message}`));
      this._scheduleRestart('spawn-error');
    });

    this.child.on('exit', (code, signal) => {
      const wasShuttingDown = this.shuttingDown;
      const uptime = Date.now() - this.lastStartAt;
      this.logger?.warn('input-agent exited', { code, signal, uptimeMs: uptime });
      this._failAllPending(new Error(`input-agent exited (code=${code}, signal=${signal})`));
      this.child = null;
      this._clearHeartbeat();

      if (wasShuttingDown) {
        this.state = STATE.STOPPED;
        return;
      }
      // 非正常退出视为崩溃
      if (code !== 0 || signal) this.stats.crashes += 1;
      this._scheduleRestart(`exit code=${code} signal=${signal}`);
    });

    this.state = STATE.READY;
    this._startHeartbeat();

    // 协议能力探测：proto ≥2 的引擎会在 ping 应答里带 proto 字段。
    // 旧引擎无该字段 → 保持 proto=1，hotkey 的 press/release 自动降级
    // （见 hotkey()）。失败静默：失败只意味着这次没探到，心跳会继续刷新。
    // 结果用 info 级上报：serve 启动输出里要能直接看到「当前跑的引擎是哪一版」
    //（0.9.9 用 debug 级打过一次，默认日志级别下完全看不见）。
    this._send({ action: 'ping' }, 5000)
      .then((res) => {
        this.proto = Number.isFinite(res?.proto) ? res.proto : 1;
        this.version = typeof res?.version === 'string' && res.version ? res.version : null;
        this.logger?.info(
          this.version
            ? `注入引擎已握手（v${this.version}）`
            : '注入引擎已握手（旧版引擎，未上报版本号）',
          { proto: this.proto, version: this.version },
        );
      })
      .catch(() => {});
    return this.child;
  }

  /** 处理子进程 stdout：按行切分并交给等待队列队首。 */
  _onStdout(chunk) {
    this._stdoutBuffer += String(chunk);
    let idx;
    // 逐行消费，最后一段可能是不完整行，留在 buffer 里等下一个 data 事件
    while ((idx = this._stdoutBuffer.indexOf('\n')) >= 0) {
      const line = this._stdoutBuffer.slice(0, idx).trim();
      this._stdoutBuffer = this._stdoutBuffer.slice(idx + 1);
      if (!line) continue;
      this._deliverLine(line);
    }
    // 防御：buffer 异常膨胀说明协议错乱
    if (this._stdoutBuffer.length > 1024 * 1024) {
      this.logger?.error('stdout buffer overflow, resetting');
      this._stdoutBuffer = '';
    }
  }

  _deliverLine(line) {
    let parsed;
    try {
      parsed = JSON.parse(line);
    } catch {
      this.logger?.warn('unparseable line from input-agent', { line: line.slice(0, 300) });
      return; // 无法解析的行无法对应到具体请求，丢弃并继续
    }
    const pending = this._pending.shift();
    if (!pending) {
      this.logger?.debug('unexpected response with no pending request', { parsed });
      return;
    }
    clearTimeout(pending.timer);
    pending.resolve(parsed);
  }

  _failAllPending(err) {
    while (this._pending.length) {
      const p = this._pending.shift();
      clearTimeout(p.timer);
      p.reject(err);
    }
  }

  _clearHeartbeat() {
    if (this.heartbeatTimer) {
      clearInterval(this.heartbeatTimer);
      this.heartbeatTimer = null;
    }
  }

  _startHeartbeat() {
    this._clearHeartbeat();
    if (this.heartbeatMs <= 0) return;
    this.heartbeatTimer = setInterval(() => {
      // 仅在空闲时心跳，避免与正常指令抢答
      if (this._pending.length > 0 || this.state !== STATE.READY) return;
      this._send({ action: 'ping' }, this.heartbeatMs)
        .then((res) => {
          if (!res?.ok) this.logger?.warn('heartbeat returned not-ok', { res });
          // 心跳顺带刷新版本号：引擎重启后可能换了一份二进制
          if (typeof res?.version === 'string' && res.version) this.version = res.version;
        })
        .catch((e) => {
          this.stats.timeouts += 1;
          this.logger?.error('heartbeat failed, agent considered hung', { error: e.message });
          this._killAndRestart('heartbeat-timeout');
        });
    }, this.heartbeatMs);
    this.heartbeatTimer.unref?.();
  }

  /** 按需求：崩溃后等待 2s 自动重启；连续快速重启超限则告警停止。 */
  _scheduleRestart(reason) {
    if (this.shuttingDown) return;
    if (this.restartTimer) return;

    const uptime = Date.now() - this.lastStartAt;
    // 存活 < 5s 视为快速重启
    if (uptime < 5000) {
      this.restartCount += 1;
    } else {
      this.restartCount = 0;
    }

    if (this.restartCount > this.maxRestarts) {
      this.state = STATE.STOPPED;
      this.logger?.error(
        'input-agent keeps crashing, giving up auto-restart. check platform permissions.',
        { restarts: this.restartCount, binaryPath: this.binaryPath },
      );
      return;
    }

    this.state = STATE.RESTARTING;
    this.stats.restarts += 1;
    this.logger?.warn(`restarting input-agent in ${this.restartDelayMs}ms`, { reason });
    this.restartTimer = setTimeout(() => {
      this.restartTimer = null;
      if (this.shuttingDown) return;
      try {
        this.start();
      } catch (e) {
        this.logger?.error('restart failed', { error: e.message });
        this._scheduleRestart('restart-failed');
      }
    }, this.restartDelayMs);
    this.restartTimer.unref?.();
  }

  _killAndRestart(reason) {
    const child = this.child;
    this._failAllPending(new Error(`agent killed: ${reason}`));
    if (!child) {
      this._scheduleRestart(reason);
      return;
    }
    this.shuttingDown = false; // 仍属「重启」而非「退出」
    this._childExitReason = reason;
    this.logger?.warn('killing hung input-agent', { reason, pid: child.pid });
    // 先 SIGTERM，超时后 SIGKILL
    child.kill('SIGTERM');
    const escalate = setTimeout(() => {
      if (this.child === child) {
        this.logger?.warn('SIGTERM ineffective, sending SIGKILL', { pid: child.pid });
        try { child.kill('SIGKILL'); } catch { /* ignore */ }
      }
    }, 2000);
    escalate.unref?.();
  }

  /**
   * 发送一条指令并等待结果。
   * @param {object} payload 例如 { action: 'type_text', text: '...' }
   * @param {number} [timeoutMs]
   * @returns {Promise<{ok:boolean,msg?:string}>}
   */
  send(payload, timeoutMs = this.requestTimeoutMs) {
    this.stats.commands += 1;
    return this._send(payload, timeoutMs);
  }

  /**
   * 写入一张图片到系统剪贴板（v0.8.0+ 文件模块·实时拍照）。
   * 写剪贴板是幂等动作，失败可整条重试；大图解码留足超时余量。
   * @param {string} data      base64 编码的完整图片（JPEG/PNG，≤12MB 原始字节）
   * @param {string} [format]  'jpeg' | 'png'——仅提示，引擎按字节魔数嗅探真实格式
   * @param {number} [timeoutMs]
   * @returns {Promise<{ok:boolean,msg?:string,bytes?:number}>}
   */
  setClipboardImage(data, format = 'jpeg', timeoutMs = 20000) {
    return this.send({ action: 'set_clipboard_image', data, format }, timeoutMs);
  }

  /**
   * 把一组绝对路径以 CF_HDROP 复制到剪贴板（v0.9.0+ 文件模块·上传文件）。
   * 路径由上层先把收到的文件落盘后提供——剪贴板里的「文件」是磁盘引用，
   * 不是字节。写剪贴板幂等，失败可整条重试。
   * @param {string[]} paths  绝对路径列表（≤16 条）
   * @param {number} [timeoutMs]
   * @returns {Promise<{ok:boolean,msg?:string,count?:number}>}
   */
  setClipboardFiles(paths, timeoutMs = 20000) {
    return this.send({ action: 'set_clipboard_files', paths }, timeoutMs);
  }

  _send(payload, timeoutMs) {
    return new Promise((resolve, reject) => {
      if (!this.child || !this.child.stdin || this.child.stdin.destroyed) {
        // 子进程不可用时尝试拉起一次，仍失败则直接报错
        try {
          this.start();
        } catch (e) {
          this.stats.failures += 1;
          return reject(new Error(`input-agent unavailable: ${e.message}`));
        }
      }

      // debug：指令流向注入引擎——排障时看「发没发、发了什么、多大」
      this.logger?.debug('agent ← cmd', {
        action: payload.action,
        textLen: payload.text?.length,
        dataB64Len: payload.data?.length,
        paths: payload.paths?.length,
        combo: payload.modifiers ? [...payload.modifiers, payload.key].join('+') : payload.key,
      });
      const line = `${JSON.stringify(payload)}\n`;
      const entry = {
        payload,
        resolve,
        reject,
        timer: setTimeout(() => {
          // 从等待队列里摘除自己
          const i = this._pending.indexOf(entry);
          if (i >= 0) this._pending.splice(i, 1);
          this.stats.timeouts += 1;
          this.stats.failures += 1;
          reject(new Error(`input-agent request timeout after ${timeoutMs}ms`));
          // 超时说明子进程可能卡死，主动重启
          this._killAndRestart('request-timeout');
        }, timeoutMs),
      };
      entry.timer.unref?.();
      this._pending.push(entry);

      try {
        this.child.stdin.write(line, (err) => {
          if (err) {
            const i = this._pending.indexOf(entry);
            if (i >= 0) this._pending.splice(i, 1);
            clearTimeout(entry.timer);
            this.stats.failures += 1;
            reject(err);
          }
        });
      } catch (e) {
        const i = this._pending.indexOf(entry);
        if (i >= 0) this._pending.splice(i, 1);
        clearTimeout(entry.timer);
        this.stats.failures += 1;
        reject(e);
      }
    });
  }

  /**
   * 便捷方法：注入文本。`expectFocus` 对齐模式校验：与当前焦点不符则 rust 拒注并回 focus_drift。
   * `opts.enterMode`：文本中 '\n' 的换行方式，透传给 rust 的 enter_mode 字段：
   *   * 'enter'       —— '\n' 处显式单击 Enter；
   *   * 'shift_enter' —— '\n' 处敲 Shift+Enter（「Enter=发送」的输入框里换行）；
   *   * 缺省          —— 旧行为（'\n' 作为普通字符注入）。
   */
  async typeText(text, timeoutMs, expectFocus = null, { enterMode } = {}) {
    const payload = { action: 'type_text', text };
    if (expectFocus) payload.expect_focus = expectFocus;
    if (enterMode) payload.enter_mode = enterMode;
    return this.send(payload, timeoutMs);
  }

  /** 便捷方法：向焦点输入框发送 N 次退格。`expectFocus` 同上：漂移时拒退格。 */
  async backspace(count, timeoutMs, expectFocus = null) {
    const payload = { action: 'backspace', count };
    if (expectFocus) payload.expect_focus = expectFocus;
    return this.send(payload, timeoutMs);
  }

  /**
   * 便捷方法：注入组合键（如 hotkey('return', ['shift']) = Shift+Enter）。
   * @param {string} key          主键名：return / tab / escape / backspace / delete /
   *                              space / up / down / left / right / home / end /
   *                              pageup / pagedown / insert / f1-f12 / 单字符（a、5…）
   * @param {string[]} [modifiers] 修饰键：shift / ctrl / alt / meta（含别名 option、cmd、win、super）
   * @param {number} [timeoutMs]
   * @param {string} [kind]       click（缺省）/ press / release。press + release
   *                              组成「按住」原语：press 按下后由 OS 键盘自动重复
   *                              接管连发（重复延迟/重复率走系统设置，与真实按住
   *                              手感一致），release 结束。引擎侧有 20s 超时兜底，
   *                              release 因断线未送达时由兜底松键。旧引擎
   *                              （proto<2，ping 应答无 proto 字段）不支持 kind：
   *                              press 降级为单击、release 跳过——保持旧版
   *                              「一击一键」行为，避免 press/release 都落成
   *                              click 的双发。
   */
  async hotkey(key, modifiers = [], timeoutMs, kind = 'click') {
    if (this.proto < 2) {
      if (kind === 'release') {
        return { ok: true, msg: 'release skipped: legacy engine without kind support' };
      }
      if (kind === 'press') kind = 'click';
    }
    const payload = { action: 'hotkey', key, modifiers };
    if (kind && kind !== 'click') payload.kind = kind;
    return this.send(payload, timeoutMs);
  }

  /** 便捷方法：向焦点输入框发送 N 次退格。`expectFocus` 同上：漂移时拒退格。 */
  async backspace(count, timeoutMs, expectFocus = null) {
    const payload = { action: 'backspace', count };
    if (expectFocus) payload.expect_focus = expectFocus;
    return this.send(payload, timeoutMs);
  }

  /** 优雅关闭：结束 stdin -> 等待退出 -> 超时强杀。 */
  async stop() {
    this.shuttingDown = true;
    this._clearHeartbeat();
    if (this.restartTimer) {
      clearTimeout(this.restartTimer);
      this.restartTimer = null;
    }

    const child = this.child;
    if (!child) {
      this.state = STATE.STOPPED;
      return;
    }
    this.state = STATE.STOPPING;
    this._failAllPending(new Error('agent shutting down'));

    await new Promise((resolve) => {
      let settled = false;
      const done = () => {
        if (settled) return;
        settled = true;
        resolve();
      };
      child.once('exit', done);
      // 关闭 stdin 让 agent 的 read loop 自然结束
      try { child.stdin.end(); } catch { /* ignore */ }
      const t = setTimeout(() => {
        this.logger?.warn('agent did not exit in time, killing', { pid: child.pid });
        try { child.kill('SIGKILL'); } catch { /* ignore */ }
        done();
      }, 3000);
      t.unref?.();
    });

    this.child = null;
    this.state = STATE.STOPPED;
    this.logger?.info('input-agent stopped', { stats: this.stats });
  }
}

module.exports = { AgentManager, STATE };
