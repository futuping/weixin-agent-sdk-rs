# Weixin Agent SDK for Rust

[![Crates.io](https://img.shields.io/crates/v/weixin-agent.svg)](https://crates.io/crates/weixin-agent)
[![docs.rs](https://docs.rs/weixin-agent/badge.svg)](https://docs.rs/weixin-agent)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-%3E%3D1.85.0-orange.svg)](https://www.rust-lang.org)

微信 iLink AI Bot 协议的 Rust SDK 实现，基于 [`@tencent-weixin/openclaw-weixin`](https://www.npmjs.com/package/@tencent-weixin/openclaw-weixin) **v3.0.0-beta-1** 协议层等价移植。

本 SDK 是纯协议层实现，**不耦合 OpenClaw**，可用于自定义 Agent 接入微信 ClawBot 使用。

## 功能特性

- iLink Bot API 全端点封装（getUpdates / sendMessage / getUploadUrl / getConfig / sendTyping / notifyStart / notifyStop）
- 长轮询消息循环（自动退避重连、Token 失效处理与回调、动态超时调整、游标变更去重回调）
- CDN 文件上传/下载（AES-128-ECB 加解密、上传自动重试、下载 30s 停滞超时保护 + 可选总时限）
- 消息收发与无损 ID（文本、图片、视频、文件、语音；`uint64` 消息 ID 无损解析与出站 `server_message_id` 回传）
- 新版引用消息与局部引用解析（兼容 `svr_id` ID 引用、`PartialText` 与 `resolve_partial_quote`）
- 工具调用进度消息（item type 11 / 12）、`run_id` 出站关联与单轮连续 3 次失败自动熔断
- 出站文本 Markdown 过滤（`StreamingMarkdownFilter`，默认开启，可配置关闭）
- QR 码登录与实名授权协议封装（含 PIN 校验/`verify_pin`、IDC 重定向切换、非本人绑定实名 CGI `RealNameAuthClient`）
- 连接生命周期通知（notifyStart / notifyStop）与 `route_tag`（`SKRouteTag` + `_cradle_hostname`）支持
- 协议向前兼容：入站枚举保留未知 wire 值，协议新增类型不会打断消息解析
- 纯协议 SDK — 不管理状态持久化，由调用方自行决定存储策略
- 统一 async/await（基于 tokio + rustls）

## 协议版本

| 参考实现 | 版本 | 说明 |
|---------|------|------|
| [`@tencent-weixin/openclaw-weixin`](https://www.npmjs.com/package/@tencent-weixin/openclaw-weixin) | 3.0.0-beta-1 | 协议层等价移植（不包含 OpenClaw 插件宿主与本地存储层） |

版本变更与迁移指南见 [CHANGELOG.md](CHANGELOG.md)。

## 快速开始

添加依赖：

```toml
[dependencies]
weixin-agent = { git = "https://github.com/spensercai/weixin-agent-sdk-rs" }
tokio = { version = "1", features = ["full"] }
async-trait = "0.1"
```

最小示例：

```rust
use async_trait::async_trait;
use weixin_agent::{WeixinClient, WeixinConfig, MessageHandler, MessageContext, Result};

struct EchoBot;

#[async_trait]
impl MessageHandler for EchoBot {
    async fn on_message(&self, ctx: &MessageContext) -> Result<()> {
        if let Some(text) = &ctx.body {
            ctx.reply_text(text).await?;
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = WeixinConfig::builder()
        .token("your-bot-token")
        .build()?;

    WeixinClient::builder(config)
        .on_message(EchoBot)
        .build()?
        .start(None)
        .await
}
```

## SDK 与应用层的职责边界

本 SDK 只负责协议通信，不负责应用层逻辑：

| 职责 | SDK | 应用层 |
|------|:---:|:------:|
| HTTP API 封装 | ✅ | |
| 长轮询 + 重连 | ✅ | |
| CDN 上传/下载/加密/停滞超时 | ✅ | |
| 消息解析/构建 + 无损消息 ID | ✅ | |
| 引用 ID (`svr_id`) 与局部引用算法 (`resolve_partial_quote`) | ✅ | |
| 出站 Markdown 过滤 | ✅ | |
| 出站 run 关联（run_id）+ 工具进度构建与熔断 | ✅ | |
| QR 码登录与实名授权 CGI 调用 | ✅ | |
| 连接生命周期通知 | ✅ | |
| Context Token 内存管理 | ✅ | |
| sync_buf / 待处理消息队列持久化 | | ✅ |
| 引用历史消息缓存（如 SQLite） | | ✅ |
| 账号凭证存储 | | ✅ |
| 权限白名单 / 扫码主人校验 | | ✅ |
| 斜杠命令 / 连续消息防抖合并 | | ✅ |
| run 边界与工具进度上报时机 | | ✅ |

`sync_buf` 通过 `MessageHandler::on_sync_buf_updated()` 回调通知，调用方自行持久化。Context Token 提供 `export_all()` / `import()` 接口供调用方备份恢复。

## 核心 API

### WeixinConfig

```rust
let config = WeixinConfig::builder()
    .token("your-bot-token")
    .bot_agent("my-app/1.0")                       // 可选，默认 "weixin-agent-rs/0.4.0"（按 Name/Version 清洗）
    .markdown_filter(false)                        // 可选，默认 true（开启出站 markdown 过滤）
    .route_tag(10086)                              // 可选，同时发送 SKRouteTag 头与 _cradle_hostname=g10086
    .download_idle_timeout(Duration::from_secs(30)) // 可选，CDN 下载停滞超时，默认 30s
    .base_url("https://custom.example.com/")       // 可选
    .build()?;
```

### MessageHandler trait

```rust
#[async_trait]
pub trait MessageHandler: Send + Sync {
    /// 处理收到的消息
    async fn on_message(&self, ctx: &MessageContext) -> Result<()>;

    /// sync_buf 更新回调 — 在此持久化
    async fn on_sync_buf_updated(&self, _sync_buf: &str) -> Result<()> { Ok(()) }

    /// Token 失效回调 — SDK 随后暂停长轮询进入冷却；应在此标记该账号需重新扫码登录
    async fn on_token_stale(&self, _info: &TokenStaleInfo) -> Result<()> { Ok(()) }

    /// 启动前回调
    async fn on_start(&self) -> Result<()> { Ok(()) }

    /// 关闭前回调
    async fn on_shutdown(&self) -> Result<()> { Ok(()) }
}
```

Token 失效（errcode `-14`）后 SDK 只暂停**长轮询** 1 小时；主动发送不受此暂停影响。需要立即停止循环时，用 `WeixinClientBuilder::with_cancel_token` 注入一个自己持有的 `CancellationToken`，在 `on_token_stale` 中取消它。

### MessageContext

```rust
impl MessageContext {
    pub async fn reply_text(&self, text: &str) -> Result<SendResult>;
    pub async fn reply_media(&self, file_path: &Path) -> Result<SendResult>;
    pub async fn download_media(&self, media: &MediaInfo, dest: &Path) -> Result<PathBuf>;
    pub async fn send_typing(&self) -> Result<()>;
    pub async fn cancel_typing(&self) -> Result<()>;
    /// 开启一个出站 run（同一 run_id 贯穿本轮所有出站消息）
    pub fn run(&self) -> OutboundRun;
}
```

### 出站 Run 与工具调用进度

一轮回复里可能既有工具调用进度、又有最终答案。`OutboundRun` 让这些消息共享同一个 `run_id`，服务端据此把它们归为同一次运行：

```rust
use weixin_agent::ToolCallStatus;

let run = ctx.run();                       // 自动生成 run_id
run.tool_call_start("bash", Some("call-1")).await?;
// ... 执行工具 ...
run.tool_call_result("bash", Some("call-1"), ToolCallStatus::Completed).await?;
run.send_text("执行完成，结果是 ...").await?;
```

要点：

- **内置单轮工具进度熔断** — 对齐上游 v3.0.0-beta-1：当服务端不支持 item type 11 / 12（返回 HTTP 200 空响应体）或返回错误时，`tool_call_start` / `tool_call_result` 作为尽力而为（best-effort）遥测不会打断调用方逻辑；同一 `OutboundRun` 内连续失败达 3 次后自动熔断，丢弃该 run 后续及排队中的工具进度请求，避免触发服务端突发反刷限制（`ret = -2`），同 run 的 `send_text` / `send_media` 不受影响。
- **顺序由 `await` 保证** — 每次发送是一次独立 HTTP 请求，依次 await 即为对端可见顺序；并发 spawn 则顺序由调用方负责。
- **run 边界是应用层概念** — SDK 不替调用方推断；已有自己的运行标识时用 `.with_run_id(id)` 覆盖。
- **是否上报进度是应用层策略** — 不调用这两个原语即等于关闭该能力；可通过 `run.is_tool_progress_disabled()` 查询是否已熔断。
- `client.run(to, context_token)` 提供无入站消息时的同等入口。

真机行为与协议背景：

- 进度消息（item type 11 / 12）在未启用该能力的后端上返回 HTTP 200 空响应体、**不分配 `message_id`**（而含文本/媒体的消息返回 `{"message_id": <uint64>}`）。SDK 底层将空响应体识别为 `Error::EmptyResponse`，由 `OutboundRun` 在连续 3 次失败后自动熔断本轮进度发送。
- `run_id` 应视为服务端侧关联字段。
- 若你的产品当前强依赖用户可见进度，请使用普通文本消息。

### 发送失败必须处理

`sendMessage` 成功时返回 JSON（如 `{"message_id":…}`，可能不含 `ret`），失败时返回非零 `ret` 或空响应体，SDK 将其转为 `Err(Error::Api { .. })` 或 `Err(Error::EmptyResponse)`。实测存在的情况：

- **突发发送触发服务端反刷限制** → `{"ret":-2,"errmsg":"prepare failed"}`，此后**分钟级**内该 bot 的所有发送都失败（与 `context_token` 无关），随后自愈。实测边界：34 秒内 18 条会触发，170 秒内 10 条安全。

所以：一轮回复里不要无节制连发，长回复应自行合并分片而非拆成大量小消息；并且**务必处理 `send_text` / `reply_text` 返回的 `Err`** —— 忽略它等于静默丢消息。

另注：`client_id` 由 SDK 每次发送自动生成且必须唯一；实测复用同一 `client_id` 会导致后续消息虽被服务端接受却**不在客户端显示**（客户端按 `client_id` 去重）。

### QR 码登录

在创建 `WeixinClient` 之前，可通过 `StandaloneQrLogin` 独立完成 QR 码登录获取 token：

```rust
use weixin_agent::{StandaloneQrLogin, WeixinConfig, LoginStatus};

let config = WeixinConfig::builder().token("").build()?;
let qr = StandaloneQrLogin::new(&config);
let mut session = qr.start(None, &[]).await?;
println!("请扫描二维码: {}", session.qrcode_img_content);

loop {
    match qr.poll_status(&session, None).await? {
        LoginStatus::Confirmed { bot_token, base_url, .. } => {
            // 保存 token，用 token 创建 WeixinClient
            break;
        }
        LoginStatus::ScannedButRedirect { redirect_host } => {
            // 切换后续状态轮询到指定 IDC 域名
            session.set_redirect_host(&redirect_host);
        }
        LoginStatus::NeedVerifyCode => {
            // 提示用户输入手机上显示的 PIN 码
            // 下次 poll_status 时传入 Some("1234")
        }
        LoginStatus::Expired => { /* 重新获取 QR 码 */ }
        _ => tokio::time::sleep(Duration::from_secs(2)).await,
    }
}
```

如需强制开启绑定 PIN 校验，或走「非本人绑定」的实名授权流程，可使用 `QrStartOptions` 与 `RealNameAuthClient`：

```rust
use weixin_agent::{QrStartOptions, RealNameAuthClient, RealNameAuthStatus};

// 非本人绑定时：先获取实名授权二维码并轮询通过，拿到 bot_spam_ticket
let realname = RealNameAuthClient::new();
let ticket = realname.get_auth_url().await?;
// 展示 ticket.auth_url 供操作者实名微信扫码，轮询 query_auth_result(&ticket.bot_spam_ticket) 直至 Approved

let opts = QrStartOptions::new()
    .verify_pin(true)
    .bot_spam_ticket(ticket.bot_spam_ticket);
let session = qr.start_with_options(&opts).await?;
```

已有 `WeixinClient` 实例时也可通过 `client.qr_login()` 获取 QR 登录 API：

```rust
let qr = client.qr_login();
let session = qr.start(None, &[]).await?;
// ... 同上
```

### Markdown 过滤

SDK 默认对出站文本应用 `StreamingMarkdownFilter`，过滤微信不支持的 Markdown 语法：

```rust
use weixin_agent::{StreamingMarkdownFilter, filter_markdown};

// 一次性过滤
let filtered = filter_markdown("**粗体** *中文斜体* ![img](url)");
// → "**粗体** 中文斜体 "（保留粗体，去除 CJK 斜体标记，移除图片）

// 流式过滤（适用于 LLM 流式输出）
let mut f = StreamingMarkdownFilter::new();
let out1 = f.feed("**hello** ");
let out2 = f.feed("*world*");
let out3 = f.flush();
```

通过 `.markdown_filter(false)` 关闭：

```rust
let config = WeixinConfig::builder()
    .token("tok")
    .markdown_filter(false)
    .build()?;
```

### 主动发送消息

```rust
client.send_text("user_id", "hello", Some("context_token")).await?;
client.send_media("user_id", Path::new("/path/to/file.jpg"), None).await?;
```

## 项目结构

```
src/
├── lib.rs              # 公共 API 导出
├── client.rs           # WeixinClient + Builder
├── config.rs           # WeixinConfig（协议级配置）
├── error.rs            # 统一错误类型
├── types.rs            # 协议类型定义
├── api/                # iLink Bot HTTP API
│   ├── client.rs       # HTTP 客户端（含 notifyStart/notifyStop）
│   ├── session_guard.rs # 长轮询暂停/冷却
│   └── config_cache.rs # typing_ticket 缓存
├── monitor/            # 长轮询消息循环
├── messaging/          # 消息解析/构建/发送
│   ├── sender.rs       # 统一出站装配入口
│   ├── outbound_run.rs # OutboundRun（run_id + 工具调用进度）
│   ├── markdown_filter.rs # 出站 Markdown 过滤器
│   └── ...
├── cdn/                # CDN 上传/下载 + AES-ECB
├── qr_login/           # QR 码登录 API（含配对码验证）
├── media/              # MIME 类型检测
└── util/               # 日志脱敏 / ID 生成 / 网络错误分类
```

## 文档

- [整体架构](docs/architecture.md)
- [长轮询生命周期](docs/poll-lifecycle.md)
- [CDN 上传流程](docs/cdn-upload.md)
- [变更日志与迁移指南](CHANGELOG.md)

## 与 Node.js 版本的设计差异

| Node.js (openclaw-weixin) | Rust (weixin-agent) | 说明 |
|---|---|---|
| OpenClaw 插件框架 | 独立 SDK | 不耦合宿主框架 |
| 文件系统持久化 | 回调 + export/import | 调用方决定存储策略 |
| 内置斜杠命令 | 不包含 | 应用层自行实现 |
| 内置账号管理 | 不包含 | 应用层自行实现 |
| 类/回调函数 | Trait + Builder | Rust 惯用模式 |
| 自定义 JSON logger | tracing | Rust 生态标准 |
| native-tls (OpenSSL) | rustls | 纯 Rust TLS，无系统依赖 |

## 环境要求

- Rust ≥ 1.85.0（edition 2024）
- tokio 异步运行时

## License

MIT
