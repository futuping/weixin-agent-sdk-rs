# Changelog

本文件记录本 crate 的显著变更，格式参照 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)（`0.x` 的次版本位即破坏性位）。

## [0.4.0] - 2026-12-04

协议参照从 `@tencent-weixin/openclaw-weixin` v2.4.6 对齐到 **v3.0.0-beta-1**（含 v2.4.8–v2.4.10 与 v3.0.0-beta-0/1 中的纯协议变更；OpenClaw 宿主适配、SQLite 引用缓存、待处理消息落盘队列、连续消息防抖合并及主人白名单鉴权均属应用层职责，不纳入本 SDK）。

### 新增

- **平台消息 ID 出站回传与无损解析**：
  - `SendResult::server_message_id`（`Option<String>`）：透出 `sendMessage` 返回的服务端消息 ID，供调用方持久化并在后续被引用时关联。
  - `WeixinMessage::message_id`、`MessageItem::msg_id`、`RefMessage::svr_id` 支持无损反序列化 `uint64`（含超过 `i64::MAX` 的 `18446744073709551615`）、负整数与字符串，统一表示为 `String`；`MessageContext::server_message_id` 在顶层 `message_id` 缺失时回退读取首个非空 `item.msg_id`。
- **新版微信引用消息协议字段与局部引用还原**：
  - `RefMessage` 新增 `svr_id` 与 `partial_text`（`PartialText`），适配新版微信客户端仅下发 `svr_id`（省略内联 `message_item`）及局部文本引用的行为。
  - `RefMessageInfo` 新增 `partial_text`，且 `referenced_msg_id` 优先读取 `ref_msg.svr_id`，回退至 `ref_msg.message_item.msg_id`。
  - 新增纯函数 `resolve_partial_quote(full_text, partial)`：兼容全局与相对两种 `endindex` 出现次数语义，并在携带 `quotemd5` 时做 MD5 消歧校验。
- **`OutboundRun` 工具调用进度熔断器**：
  - 同一 `OutboundRun` 内工具进度消息（item type 11 / 12）连续发送失败达 3 次（含服务端返回空响应体）时触发熔断，自动丢弃该 run 后续及并发排队中的工具进度请求（不再发起网络调用），防止多工具轮次触发服务端突发反刷限制（`ret = -2`）；同 run 的 `send_text` / `send_media` 不受影响。
  - 新增 `OutboundRun::is_tool_progress_disabled()` 查询熔断状态。
- **QR 绑定扩展选项与实名授权 CGI**：
  - 新增 `QrStartOptions` 及 `QrLoginApi::start_with_options()` / `StandaloneQrLogin::start_with_options()`，支持 `verify_pin`（编码 `bot_spam_business_data = base64({"verify_pin":1})` 强制触发手机 PIN 校验）与 `bot_spam_ticket`（32 位十六进制校验）。
  - `QrLoginSession::set_redirect_host()` 支持在收到 `LoginStatus::ScannedButRedirect` 后将后续轮询切换至指定 IDC 域名。
  - 新增 `RealNameAuthClient`、`RealNameAuthTicket`、`RealNameAuthStatus`，封装非本人绑定所需的微信安全实名授权接口（`weixin110.qq.com/security/acct/botrealnameverifycgi` 的 `get_auth_url` 与 `query_auth_result`），支持自定义源站、HTTP(S) 代理与 `route_tag`。
- **CDN 下载停滞与总超时控制**：
  - 新增 `DownloadOptions`、`download_and_decrypt_with_options()`、`download_plain_with_options()`，以及 `WeixinConfigBuilder::download_timeout()` / `download_idle_timeout()`。
  - 默认启用 30 秒空闲停滞超时（收到响应头或非空数据块即重置计时），总下载时长默认不限，兼顾半开连接防挂死与大体积视频/附件持续下载。
- **`sanitize_bot_agent()`**：按上游 `Name/Version [(comment)]` ASCII 语法清洗 `bot_agent`（上限 256 字节），非法时回退至默认 `weixin-agent-rs/<version>`。
- **`Error::EmptyResponse`**：标识服务端返回 HTTP 2xx 空响应体。

### 修复

- **`sendMessage` 空响应体不再在底层静默判为成功**：`validate_send_message_response` 对空白响应体返回 `Error::EmptyResponse`（对齐上游 #392）；普通文本/媒体发送遇到空响应会明确报错，而 `OutboundRun` 工具进度层将其吸收为单次进度失败并计入 3 次熔断计数。
- **`route_tag` 补全 `_cradle_hostname` 查询参数**：配置 `route_tag` 时，除 `SKRouteTag` 请求头外，所有 iLink 与实名接口 URL 同步追加 `_cradle_hostname=g<tag>`（已带 `g` 前缀则保留），并兼容数字与字符串传入。
- **QR 状态轮询识别 `confirmed_but_need_verifycode`**：所有包含 `"need_verifycode"` 的状态均映射为 `LoginStatus::NeedVerifyCode`，修复此前漏判导致卡在等待态的问题。
- **`build_client_version` 兼容 `v` 前缀与预发布/宿主后缀**：修复 `"3.0.0-beta-1"`、`"v3.0.5-rc.1"` 等带后缀版本号解析错位的问题。
- **`getUpdates` 补全 HTTP 非 2xx 状态校验与响应体读取超时处理**。
- **`on_sync_buf_updated` 去重**：仅当 `get_updates_buf` 实际发生变化时触发回调，避免长轮询客户端超时每 35 秒触发无意义的持久化写入。
- **`StreamingMarkdownFilter` 修复斜体内嵌粗体闭合错位**：修复 `*...**...*` 与 `_...__..._` 在扫描双标记时步进 1 字符导致斜体提前闭合的缺陷。
- **日志脱敏与 CDN 错误信息**：`redact_body` 新增 `bot_spam_ticket` 脱敏并兼容冒号两侧空白；CDN 上传失败时优先提取 `x-error-message` 响应头。

### 变更

- `CHANNEL_VERSION` → `"3.0.0-beta-1"`；默认 `bot_agent` → `"weixin-agent-rs/0.4.0"`。

### 破坏性变更与迁移

| # | 破坏点 | 迁移动作 |
|---|--------|---------|
| B1 | `WeixinMessage::message_id` 与 `MessageContext::server_message_id` 类型从 `Option<i64>` 改为 `Option<String>` | 按字符串存储/比较平台消息 ID（避免 `uint64 > i64::MAX` 溢出并与 `referenced_msg_id` 类型一致） |
| B2 | `SendResult` 新增 `server_message_id: Option<String>` 并加 `#[non_exhaustive]` | 只读访问字段；此后扩充字段不再破坏 |
| B3 | `RefMessage` 新增 `svr_id` 与 `partial_text` | 用结构体字面量构造时加 `..Default::default()` |
| B4 | `WeixinConfig::route_tag` 类型从 `Option<u32>` 改为 `Option<String>`，并新增 `download_timeout` / `download_idle_timeout` | 通过 `WeixinConfig::builder()` 构造（`.route_tag(42)` 与 `.route_tag("g10086")` 均直接可用） |
| B5 | `QrLoginSession` 新增 `poll_base_url: Option<String>` | 通过 `QrLoginApi::start*` 获取会话，遇到 `ScannedButRedirect` 调用 `session.set_redirect_host(&redirect_host)` |

## [0.3.0] - 2026-08-13

协议参照从 `@tencent-weixin/openclaw-weixin` v2.4.3 对齐到 v2.4.6。

### 新增

- **工具调用进度消息**（item type 11 / 12）：`OutboundRun::tool_call_start()` / `tool_call_result()`，配套 `ToolCallStatus`、`ToolCallStartItem`、`ToolCallResultItem`。

  > 真机实测（2026-08-13，生产 API）：进度消息被服务端接受（HTTP 200、空响应体、**不分配 `message_id`**，而含文本的消息一律返回 `message_id`），但**微信客户端不渲染**。已穷举五种 wire 变体与 `getConfig` 能力字段，均不改变结果 —— 判断为 iLink 侧**预留、尚未启用**的能力。本 SDK 的价值在于：iLink 启用时无需再改协议层。
- **`run_id` 出站关联**：新增 `OutboundRun` 句柄，经 `MessageContext::run()` 或 `WeixinClient::run()` 获取；同一句柄发出的所有消息携带同一个 `run_id`，可用 `with_run_id()` 覆盖为调用方自己的运行标识。真机未观察到 `run_id` 影响客户端呈现，应视为服务端侧关联字段。
- **`MessageHandler::on_token_stale()`**：服务端报告 bot token 失效（`-14`）时回调，携带 `TokenStaleInfo { errcode, pause_duration }`。默认实现为空。
- **`STALE_TOKEN_ERRCODE`**：`-14` 的正名常量。
- **`NetErrorKind`**：传输失败分类（DNS / TCP / TLS / Timeout / Unknown），仅用于日志诊断，不参与任何控制流。
- **`RefMessageInfo::referenced_msg_id`**：引用消息的 item 级 id（此前在入站投影中被丢弃）。

### 修复

- **未知协议枚举值不再使整批消息解析失败**。此前 `getUpdates` 响应中出现一个未知 item 类型（如新增的 11 / 12）会让**整批**消息反序列化失败，且 `get_updates_buf` 不推进，导致长轮询可能卡在同一批消息上。现在未知值保留在 `Unknown(i32)` 变体中。
- **`sendMessage` 不再静默丢消息**。此前 HTTP 200 携带 `ret: -14` 之类的业务失败会被当作发送成功。

  > 校验口径由真机实测确定：成功时该端点**不返回 `ret`** —— 文本/媒体返回 `{"message_id":<i64>}`，工具进度返回**空体**。因此「缺 `ret`」与「空体」都判为成功，只有显式非零 `ret` 才报错。空体也是参考实现（`JSON.parse("")` 抛错）与本 SDK 的行为差异所在。
  >
  > 该校验已在生产环境捕获到真实失败：**突发发送**（实测 34 秒内 18 条）会触发服务端反刷限制，返回 `{"ret":-2,"errmsg":"prepare failed"}`，此后分钟级内该 bot 的所有发送都失败（与 `context_token` 无关）后自愈。升级前这些消息会被判为发送成功并静默丢失。**请务必处理 `send_text` / `reply_text` 返回的 `Err`**，并避免一轮回复里无节制连发。

### 变更

- `CHANNEL_VERSION` → `"2.4.6"`（同时改变 `iLink-App-ClientVersion` 头的编码值）。
- **行为变更**：`send_text` / `send_media` / `reply_*` 在服务端返回非零 `ret` 时改为返回 `Err(Error::Api { .. })`，此前静默成功。这是缺陷修复，但对依赖「发送总是成功」的调用方是可见的行为变化。
- 传输层失败日志不再输出错误原文（它可能携带未脱敏的 URL query），改为输出脱敏 URL + 失败分类。

### 弃用

- `SESSION_EXPIRED_ERRCODE` → 用 `STALE_TOKEN_ERRCODE`（`-14` 表示 token 失效，不是会话过期）。旧常量保留为别名。
- `Error::SessionExpired` → 用 `Error::TokenStale`。旧变体保留但不再由任何代码路径产生。

### 破坏性变更与迁移

| # | 破坏点 | 迁移动作 |
|---|--------|---------|
| B1 | `MessageItemType` / `MessageState` / `MessageType` / `UploadMediaType` / `TypingStatus` / `MediaType` 加 `#[non_exhaustive]` | 对这些枚举做穷尽 `match` 的代码补 `_ =>` 分支 |
| B2 | `MessageItemType` 新增 `ToolCallStart` / `ToolCallResult` / `Unknown(i32)`；`MessageState` / `MessageType` 新增 `Unknown(i32)` | 同 B1；建议在 `_` 分支记录 `.code()` 便于诊断 |
| B3 | 上述三个入站枚举移除 `#[repr(u8)]` 与 `serde_repr` | 用 `.code()`（返回 `i32`）替代 `MessageItemType::Text as u8` 之类的整数 cast |
| B4 | `MessageItem` 新增 `tool_call_start_item` / `tool_call_result_item` | 用结构体字面量构造时改为 `..Default::default()` |
| B5 | `WeixinMessage` 新增 `run_id` | 同 B4 |
| B6 | `RefMessageInfo` 新增 `referenced_msg_id` 并加 `#[non_exhaustive]` | 改为只读使用；此后增补字段不再破坏 |
| B7 | `ToolCallStartItem` / `ToolCallResultItem` 首次引入即带 `#[non_exhaustive]` | 新类型，用 `Default` + 字段赋值构造 |
| B8 | `messaging::send::build_text_message()` 新增 `run_id: Option<&str>` 参数 | 传 `None` 等价于旧行为 |
| B9 | `MessageSender` 从 `messaging::inbound` 迁至 `messaging::sender` | 无需动作，旧路径保留 `pub use` re-export |

`MessageItem` 与 `WeixinMessage` **刻意不加** `#[non_exhaustive]`：它们是出站消息的构造入口，调用方可能需要手工组装。代价是协议每次扩展这两个结构体都会构成一次 B4/B5 类破坏。

## [0.2.0]

协议对齐 `@tencent-weixin/openclaw-weixin` v2.4.3：出站 Markdown 过滤、连接生命周期通知（notifyStart / notifyStop）、配对码验证登录流程。
