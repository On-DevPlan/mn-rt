# RemoteType — 远程语音转文字输入系统

[![build-input-agent](https://github.com/ZHLX2005/mn-rt/actions/workflows/build-input-agent.yml/badge.svg)](https://github.com/ZHLX2005/mn-rt/actions/workflows/build-input-agent.yml)
[![node-ci](https://github.com/ZHLX2005/mn-rt/actions/workflows/node-ci.yml/badge.svg)](https://github.com/ZHLX2005/mn-rt/actions/workflows/node-ci.yml)
[![npm version](https://img.shields.io/npm/v/nx-rt)](https://www.npmjs.com/package/nx-rt)

把手机上的语音识别结果，实时注入到电脑当前焦点输入框。

```
手机 (ASR 文本)
   │  WebSocket
   ▼
公网 Serve 服务端  ──按 clientId 路由──►  PC 客户端 (npx nx-rt serve)
                                              │  Node 业务层
                                              │  stdio IPC（单行 JSON）
                                              ▼
                                        Rust input-agent 子进程
                                              │  enigo
                                              ▼
                                      系统级字符注入 → 当前焦点输入框
```

设计上的两条硬边界：

- **Node 与 Rust 之间只走 stdio 管道**，不用 FFI / ABI。Rust 子进程崩溃不影响 Node 主进程，可以独立重启。
- **serve 默认对齐模式**（v0.2.0 起）：端到端加密 + 输入实时对齐；旧普通模式降级为 `--plain` 显式开启（见下文）。

---

## 对齐模式（serve 默认 · 端到端加密 · 输入实时对齐）

RT1 协议：手机端（网页控制台 / fr「远程输入」demo）上传**加密全文快照**，
PC 端解密后 diff 出「退格 N 次 + 插入 M 字」的按键计划，经既有 queue→rust-agent 管线注入——
**手机输入框与电脑焦点输入框完全对齐，包括删除与中段编辑**。

### 用法

```bash
# ── 推荐：统一登录（免掉人工复制 key）· 0.5.3 起 ──
npx nx-rt auth login                                # 弹浏览器登录一次（连内置服务器）
npx nx-rt serve                                     # 之后直接连，密钥由服务端下发
npx nx-rt auth status                               # 我是谁 / 令牌还剩多久 / 本机登记上了吗
npx nx-rt auth login --url ws://<自建服务器>:8790/ws # 连自己部署的那台

# ── 多人共用同一台电脑：各登各的账号，随时切换 ──
npx nx-rt auth login                                # 再来一次，换个人在浏览器里登他的账号
npx nx-rt auth list                                 # 本机已存哪些账号、当前用的是哪个
npx nx-rt auth switch <序号|邮箱|用户名>              # 换人用这台电脑 = 换一条命令（重启 serve 生效）

# ── 旧路径：手动配对 key（服务器未开启统一登录时唯一可用）──
npx nx-rt serve                                   # 不传 --key 则自动生成强随机 key 并打印
npx nx-rt serve --key MYKEY123                    # 两端用同一个 key

# 手机方式一（免装 app）：浏览器直接打开 http://<server>:8790/
#   网页控制台已内置 RT1 实时同步——输入/删除实时对齐，无发送按钮
# 手机方式二：fr app → Lab → 远程输入：统一登录后直接列出你名下的电脑，点一下即连
# 服务器：node server/src/server.js（开启统一登录见 server/DEPLOY.md）
```

> **npx 版本提示**：`npx nx-rt`（不带版本号）会永久复用 npm 的 `_npx` 缓存，
> 发新版后可能一直跑旧版本。要确保最新，用 `npx nx-rt@latest`；
> `serve` 启动时也会自检新版本并提示升级（`--no-update-check` 关闭）。

### 协议要点（RT1 直连版）

- **一 key 三用**：key 归一化后 PBKDF2→HKDF 派生 配对盐/AAD 上下文/双方向 AES 密钥；
  房间号派生仅作 AAD 标签，不再是路由地址。
- **无配对握手**：中转服务器是哑路由（按 clientId 转发），没有广播房间要保护——
  「第一个能通过 GCM tag 校验的信封」即会话确立，tag 本身就是持钥证明。
- **对齐**：手机每次输入框变更上传全文快照（AES-256-GCM，随机 nonce，
  AAD 绑定 `RT1|<派生标签>|方向|seq`），PC diff（grapheme 级 + 后缀优化）→ 注入 → 累积 ACK
  （经服务端按 phoneId 反向路由）；手机能解开 ACK = 端到端闭环成立。
- **快捷键指令（v0.5.4+）**：信封明文可携带 `hotkey` 数组（末位主键、其余修饰键，
  如 `{"hotkey":["win","r"],...}` = Win+R）。它与全文快照同链路同密钥，但走
  「事件」语义：不更新 desiredSeq、**不受 seq 去重约束**（重复点击重复生效）、
  受理即回 ACK。例外：会真实编辑输入框内容的 **无修饰键 `click` backspace / `press` backspace**
  会同步回退 mirror 末位 grapheme（手机端空框退格映射 PC 退格；按住自动重复次数不可知时
  只按 1 个估算并标 `mirrorUncertain`，带修饰键的退格 / `delete` 不猜着推进只标 uncertain），
  否则 mirror 与目标框脱钩后下一条快照会多删/重放。老版本 PC 收到无 `text` 的明文按 duplicate
  丢弃，即快捷键功能对旧 PC 静默无效——向后兼容。合法键名见
  `rust/input-agent/src/main.rs` 的 `parse_key_name` / `parse_modifier_name`。
- **防重放**：seq 单调去重（换会话号重置 seq 域；发送模式 Enter 提交归零 mirror 后
  仍按 seq 去重，迟到旧快照不会重放字符）；明文流量在 align 模式下一律拒绝。
  mirror/desired 记录的是与注入队列同一口径清洗后的文本（去零宽、统一换行、按
  `maxTextLength` 截断），避免 mirror 与实际注入内容永久差几个字符。

### 安全边界（务必阅读）

- **key 即凭据**：拿到 key = 可向这台电脑注入任意文本 + 解密全部输入内容。勿外传、勿入库。
- **开启统一登录后，"端到端"变成"认证后端到端"**：会话密钥由服务端按属主下发
  （PC 从 `registered` 帧拿、手机从 `/my/devices` 拿），不再需要两端人工交换。
  换来的直接后果是**服务端读得到明文**——它能把密钥同时发给你的手机和你的电脑。
  这是有意的取舍：代价换来的是"登录即见自己的设备、点一下即连、换绑被拒、跨用户零可见"，
  以及不再需要人手传一个高熵凭据（那条路真实泄露面更大）。
  **不接受这个前提就请把 `RT_AUTH_ENABLED` 关掉**，回到手动配对 key 的严格端到端。
- 隔离靠的是**属主判定**而不是密钥保密：`/my/devices` 按令牌 `sub` 过滤、
  注入前比对目标设备属主、`clientId` 已被他人绑定时拒绝改绑（"同一台电脑多账号"
  正是绕开改绑的实现——每个账号各持一个 clientId，见上文「多账号共用一台电脑」）、
  设备令牌里的 `cid` 必须与上报的 `clientId` 逐字相等（空 `cid` 的用户令牌注册不成 pc）。
  以上每一条都有 `test/auth-e2e.js` 的离线端到端用例守着。
- 中转链路为明文 WS（**机密性由端侧加密承担，而端侧密钥在服务端手里**）——
  所以开启统一登录后，链路上 sniff 到的 `sessionKey` 与内容一样不设防。
  公网部署请前置 nginx + TLS（`wss://`），这一条在开启统一登录后**从建议变成前提**。
  元数据（clientId、时序、长度）任何模式下都不设防。
- 服务器可设 `RT_TOKEN`（或 `--token`）注册门禁：防陌生人注册灌包。PC 端以 `--token`
  （或 `REMOTETYPE_TOKEN` / `RT_TOKEN` 环境变量）携带同一值，不符会被 4403 拒绝并停止重连；
  开启统一登录后不再需要它（身份由认证中心断言，两端不再交换任何秘密），两者可并存。
- align 模式一律丢弃非信封与解密失败的流量（不崩溃、只计数），所以错 key 的表现是
  "连得上但什么都不注入"，不是报错。
- 设备令牌是本服务自签的 HS256（365 天、带 `jti` 可吊销），**不是**认证中心的 token；
  认证中心的 `refresh_token` 一律不落到 CLI 磁盘上（见 `client/lib/auth.js` 顶部说明）。
- 对齐语义限制：PC 侧用户手工移动光标/打字会破坏对齐（与同类工具一致的已知限制）；
  清空超长文本靠逐键退格，耗时与长度成正比。
- v0.4.0 起焦点注入策略 = 总是跟随 PC 当前焦点（v0.3.0 的"焦点绑定 + 漂移暂停"
  安全网被有意移除——用户希望手动切焦点立刻换绑）。代价：误点其他窗口后，后续
  字符会进错地方且 mirror 与目标真实内容脱钩；此时需 PC 端 Ctrl+C 杀 serve 重连
  让 mirror 从零开始重建，或先 Ctrl+A 选中目标框已有内容并删除让手机重发整段。

---

## 目录结构

```
remotetype/
├── server/                     # 公网 Serve 服务端
│   ├── src/
│   │   ├── server.js           # WS 路由 + HTTP 测试接口 + 网页控制台托管
│   │   ├── logger.js           # 分级日志（debug/info/warn/error）
│   │   └── store.js            # jsonlines 转录记录持久化
│   └── public/                 # 网页控制台（RT1 实时同步客户端，免装 app）
│       ├── index.html          # 输入/删除实时对齐，无发送按钮
│       └── rt1-core.js         # RT1 WebCrypto 实现（与 Node/Dart 三方向量对拍）
├── client/                     # PC 客户端（npm 包）
│   ├── bin/index.js            # CLI 入口（serve / test / doctor / binary）
│   ├── lib/
│   │   ├── agent.js            # Rust 子进程管理（spawn + 心跳 + 自动重启）
│   │   ├── queue.js            # FIFO 串行队列
│   │   ├── ws-client.js        # WS 指数退避重连
│   │   ├── sanitize.js         # 文本预处理（控制字符过滤）
│   │   ├── platform.js         # 平台识别 + 二进制查找
│   │   ├── config.js           # 配置合并（默认 < 文件 < env < CLI）
│   │   └── store.js            # 本地 jsonlines 记录
│   └── binaries/<platform>/    # 各平台预编译注入引擎
├── rust/
│   ├── input-agent/            # 注入引擎（enigo）
│   └── vendor/xkeysym/         # 打过补丁的 xkeysym（见下文「已知问题」）
├── docs/ENIGO_FINDINGS.md      # enigo / xkeysym 实测结论与修复记录
├── test/e2e.sh                 # 端到端测试（Linux，19 项断言）
└── .github/workflows/          # 多平台 CI 编译
```

---

## 快速开始

### 1. 启动公网服务端

```bash
cd server
npm install
npm start
# 默认监听 0.0.0.0:8899
```

环境变量：

| 变量 | 默认值 | 说明 |
|---|---|---|
| `RT_PORT` | `8899` | 监听端口 |
| `RT_HOST` | `0.0.0.0` | 监听地址 |
| `RT_TOKEN` | （空） | 注册门禁 token：设置后 WS 注册与 HTTP `/push` 都必须携带，未注册连接的任何消息被 4403 拒绝 |
| `RT_RECORD_FILE` | `./data/records.jsonl` | 转录记录文件 |
| `RT_LOG_DIR` | `./logs` | 日志目录 |
| `RT_LOG_LEVEL` | `info` | 日志级别 |
| `RT_AUTH_ENABLED` | 关 | 开启统一登录（认 `1/true/yes/on`；认不出的值**启动即抛错**，不会静默按关闭处理） |
| `RT_AUTH_JWT_SECRET` | （空） | 设备令牌签名密钥。开启时必配，否则拒绝启动——硬编码默认值等于任何人都能伪造属主 |
| `RT_AUTH_ISSUER` | `http://47.110.80.47:8082` | 认证中心地址，须与 `IDP_ISSUER` 逐字一致且浏览器可达 |
| `RT_AUTH_CLIENT_ID` | `mn-rt` | 本服务在认证中心注册的 public client（回调为 127.0.0.1 端口通配） |
| `RT_AUTH_DEVICE_FILE` | `./data/devices.json` | 设备→属主→会话密钥注册表（删了等于所有设备重新绑定） |

### 2. 启动 PC 客户端

```bash
# 推荐：统一登录一次，之后免配 key
npx nx-rt auth login
npx nx-rt
```

内置默认连的是 `ws://1.94.101.189:8790/ws`（本仓库 DEPLOY.md 那台）。自建部署或换端口时
每条命令都带上 `--url ws://<你的服务器>:<端口>/ws` 即可。
`auth login` 会打开浏览器走统一登录（认证中心 = go-ah auth-hub），回调打到**本机**
127.0.0.1 的一次性监听，CLI 自己用 PKCE 换 token，全程零复制粘贴；换回的设备令牌与
会话密钥存入 `~/.nx-rt/config.json`。手机端登录同一账号即可看到你名下的电脑并直连。

无桌面环境（SSH 里跑）用 `--no-open`：只打印授权地址，本地浏览器打开后把回调端口
`ssh -L` 转过去即可（认证中心对 127.0.0.1 是端口通配的，端口不必对齐）。

```bash
# 旧路径：服务器未开启统一登录时，仍用手动配对 key
npx nx-rt serve --url ws://your-server.example.com:8790/ws
```

serve 默认**对齐模式**：不传 `--key` 则自动生成强随机 key 并打印，手机端填同一 key 即可实时对齐。也可以全局安装后使用短命令：

```bash
npm install -g nx-rt
remotetype serve --url ws://your-server.example.com:8790/ws
```

**连接记忆（0.5.1 起）**：连接成功后本次的 `--url` / `--key` / `--token`（以及统一登录的
设备令牌与会话密钥）自动存入 `~/.nx-rt/config.json`（`--no-save` 本次不落盘），
之后**直连**：

```bash
npx nx-rt serve  # 用最后一次成功连接的参数
```

key 会随配置一起保存——重启用同一 key，手机端无需重新配对。配置文件含凭据，勿提交仓库或外传。
`npx nx-rt auth logout` 只清**当前账号**的登录产物（其余账号原样留着），
`--all` 才清空本机全部账号；两者都不动旧的 `--key` / `--token` 配置。

首次运行会自动生成并持久化 `clientId`（存于 `~/.nx-rt/client-id`），用于服务端按目标路由。

### 多账号共用一台电脑

服务端注册表是 `clientId → 属主` 的**永久一对一**绑定，换属主一律拒绝（`/auth/verify`
403 `device_owned_by_other`、WS register 关闭码 4403），也没有解绑途径。所以"一台电脑
多账号"不走改绑，而是**每个账号各持一个 clientId**：

```bash
npx nx-rt auth login          # 第一个人登录 → 绑定本机最初的 clientId
npx nx-rt auth login          # 第二个人在浏览器里登自己的账号 → 自动领一个新 clientId
npx nx-rt auth list           # 两个账号都在，各自一个 clientId + 一把会话密钥
npx nx-rt auth switch 2       # 切到第二个账号（序号 / 邮箱 / 用户名 / 昵称都认）
npx nx-rt                     # 按切换后的账号连接；手机端各自登录只看到自己名下那台
npx nx-rt serve --account bob # 或者临时以某个账号连接，不改动本机激活账号
```

要点：

- 登录时会先做一次**身份预检**（不带 clientId 换用户令牌，服务端不产生任何登记），
  知道浏览器里登的是谁之后才决定沿用原 clientId（同账号重登，绑定与会话密钥不变）
  还是领新 clientId（新账号）。因此第二个账号**不会再撞 403**。
- `~/.nx-rt/config.json` 里 `accounts` 表是账号簿，flat 字段（`deviceToken` /
  `sessionKey` / `clientId` / `authUser` …）永远是**当前激活账号**的镜像——
  老版本客户端读到这份配置会忽略新字段、照 flat 正常工作（降级安全）。
- `auth switch` 只改本机状态，**正在跑的 serve 不会自动换账号**：Ctrl+C 结束它再起。
- 一台电脑**同时只跑一个 serve**——两个账号的 serve 会争抢同一个物理键盘。
- **登出不丢"这台电脑的身份"**：`config.json` 里除了凭据，还有一份
  `deviceIds`（账号 → 本机设备标识）。登出只清凭据，标识留着——同一个账号重新
  `auth login` 会**恢复到原来那台设备**（会话密钥照旧、手机端不会多出一条连不上的
  电脑）。只有 `auth logout --all` 才会连这份记忆一起清掉（之后重登会重新分配标识）。
- **换人登录的三种方式**（认证中心有浏览器会话，谁登着就自动授权给谁——"想登另一个人
  却还是同一个人"是最常见的踩空）：
  1. `npx nx-rt auth login --new-account` —— authorize 带 `prompt=login` 强制认证中心
     重新登录（auth-hub 不支持该参数时等于普通登录）；
  2. 把 `auth login` 打印的授权地址复制到**无痕窗口**打开，登另一个账号
     （回调打在本机 127.0.0.1，哪个浏览器打开都行）；
  3. 先在浏览器里退出认证中心的当前账号，再跑 `auth login`。
  CLI 检测到"登录前后是同一个账号"时会提示这几种办法。
- 一台机器别混用两个客户端版本：老版本的 CLI 只认 flat 字段，它做的登录/登出不会同步
  账号表，两边混着跑会把状态写岔。
- 隔离照旧：每个 clientId 仍只属于一个属主，跨属主注入一律 `forbidden`，
  多账号只是"一台机器上并存多个各自独立的设备身份"。

常用参数：

```bash
npx nx-rt auth login                   # 统一登录（弹浏览器）
npx nx-rt auth login --new-account     # 换人登录：强制认证中心重新登录
npx nx-rt auth list                    # 本机已存账号一览（当前账号带 *）
npx nx-rt auth switch <账号>            # 切换当前账号（不带参数给编号选择器）
npx nx-rt auth status                  # 我是谁 / 令牌剩余有效期 / 本机是否已登记
npx nx-rt auth logout [--all]          # 清除当前账号凭据（--all 清空全部账号与设备标识记忆）
npx nx-rt serve --account <账号>        # 本次以指定账号连接，不改激活账号
npx nx-rt serve --url <ws-url> --client-id <id> --log-level debug
npx nx-rt serve --key MYKEY123         # 两端用同一个 key（旧手动配对）
npx nx-rt serve --device-name 书房电脑 # 手机端「我的电脑」里显示的名字
npx nx-rt serve --plain                # 旧普通模式（见下）
npx nx-rt test "这是一段测试文本"       # 本地注入测试，不经过公网
npx nx-rt doctor                       # 环境自检（平台/权限/二进制）
npx nx-rt binary                       # 查看注入引擎二进制路径
```

**旧普通模式（`--plain`）**：v0.2.0 前的 serve 行为——接收 `/push` 接口与外部脚本推来的整句明文，
打完即注入，无对齐、无加密。仅建议 curl / 自动化脚本场景使用：

```bash
npx nx-rt serve --plain --url ws://your-server.example.com:8790/ws
curl -X POST http://127.0.0.1:8899/push -H 'Content-Type: application/json' \
  -d '{"clientId":"pc-abc123","text":"明天上午十点开会"}'
```

### 3. 推送文本（`--plain` 模式 / 模拟手机端）

PC 端以 `--plain` 启动时，用 HTTP 测试接口直接推送整句文本：

```bash
curl -X POST http://127.0.0.1:8899/push \
  -H 'Content-Type: application/json' \
  -d '{"clientId":"pc-abc123","text":"明天上午十点开会"}'
```

对齐模式（默认）不走此接口——手机输入经 RT1 加密信封直达 PC 端。

---

## 通信协议

### 服务端 HTTP 接口

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/health` | 存活探针 |
| GET | `/stats` | 连接数 / 消息数 / 转发成功率 |
| GET | `/clients` | 当前在线客户端列表（**开启统一登录后要求带设备令牌，且只回自己的设备**） |
| GET | `/records?limit=N` | 最近 N 条转录记录 |
| POST | `/push` | 推送文本，body `{clientId, text}`（开启统一登录后必须带 `Authorization: Bearer <设备令牌>`） |
| GET | `/auth/oidc/config` | 统一登录公开参数（`enabled` / `idpAvailable` / 端点；**响应永不含 secret**） |
| POST | `/auth/verify` | 用认证中心 access_token 换本服务设备令牌 + 会话密钥 |
| POST | `/auth/oidc/callback` | 授权码 + PKCE verifier 换令牌（GET 明确拒绝：服务端不代理浏览器流程） |
| GET | `/my/devices` | **我名下的电脑**（按令牌 `sub` 过滤，含各自 `sessionKey` 与在线状态） |

`/push` 与 WS 文本路由返回的 `status` 取值：

- `forwarded` — 成功转发给目标客户端
- `target_offline` — 目标 PC 未上线
- `unregistered_target` — 目标从未登记过属主（开启统一登录后不放行未知设备）
- `forbidden` — **调用者与目标设备不是同一个属主**（同时落 warning 日志，这是最像
  "有人在试探别人电脑"的信号）
- `rejected_empty` — 文本为空或纯空白
- `send_failed` — 写入 WS 失败

### WebSocket 消息

客户端上线后先发 `register`（区分 `pc` / `phone` 角色），服务端回 `registered`。

```jsonc
// PC → 服务端（统一登录）
{ "type": "register", "role": "pc", "clientId": "pc-abc123",
  "deviceToken": "<服务端签发的设备令牌>", "deviceName": "书房电脑",
  "sessionKey": "<可选，自带初值；缺省由服务端生成>" }

// 服务端 → PC：会话密钥以服务端为准，客户端收到后热切换
{ "type": "registered", "role": "pc", "clientId": "pc-abc123",
  "sessionKey": "…", "device": { "owner": "<认证中心 sub>", … } }
```

开启统一登录后的三条硬判据（各有 e2e 用例）：缺/错 `deviceToken` → 关闭码 **4401**；
`deviceToken` 里的 `cid` 必须与上报 `clientId` 逐字相等（所以手机端那枚空 `cid` 的
用户令牌注册不成 pc）；未 `register` 成功前发任何 `text` / `ack` → **4403**。

文本推送走单行 JSON：

```jsonc
// 手机 → 服务端
{ "type": "text", "clientId": "pc-abc123", "text": "明天上午十点开会" }

// 服务端 → PC 客户端
{ "type": "text", "text": "明天上午十点开会", "ts": 1730000000000 }
```

同一 `clientId` 重复上线时，服务端踢掉旧连接，保证路由目标唯一。

### Node ↔ Rust stdio 协议

单行 JSON，`\n` 分隔：

```jsonc
// Node → Rust
{ "action": "type_text", "text": "要注入的文本" }
{ "action": "type_text", "text": "第一行\n第二行", "enter_mode": "shift_enter" }
{ "action": "backspace", "count": 3 }
{ "action": "hotkey", "key": "return", "modifiers": ["shift"] }
{ "action": "ping" }

// Rust → Node
{ "ok": true,  "msg": "input complete", "chars": 8 }
{ "ok": true,  "msg": "hotkey complete", "combo": "shift+return" }
{ "ok": true,  "msg": "pong", "proto": 2, "version": "0.9.9" }
{ "ok": false, "msg": "错误原因" }
```

`ping` 应答带 `proto`（协议代数）与 `version`（引擎版本，构建时由 `build.rs` 从
`client/package.json` 读取，与 npm 包版本同步）；`nx-rt doctor` 的「注入引擎」行会显示
`（vX.Y.Z）`，旧引擎显示「（版本未知）」——用于识别 npx 缓存里残留的旧二进制。

#### 换行与组合键（v0.5.0+）

微信等「Enter=发送」的输入框里，把 `\n` 当普通字符注入会被当成发送。两种解法：

- **`enter_mode`**（type_text 的可选字段）：`\n` 不再混入字符流，改为按段注入后在段间显式敲键。
  `enter` = 单击 Enter；`shift_enter` = 敲 Shift+Enter（多数 IM 的换行快捷键）；缺省 `raw` = 旧行为。
  CLI 侧对应 `--enter-mode` 参数 / `REMOTETYPE_ENTER_MODE` 环境变量 / 配置文件 `enterMode` 字段。
- **`hotkey` 指令**：注入任意「修饰键 + 主键」组合（Ctrl+A 全选、Shift+Enter…）。
  主键支持 `return` / `tab` / `escape` / 方向键 / `f1`-`f12` / 单字符（字母数字）；
  修饰键支持 `shift` / `ctrl` / `alt` / `meta`（别名 `option`、`cmd`、`win`、`super`）。
  Node 侧调用：`agent.hotkey('return', ['shift'])`。

两者失败都不重试（失败的按键可能实际已送达，重试在聊天框里等于误发消息），由上层决定整条重发。

#### 文本注入节流（v0.9.8+ · 微信适配）

标点字符（全角 CJK 标点 / 通用标点 / ASCII 标点）**始终单独成片**注入，前后各留一次
片间延时，不与相邻文字挤在同一次 `SendInput` 里。已知微信等自绘输入框在中文输入法
开启时，连续注入会把全角标点重复提交一次（`，在` → `，，在`、`？不` → `？？不`）。
个别机器仍不稳定时，可用环境变量进一步放慢：

| 变量 | 默认值 | 说明 |
|---|---|---|
| `RT_TYPE_CHUNK` | `32` | 非标点连续段每片最多字符数（1–256）；微信机器建议 `4` |
| `RT_TYPE_GAP_MS` | 自适应 25/45ms | 片间延时毫秒（0–5000）；微信机器建议 `10`，`0` = 不等待 |

```bash
# 微信机器上更稳的注入节奏（环境变量由 Node 子进程继承，作用于 input-agent）
RT_TYPE_CHUNK=4 RT_TYPE_GAP_MS=10 npx nx-rt serve
```

单条 `type_text` 的片间等待总预算封顶 20s，预算用完后剩余分片不再等待（仍逐片注入），
避免长文本 + 小分片撞上 Node 侧 30s 请求超时。非法环境变量值只告警并回退默认值。

---

## 关键实现说明

### 断线重连（`client/lib/ws-client.js`）

指数退避：1s → 2s → 4s → 8s，上限 10s；连接成功后重置退避计数。应用层 25s 发一次 `ping` 保活。

### 串行队列（`client/lib/queue.js`）

严格 FIFO，保证「先说的话先注入」，不会因为并发而交叉乱序。队列满时丢弃**新**消息（而非旧消息），避免丢失用户更早的内容。

### 子进程管理（`client/lib/agent.js`）

- 空闲时定期 `ping` 做心跳，超时视为卡死并重启
- 进程退出后 2s 自动重启；若短时间内连续快速重启超过 10 次则放弃，避免疯狂重启
- 停止时先 `SIGTERM`，2s 后仍未退出再 `SIGKILL`
- 二进制自动补可执行位（`chmod +x`）

### 文本预处理（`client/lib/sanitize.js`）

过滤零宽字符（`\u200B-\u200D`、`\uFEFF`）与 C0/C1 控制字符，**保留** `\n`、`\t`、`\r`，统一换行符，空串直接丢弃，超长截断（默认 5000 字符）。

### 长文本分片（`rust/input-agent/src/main.rs`）

单次 `text()` 调用注入超长文本时，部分应用会丢字。因此按 32 字符分片、片间 25ms 延时；超过 400 字符的文本把延时提升到 45ms。每片最多重试 3 次。

---

## 平台支持

| 平台 | 架构 | 状态 |
|---|---|---|
| Windows | x64 | ✅ 支持 |
| macOS | x64 / arm64 | ✅ 支持（需手动授权） |
| Linux | x64（X11） | ✅ 支持 |
| Linux | x64（Wayland） | ❌ **不支持** |

### macOS：必须手动开启辅助功能权限

系统设置 → 隐私与安全性 → 辅助功能 → 勾选运行 `remotetype` 的终端（Terminal / iTerm）。

未授权时注入会被系统静默拦截，`remotetype doctor` 会提示。

### Linux：仅支持 X11

**Wayland 不支持**。原因是 enigo 的 Wayland 后端存在缺陷：`wl_seat` 分支未记录 `keyboard_manager`，存在注册表公告顺序竞态，即使对着正常运行的 Weston 也返回 `EstablishCon("no successful connection")`（对应上游 issue #297）。

客户端检测到纯 Wayland 会话时会明确降级提示。XWayland 下部分应用可用，但不受支持。

### Windows：杀软白名单

注入引擎会被部分杀软误报为键盘记录器，需要加白名单。

---

## 已知问题与修复：xkeysym 错误 keysym 映射

这是本项目踩过的最隐蔽的坑，记录在 [`docs/ENIGO_FINDINGS.md`](docs/ENIGO_FINDINGS.md)。

**现象**：注入中文句号 `。` 时，目标程序收到的是 `kana_fullstop` 而非句号。日文假名、韩文谚文、CJK 标点（`。、「」`）、数学/制图符号都受影响。

**根因链路**：

```
'。' → Key::Unicode → xkeysym::Keysym::from_char
     → KEYSYMTAB 命中 CodePair { keysym: 0x04a1, ucs: 0x3002 }
     → 发出 0x04a1 (kana_fullstop)  ✗ 应该是 0x1003002
```

上游 `from_char` 会优先在传统 keysym 表里找匹配，找到就返回**传统 keysym**。而 X11 规范要求 Unicode 字符应使用 `0x01000000 + codepoint` 形式的 keysym。扫描 763 条表项，**286 条**属于这种「传统 keysym 指向较高码位」的歧义映射。

**修复**：vendor 一份 `xkeysym` 到 `rust/vendor/xkeysym/`，patch `from_char`，对 Unicode 码位统一返回规范 keysym：

```rust
let _ = KEYSYMTAB;              // 不再查传统表，避免歧义
Self::new(ucs | 0x01000000)
```

再用 `[patch.crates-io]` 让 enigo 使用本地版本：

```toml
[patch.crates-io]
xkeysym = { path = "../vendor/xkeysym" }
```

修复后 252 字长文本、含 `。、「」、` 的短句均逐字一致。

> 中途走过一段弯路：曾尝试在 Rust 层把字符分流为 `Unit::Plain` / `Unit::Special` 并单独注入特殊字符，但 enigo 未暴露原始 keysym 接口，该方案实际是 no-op，已删除。

---

## 测试

### 端到端测试（Linux）

```bash
bash test/e2e.sh          # 全部 6 用例，19 项断言
bash test/e2e.sh 2 6      # 只跑用例 2 和 6
```

依赖 `Xvfb`、`xev`、`xdotool`、`python3`、`curl`。

覆盖：

| # | 用例 | 断言数 |
|---|---|---|
| 1 | 正向链路（服务端 → 客户端 → 窗口） | 6 |
| 2 | 本地单测（不走公网，含中文标点） | 2 |
| 3 | 子进程崩溃容错（kill 后自动重启） | 3 |
| 4 | 队列串行（连发 5 条，顺序不乱） | 1 |
| 5 | 异常文本过滤（空 / 控制字符） | 4 |
| 6 | 长文本分片（无丢字、无错误 keysym） | 3 |

当前结果：**19 / 19 通过 ✅**

> 脚本会自行拉起私有 Xvfb 并在结束时销毁。之所以不复用已有的 X server，是因为长期运行、反复开关客户端后 X server 的 client 资源会退化——新连接以 `no connection could be established` 失败，但 `xdpyinfo` 仍正常响应，健康检查无法察觉。脚本在环境检查阶段会做一次真实注入探测，失败就重建 Xvfb。

验证手法：用 `xev` 打开一个观测窗口，把收到的 `KeyPress` 事件里的 keysym 还原成字符，与目标文本逐字比对。这样能区分「真的注入了正确字符」和「注入了一个看起来像但实际错误的 keysym」。

### CI

仓库 `mn-rt` 配有三个工作流：

**`build-input-agent.yml`** — 4 平台并行编译 Rust 注入引擎（win32-x64 / darwin-x64 / darwin-arm64 / linux-x64），产出 `SHA256SUMS.txt`，并在 Linux 上跑冒烟测试（ping / 非法 JSON / 未知 action 后进程存活 / 空输入 / hotkey 组合键 / 非法 enter_mode / shift_enter 换行链路）。push tag `v*` 时自动创建 GitHub Release 并上传产物。

**`node-ci.yml`** — JS 侧检查：

| job | 内容 |
|---|---|
| `server` | Node 20/22 语法检查 + `/health`、`/stats`、`/push` 启动冒烟 |
| `client` | 3 平台 × Node 20/22，语法检查 + CLI 冒烟 + 25 项单元测试 |
| `rust unit` | `cargo test` / `cargo fmt --check` / `cargo clippy -D warnings` |

**`fuck-npm.yml`** — push 到 main 自动发布 npm 包 `nx-rt`（见下节）。

### 发布

发布 = bump `client/package.json` 版本 + push 到 main，其余全部由 CI 完成：

1. `fuck-npm.yml` 自动打 git tag `v<版本>` 并 `npm publish --provenance`（npm 上已有该版本则幂等跳过）；
2. **手动补一步编译发布**：GitHub 防递归机制下，GITHUB_TOKEN 推的 tag 不会触发其他工作流，
   需在 tag 上手动 dispatch（该 run 做 4 平台编译 + 自动创建 GitHub Release、上传产物）：

   ```bash
   gh workflow run build-input-agent.yml --ref v0.1.x   # 换成实际版本
   ```

```bash
# 唯一的手动步骤：改 client/package.json 的 version 后
git add client/package.json && git commit -m "chore(release): v0.1.x" && git push
```

两层幂等保护：git tag 已存在则跳过创建；npm 上已有该版本则跳过发布 —— 重复 push 安全。

发布后产物地址形如：

```
https://github.com/ZHLX2005/mn-rt/releases/download/v0.1.0/linux-x64/input-agent
```

**版本纪律**：npm 包版本、git tag、GitHub Release 三者必须同步（运行时二进制下载回退按 `v<npm版本>` 拼地址）。改了 Rust 代码 → 先确认 Release 资产已就位，再发 npm。

**平台分包**（`@ondevplann/input-agent-{win32-x64,linux-x64,darwin-x64,darwin-arm64}`）自 0.7.11 起不再是 `nx-rt` 的依赖：主包 `binaries/` 内置全平台引擎，运行时不会读取分包。分包仅作为独立安装渠道保留（0.7.10 起与 Release 同源、四平台齐备）；Rust 产物变更后如需同步它们，从 Release 取对应二进制手动 `npm publish`（版本号与 Release tag 一致）。

可用 `REMOTETYPE_BINARY_BASE` 覆盖下载源，`REMOTETYPE_VERSION` 覆盖版本号。

---

## 配置优先级

客户端配置合并顺序（后者覆盖前者）：

```
内置默认值  <  配置文件  <  环境变量  <  CLI 参数
```

环境变量：`REMOTETYPE_URL`、`REMOTETYPE_CLIENT_ID`、`REMOTETYPE_HOME`、`REMOTETYPE_LOG_LEVEL`、`REMOTETYPE_ENTER_MODE`。

---

## 已知限制（MVP 范围）

- serve 默认对齐模式已内置端到端加密；`--plain` 模式无鉴权无加密，公网部署前必须自行加 TLS 与访问控制（RT_TOKEN 可作注册门禁）。
- 无 GUI。
- 手机端 ASR 已接入 fr「远程输入」demo（对齐模式，即默认 serve）；`--plain` 模式仍用 HTTP `/push` 模拟。
- Wayland 不支持。
- macOS 需手动授权，无法自动完成。
- 服务端为单进程内存态连接表，不支持多实例水平扩展。
