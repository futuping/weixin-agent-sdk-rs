//! Per-run outbound handle: `run_id` propagation, tool-call progress, and circuit breaking.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Mutex;

use crate::error::Result;
use crate::messaging::inbound::SendResult;
use crate::messaging::sender::MessageSender;
use crate::types::{
    MAX_CONSECUTIVE_TOOL_SEND_FAILURES, MessageItem, MessageItemType, ToolCallResultItem,
    ToolCallStartItem, ToolCallStatus,
};
use crate::util::{net_error, now_ms_i64, random::generate_run_id};

#[derive(Debug, Default)]
struct ToolProgressBreaker {
    consecutive_failures: u32,
    disabled: bool,
}

/// A scoped handle for one logical outbound run.
///
/// All messages sent through this handle carry the same `run_id`, which lets the
/// peer group them as one run. The run boundary is defined by the caller — this
/// SDK never infers it.
///
/// Obtain one from [`crate::MessageContext::run`] or [`crate::WeixinClient::run`].
///
/// # Tool-progress circuit breaker
///
/// Tool-call progress items (types 11 / 12) are best-effort telemetry. When the
/// server does not support them (returning an empty HTTP 200 body) or rejects
/// them, `tool_call_start` and `tool_call_result` log a warning instead of
/// failing the caller's turn. After 3 consecutive tool-progress send failures on
/// this run, the circuit breaker trips and drops all remaining tool-progress
/// sends (including already-queued concurrent calls) for the rest of this run,
/// preventing burst rate-limit bans (`ret = -2`) from blocking the final reply.
///
/// Ordinary `send_text` and `send_media` calls on the same `OutboundRun` are
/// never affected by the tool-progress breaker and still surface delivery errors.
///
/// # Example
///
/// ```rust,no_run
/// # use weixin_agent::{MessageContext, Result, ToolCallStatus};
/// # async fn demo(ctx: &MessageContext) -> Result<()> {
/// let run = ctx.run();
/// run.tool_call_start("bash", Some("call-1")).await?;
/// // ... execute the tool ...
/// run.tool_call_result("bash", Some("call-1"), ToolCallStatus::Completed)
///     .await?;
/// run.send_text("done").await?;
/// # Ok(())
/// # }
/// ```
pub struct OutboundRun {
    sender: Arc<MessageSender>,
    to: String,
    context_token: Option<String>,
    run_id: String,
    tool_breaker: Mutex<ToolProgressBreaker>,
    tool_disabled_fast: AtomicBool,
}

impl OutboundRun {
    /// Create a run with a freshly generated run ID.
    pub(crate) fn new(sender: Arc<MessageSender>, to: &str, context_token: Option<&str>) -> Self {
        Self {
            sender,
            to: to.to_owned(),
            context_token: context_token.map(String::from),
            run_id: generate_run_id(),
            tool_breaker: Mutex::new(ToolProgressBreaker::default()),
            tool_disabled_fast: AtomicBool::new(false),
        }
    }

    /// Override the auto-generated run ID (e.g. to reuse a caller-side run identifier).
    #[must_use]
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = run_id.into();
        self
    }

    /// The run ID carried by every message sent through this handle.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The recipient of this run.
    pub fn to(&self) -> &str {
        &self.to
    }

    /// Returns `true` if tool-progress messages have been circuit-broken for this run.
    pub fn is_tool_progress_disabled(&self) -> bool {
        self.tool_disabled_fast.load(Ordering::Acquire)
    }

    /// Send text (markdown filter applies per config, same as `reply_text`).
    pub async fn send_text(&self, text: &str) -> Result<SendResult> {
        self.sender
            .send_text(
                &self.to,
                text,
                self.context_token.as_deref(),
                Some(&self.run_id),
            )
            .await
    }

    /// Upload and send a media file.
    pub async fn send_media(&self, file_path: &Path) -> Result<SendResult> {
        self.sender
            .send_media(
                &self.to,
                file_path,
                self.context_token.as_deref(),
                Some(&self.run_id),
            )
            .await
    }

    /// Announce that a tool call started (best-effort, subject to per-run circuit breaker).
    ///
    /// `tool_call_id` pairs this event with the matching
    /// [`Self::tool_call_result`]; provide one whenever the peer may see
    /// overlapping calls.
    pub async fn tool_call_start(
        &self,
        tool_name: &str,
        tool_call_id: Option<&str>,
    ) -> Result<SendResult> {
        self.send_tool_progress_item(
            build_tool_call_start_item(tool_name, tool_call_id),
            "tool_call_start",
        )
        .await
    }

    /// Announce that a tool call finished (best-effort, subject to per-run circuit breaker).
    pub async fn tool_call_result(
        &self,
        tool_name: &str,
        tool_call_id: Option<&str>,
        status: ToolCallStatus,
    ) -> Result<SendResult> {
        self.send_tool_progress_item(
            build_tool_call_result_item(tool_name, tool_call_id, status),
            "tool_call_result",
        )
        .await
    }

    async fn send_tool_progress_item(
        &self,
        item: MessageItem,
        label: &'static str,
    ) -> Result<SendResult> {
        if self.tool_disabled_fast.load(Ordering::Acquire) {
            return Ok(SendResult {
                message_id: String::new(),
                server_message_id: None,
            });
        }

        let mut guard = self.tool_breaker.lock().await;
        // Re-check after acquiring the lock so any concurrent calls queued prior
        // to the 3rd failure are dropped without hitting the network.
        if guard.disabled {
            return Ok(SendResult {
                message_id: String::new(),
                server_message_id: None,
            });
        }

        match self
            .sender
            .send_item(
                &self.to,
                item,
                self.context_token.as_deref(),
                Some(&self.run_id),
            )
            .await
        {
            Ok(res) => {
                guard.consecutive_failures = 0;
                Ok(res)
            }
            Err(err) => {
                guard.consecutive_failures += 1;
                let failures = guard.consecutive_failures;
                let kind = net_error::classify(&err);
                if !guard.disabled && failures >= MAX_CONSECUTIVE_TOOL_SEND_FAILURES {
                    guard.disabled = true;
                    self.tool_disabled_fast.store(true, Ordering::Release);
                    tracing::warn!(
                        run_id = %self.run_id,
                        failures,
                        kind = kind.as_str(),
                        "tool progress disabled for run after consecutive send failures"
                    );
                }
                tracing::warn!(
                    label,
                    run_id = %self.run_id,
                    failures,
                    kind = kind.as_str(),
                    "tool progress send failed"
                );
                Ok(SendResult {
                    message_id: String::new(),
                    server_message_id: None,
                })
            }
        }
    }
}

/// Build a tool-call start item (type 11, not yet completed).
///
/// The markdown filter is deliberately not applied: `tool_name` is an identifier,
/// not display prose.
pub(crate) fn build_tool_call_start_item(
    tool_name: &str,
    tool_call_id: Option<&str>,
) -> MessageItem {
    MessageItem {
        item_type: Some(MessageItemType::ToolCallStart),
        create_time_ms: Some(now_ms_i64()),
        is_completed: Some(false),
        tool_call_start_item: Some(ToolCallStartItem {
            tool_name: Some(tool_name.to_owned()),
            tool_call_id: tool_call_id.map(String::from),
        }),
        ..Default::default()
    }
}

/// Build a tool-call result item (type 12, completed).
pub(crate) fn build_tool_call_result_item(
    tool_name: &str,
    tool_call_id: Option<&str>,
    status: ToolCallStatus,
) -> MessageItem {
    MessageItem {
        item_type: Some(MessageItemType::ToolCallResult),
        create_time_ms: Some(now_ms_i64()),
        is_completed: Some(true),
        tool_call_result_item: Some(ToolCallResultItem {
            tool_name: Some(tool_name.to_owned()),
            tool_call_id: tool_call_id.map(String::from),
            status: Some(status.as_str().to_owned()),
        }),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::api::client::HttpApiClient;
    use crate::api::config_cache::ConfigCache;
    use crate::cdn::download::DownloadOptions;
    use crate::config::WeixinConfig;

    fn make_sender(base_url: String) -> Arc<MessageSender> {
        let cfg = WeixinConfig::builder()
            .token("tok")
            .base_url(base_url)
            .build()
            .unwrap();
        let api = Arc::new(HttpApiClient::new(&cfg));
        let config_cache = Arc::new(ConfigCache::new(Arc::clone(&api)));
        Arc::new(MessageSender {
            api,
            cdn_base_url: cfg.cdn_base_url,
            config_cache,
            markdown_filter_enabled: true,
            download_options: DownloadOptions::default(),
        })
    }

    #[tokio::test]
    async fn circuit_breaker_trips_after_three_empty_responses_and_preserves_text() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = Arc::clone(&hits);

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                server_hits.fetch_add(1, Ordering::SeqCst);
                let body = if req.contains("\"text_item\"") {
                    "{\"ret\":0,\"message_id\":777}"
                } else {
                    ""
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let sender = make_sender(format!("http://{addr}/"));
        let run = Arc::new(sender.run("u1", Some("ctx")));

        // Queue 10 concurrent tool progress events; only 3 should hit the server.
        let mut tasks = Vec::new();
        for i in 0..10 {
            let r = Arc::clone(&run);
            tasks.push(tokio::spawn(async move {
                let id = format!("call-{i}");
                r.tool_call_start("bash", Some(&id)).await.unwrap()
            }));
        }
        for t in tasks {
            let _ = t.await.unwrap();
        }

        assert!(run.is_tool_progress_disabled());
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        // Text send on the same run must still succeed and must not reopen the breaker.
        let text_res = run.send_text("final answer").await.unwrap();
        assert_eq!(text_res.server_message_id.as_deref(), Some("777"));
        assert!(run.is_tool_progress_disabled());
        assert_eq!(hits.load(Ordering::SeqCst), 4);

        // Subsequent tool event remains dropped.
        run.tool_call_result("bash", Some("call-99"), ToolCallStatus::Completed)
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 4);

        // A new run starts with a fresh circuit breaker.
        let fresh = sender.run("u1", Some("ctx"));
        assert!(!fresh.is_tool_progress_disabled());
    }

    #[tokio::test]
    async fn successful_tool_send_resets_pre_trip_failure_streak() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let outcomes = [false, false, true, false, false, true];
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = Arc::clone(&hits);

        tokio::spawn(async move {
            for ok in outcomes {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 2048];
                let _ = sock.read(&mut buf).await;
                server_hits.fetch_add(1, Ordering::SeqCst);
                let body = if ok { "{\"ret\":0}" } else { "" };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let sender = make_sender(format!("http://{addr}/"));
        let run = sender.run("u1", Some("ctx"));
        for i in 0..outcomes.len() {
            let id = format!("c-{i}");
            run.tool_call_start("bash", Some(&id)).await.unwrap();
        }
        assert!(!run.is_tool_progress_disabled());
        assert_eq!(hits.load(Ordering::SeqCst), outcomes.len());
    }
}
