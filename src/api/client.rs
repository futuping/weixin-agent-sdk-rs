//! HTTP API client for the Weixin iLink Bot API.

use std::time::Duration;

use crate::config::WeixinConfig;
use crate::error::{Error, Result};
use crate::types::{
    BaseInfo, CHANNEL_VERSION, DEFAULT_BOT_AGENT, DEFAULT_CONFIG_TIMEOUT_MS, GetConfigRequest,
    GetConfigResponse, GetUpdatesRequest, GetUpdatesResponse, GetUploadUrlRequest,
    GetUploadUrlResponse, ILINK_APP_ID, SendMessageRequest, SendMessageResponse, SendTypingRequest,
    build_base_info_with_agent,
};
use crate::util::{net_error, redact};

const BOT_AGENT_MAX_LEN: usize = 256;

fn parse_leading_u32(segment: &str) -> Option<u32> {
    let digits: String = segment.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// Encode version string as `(major<<16)|(minor<<8)|patch`.
///
/// Accepts optional leading `v`/`V` and ignores any suffix after the patch
/// digits (such as `-beta-1`, `-rc.1`, `+build`, or `/host-1.0`).
pub(crate) fn build_client_version(version: &str) -> u32 {
    let trimmed = version.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let mut parts = stripped.split('.');
    let major = parts.next().and_then(parse_leading_u32).unwrap_or(0) & 0xff;
    let minor = parts.next().and_then(parse_leading_u32).unwrap_or(0) & 0xff;
    let patch = parts.next().and_then(parse_leading_u32).unwrap_or(0) & 0xff;
    (major << 16) | (minor << 8) | patch
}

fn is_valid_product(token: &str) -> bool {
    let Some((name, ver)) = token.split_once('/') else {
        return false;
    };
    let valid_name = (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    let valid_ver = (1..=32).contains(&ver.len())
        && ver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'));
    valid_name && valid_ver
}

fn is_valid_comment_inner(inner: &str) -> bool {
    (1..=64).contains(&inner.len())
        && inner
            .bytes()
            .all(|b| (0x20..=0x7e).contains(&b) && b != b'(' && b != b')')
}

/// Sanitize a `bot_agent` value into wire-safe UA-style `Name/Version [(comment)]` tokens.
///
/// Tokens that fail the grammar are dropped silently; falls back to
/// [`DEFAULT_BOT_AGENT`] when empty or when all tokens are rejected, and
/// truncates at token boundaries to stay within 256 UTF-8 bytes.
pub fn sanitize_bot_agent(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_BOT_AGENT.to_owned();
    }

    let raw_tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let mut tokens: Vec<String> = Vec::with_capacity(raw_tokens.len());
    let mut idx = 0;
    while idx < raw_tokens.len() {
        let tok = raw_tokens[idx];
        if tok.starts_with('(') && !tok.ends_with(')') {
            let mut acc = tok.to_owned();
            while idx + 1 < raw_tokens.len() && !acc.ends_with(')') {
                idx += 1;
                acc.push(' ');
                acc.push_str(raw_tokens[idx]);
            }
            tokens.push(acc);
        } else {
            tokens.push(tok.to_owned());
        }
        idx += 1;
    }

    let mut accepted: Vec<String> = Vec::new();
    let mut pending_product: Option<String> = None;
    for tok in tokens {
        if tok.starts_with('(') && tok.ends_with(')') && tok.len() >= 2 {
            let inner = &tok[1..tok.len() - 1];
            if let Some(prod) = pending_product.take() {
                if is_valid_comment_inner(inner) {
                    accepted.push(format!("{prod} ({inner})"));
                } else {
                    accepted.push(prod);
                }
            }
            continue;
        }
        if let Some(prod) = pending_product.take() {
            accepted.push(prod);
        }
        if is_valid_product(&tok) {
            pending_product = Some(tok);
        }
    }
    if let Some(prod) = pending_product {
        accepted.push(prod);
    }

    if accepted.is_empty() {
        return DEFAULT_BOT_AGENT.to_owned();
    }

    let joined = accepted.join(" ");
    if joined.len() <= BOT_AGENT_MAX_LEN {
        return joined;
    }

    let mut truncated: Vec<&str> = Vec::new();
    let mut len = 0;
    for item in &accepted {
        let add = usize::from(!truncated.is_empty()) + item.len();
        if len + add > BOT_AGENT_MAX_LEN {
            break;
        }
        truncated.push(item);
        len += add;
    }
    if truncated.is_empty() {
        DEFAULT_BOT_AGENT.to_owned()
    } else {
        truncated.join(" ")
    }
}

/// Convert `route_tag` to its `_cradle_hostname` query value (`"10086"` -> `"g10086"`).
pub(crate) fn cradle_hostname(route_tag: Option<&str>) -> Option<String> {
    let value = route_tag?.trim();
    if value.is_empty() {
        return None;
    }
    if value.starts_with('g') {
        Some(value.to_owned())
    } else {
        Some(format!("g{value}"))
    }
}

/// Append `_cradle_hostname=g<route_tag>` to a parsed URL when `route_tag` is set.
pub(crate) fn append_cradle_hostname(url: &mut url::Url, route_tag: Option<&str>) {
    if let Some(cradle) = cradle_hostname(route_tag) {
        url.query_pairs_mut()
            .append_pair("_cradle_hostname", &cradle);
    }
}

pub(crate) fn build_api_url(base_url: &str, endpoint: &str, route_tag: Option<&str>) -> String {
    let raw = format!("{base_url}{endpoint}");
    if route_tag.is_none() {
        return raw;
    }
    if let Ok(mut parsed) = url::Url::parse(&raw) {
        append_cradle_hostname(&mut parsed, route_tag);
        parsed.into()
    } else {
        raw
    }
}

/// Generate a random `X-WECHAT-UIN` header value.
fn random_wechat_uin() -> String {
    use base64::Engine;
    use rand::Rng;
    let n: u32 = rand::rng().random();
    base64::engine::general_purpose::STANDARD.encode(n.to_string().as_bytes())
}

pub(crate) fn ensure_trailing_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

/// Log a transport-level failure with a redacted URL and a failure category.
///
/// The error itself is deliberately **not** logged: `reqwest::Error` and its
/// source chain can carry the full URL including its query string, which would
/// defeat redaction (standards §1.3).
fn log_transport_failure(method: &str, url: &str, timeout: Option<Duration>, err: &Error) {
    let kind = net_error::classify(err);
    tracing::error!(
        method,
        url = redact::redact_url(url),
        timeout_ms = timeout.map(|t| u64::try_from(t.as_millis()).unwrap_or(u64::MAX)),
        kind = kind.as_str(),
        description = kind.description(),
        "HTTP transport failure"
    );
}

/// Validate a raw `sendMessage` response body and extract any server `message_id`.
///
/// - An empty body is rejected with [`Error::EmptyResponse`]: `ilink/bot/sendmessage`
///   returns HTTP 200 with an empty body when the endpoint or item type (such as
///   tool-call progress items 11 / 12) is not supported by the server. Surfacing
///   this lets `OutboundRun` trip its per-run tool-progress circuit breaker
///   instead of spamming unsupported requests and triggering anti-spam limits.
/// - A missing or zero `ret` is success (`{"message_id": <uint64>}` omits `ret`).
/// - A non-zero `ret` surfaces as [`Error::Api`].
pub(crate) fn validate_send_message_response(raw: &str) -> Result<Option<String>> {
    if raw.trim().is_empty() {
        return Err(Error::EmptyResponse);
    }
    let resp: SendMessageResponse = serde_json::from_str(raw)?;
    match resp.ret {
        Some(ret) if ret != 0 => Err(Error::Api {
            errcode: ret,
            errmsg: resp.errmsg.unwrap_or_default(),
        }),
        _ => Ok(resp
            .message_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())),
    }
}

/// Low-level HTTP client for all iLink Bot API endpoints.
pub(crate) struct HttpApiClient {
    base_url: String,
    token: String,
    route_tag: Option<String>,
    api_timeout: Duration,
    bot_agent: String,
    http: reqwest::Client,
}

impl HttpApiClient {
    /// Create a new API client from config.
    pub fn new(config: &WeixinConfig) -> Self {
        Self {
            base_url: ensure_trailing_slash(&config.base_url),
            token: config.token.clone(),
            route_tag: config.route_tag.clone(),
            api_timeout: config.api_timeout,
            bot_agent: config.bot_agent.clone(),
            http: reqwest::Client::new(),
        }
    }

    fn common_headers(&self) -> Vec<(&'static str, String)> {
        let mut h = vec![
            ("iLink-App-Id", ILINK_APP_ID.to_owned()),
            (
                "iLink-App-ClientVersion",
                build_client_version(CHANNEL_VERSION).to_string(),
            ),
        ];
        if let Some(tag) = self.route_tag.as_deref() {
            h.push(("SKRouteTag", tag.to_owned()));
        }
        h
    }

    fn post_headers(&self) -> Vec<(&'static str, String)> {
        let mut h = vec![
            ("Content-Type", "application/json".to_owned()),
            ("AuthorizationType", "ilink_bot_token".to_owned()),
            ("X-WECHAT-UIN", random_wechat_uin()),
        ];
        if !self.token.is_empty() {
            h.push(("Authorization", format!("Bearer {}", self.token.trim())));
        }
        h.extend(self.common_headers());
        h
    }

    /// POST a JSON body and return the raw response text.
    ///
    /// The single transport path for authenticated POSTs; [`Self::post_json`] is a
    /// thin deserializing wrapper over it.
    async fn post_raw(
        &self,
        endpoint: &str,
        body: &impl serde::Serialize,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let url = build_api_url(&self.base_url, endpoint, self.route_tag.as_deref());
        let body_str = serde_json::to_string(body)?;
        tracing::debug!(
            url = redact::redact_url(&url),
            body = redact::redact_body_default(&body_str),
            "POST"
        );

        let mut builder = self.http.post(&url).body(body_str);
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        for (k, v) in self.post_headers() {
            builder = builder.header(k, v);
        }

        let response = match builder.send().await {
            Ok(r) => r,
            Err(e) => {
                let err = Error::Http(e);
                log_transport_failure("POST", &url, timeout, &err);
                return Err(err);
            }
        };
        let status = response.status();
        let raw = match response.text().await {
            Ok(t) => t,
            Err(e) => {
                let err = Error::Http(e);
                log_transport_failure("POST", &url, timeout, &err);
                return Err(err);
            }
        };
        tracing::debug!(
            status = %status,
            body = redact::redact_body_default(&raw),
            "response"
        );
        if !status.is_success() {
            return Err(Error::Api {
                errcode: i32::from(status.as_u16()),
                errmsg: raw,
            });
        }
        Ok(raw)
    }

    async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        body: &impl serde::Serialize,
        timeout: Option<Duration>,
    ) -> Result<T> {
        let raw = self.post_raw(endpoint, body, timeout).await?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// Long-poll `getUpdates`. On client-side timeout, returns an empty response.
    pub async fn get_updates(
        &self,
        request: &GetUpdatesRequest,
        timeout: Duration,
    ) -> Result<GetUpdatesResponse> {
        let url = build_api_url(
            &self.base_url,
            "ilink/bot/getupdates",
            self.route_tag.as_deref(),
        );
        let body_str = serde_json::to_string(request)?;

        let mut builder = self.http.post(&url).timeout(timeout).body(body_str);
        for (k, v) in self.post_headers() {
            builder = builder.header(k, v);
        }

        let response = match builder.send().await {
            Ok(r) => r,
            Err(e) if e.is_timeout() => {
                tracing::debug!("getUpdates: client-side timeout, returning empty response");
                return Ok(GetUpdatesResponse {
                    ret: Some(0),
                    msgs: Some(Vec::new()),
                    get_updates_buf: Some(request.get_updates_buf.clone()),
                    ..Default::default()
                });
            }
            Err(e) => return Err(e.into()),
        };

        let status = response.status();
        let raw = match response.text().await {
            Ok(t) => t,
            Err(e) if e.is_timeout() => {
                tracing::debug!("getUpdates: body timeout, returning empty response");
                return Ok(GetUpdatesResponse {
                    ret: Some(0),
                    msgs: Some(Vec::new()),
                    get_updates_buf: Some(request.get_updates_buf.clone()),
                    ..Default::default()
                });
            }
            Err(e) => return Err(e.into()),
        };

        if !status.is_success() {
            return Err(Error::Api {
                errcode: i32::from(status.as_u16()),
                errmsg: raw,
            });
        }
        Ok(serde_json::from_str(&raw)?)
    }

    /// Send a message and return the server-assigned `message_id` when present.
    ///
    /// Returns an error when the server reports an empty body or a non-zero `ret`:
    /// an HTTP 200 with a business-level failure means the message was **not**
    /// delivered.
    pub async fn send_message(&self, request: &SendMessageRequest) -> Result<Option<String>> {
        let raw = self
            .post_raw("ilink/bot/sendmessage", request, Some(self.api_timeout))
            .await?;
        validate_send_message_response(&raw)
    }

    /// Get a pre-signed CDN upload URL.
    pub async fn get_upload_url(
        &self,
        request: &GetUploadUrlRequest,
    ) -> Result<GetUploadUrlResponse> {
        self.post_json("ilink/bot/getuploadurl", request, Some(self.api_timeout))
            .await
    }

    /// Fetch bot config (`typing_ticket`).
    pub async fn get_config(
        &self,
        user_id: &str,
        context_token: Option<&str>,
    ) -> Result<GetConfigResponse> {
        let body = GetConfigRequest {
            ilink_user_id: user_id.to_owned(),
            context_token: context_token.map(String::from),
            base_info: self.base_info(),
        };
        self.post_json(
            "ilink/bot/getconfig",
            &body,
            Some(Duration::from_millis(DEFAULT_CONFIG_TIMEOUT_MS)),
        )
        .await
    }

    /// Send a typing indicator.
    pub async fn send_typing(&self, request: &SendTypingRequest) -> Result<()> {
        let _: serde_json::Value = self
            .post_json(
                "ilink/bot/sendtyping",
                request,
                Some(Duration::from_millis(DEFAULT_CONFIG_TIMEOUT_MS)),
            )
            .await?;
        Ok(())
    }

    /// Build a `BaseInfo` with the configured `bot_agent`.
    pub fn base_info(&self) -> BaseInfo {
        build_base_info_with_agent(&self.bot_agent)
    }

    /// POST request without auth token (for QR login endpoint).
    pub async fn api_post(
        &self,
        endpoint: &str,
        body: &impl serde::Serialize,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let url = build_api_url(&self.base_url, endpoint, self.route_tag.as_deref());
        let body_str = serde_json::to_string(body)?;
        tracing::debug!(
            url = redact::redact_url(&url),
            body = redact::redact_body_default(&body_str),
            "POST (no-auth)"
        );

        let mut builder = self.http.post(&url).body(body_str);
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        builder = builder
            .header("Content-Type", "application/json")
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", random_wechat_uin());
        for (k, v) in self.common_headers() {
            builder = builder.header(k, v);
        }

        let response = match builder.send().await {
            Ok(r) => r,
            Err(e) => {
                let err = Error::Http(e);
                log_transport_failure("POST", &url, timeout, &err);
                return Err(err);
            }
        };
        let status = response.status();
        let raw = match response.text().await {
            Ok(t) => t,
            Err(e) => {
                let err = Error::Http(e);
                log_transport_failure("POST", &url, timeout, &err);
                return Err(err);
            }
        };
        if !status.is_success() {
            return Err(Error::Api {
                errcode: i32::from(status.as_u16()),
                errmsg: raw,
            });
        }
        Ok(raw)
    }

    /// Notify server that this bot is starting (best-effort).
    pub async fn notify_start(&self) -> Result<()> {
        let body = serde_json::json!({ "base_info": self.base_info() });
        let _: serde_json::Value = self
            .post_json(
                "ilink/bot/msg/notifystart",
                &body,
                Some(Duration::from_secs(10)),
            )
            .await?;
        Ok(())
    }

    /// Notify server that this bot is stopping (best-effort).
    pub async fn notify_stop(&self) -> Result<()> {
        let body = serde_json::json!({ "base_info": self.base_info() });
        let _: serde_json::Value = self
            .post_json(
                "ilink/bot/msg/notifystop",
                &body,
                Some(Duration::from_secs(10)),
            )
            .await?;
        Ok(())
    }

    /// GET request for QR code endpoints, optionally overriding the base URL (for IDC redirect).
    pub async fn api_get_with_base(
        &self,
        base_url_override: Option<&str>,
        endpoint: &str,
        timeout: Duration,
    ) -> Result<String> {
        let base = base_url_override.map_or_else(|| self.base_url.clone(), ensure_trailing_slash);
        let url = build_api_url(&base, endpoint, self.route_tag.as_deref());
        tracing::debug!(url = redact::redact_url(&url), "GET");

        let mut builder = self.http.get(&url).timeout(timeout);
        for (k, v) in self.common_headers() {
            builder = builder.header(k, v);
        }

        let response = match builder.send().await {
            Ok(r) => r,
            Err(e) => {
                let err = Error::Http(e);
                log_transport_failure("GET", &url, Some(timeout), &err);
                return Err(err);
            }
        };
        let status = response.status();
        let raw = match response.text().await {
            Ok(t) => t,
            Err(e) => {
                let err = Error::Http(e);
                log_transport_failure("GET", &url, Some(timeout), &err);
                return Err(err);
            }
        };
        if !status.is_success() {
            return Err(Error::Api {
                errcode: i32::from(status.as_u16()),
                errmsg: raw,
            });
        }
        Ok(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_client_version_encoding() {
        assert_eq!(build_client_version("2.1.1"), (2 << 16) | (1 << 8) | 1);
        assert_eq!(build_client_version("1.0.0"), 1 << 16);
        assert_eq!(build_client_version("0.0.1"), 1);
        assert_eq!(build_client_version("3.0.0-beta-1"), 3 << 16);
        assert_eq!(build_client_version("v3.0.5-rc.1"), (3 << 16) | 5);
        assert_eq!(
            build_client_version("V3.1.2/hermes-1.2.0"),
            (3 << 16) | (1 << 8) | 2
        );
        assert_eq!(build_client_version(""), 0);
    }

    #[test]
    fn sanitize_bot_agent_rules() {
        assert_eq!(sanitize_bot_agent(""), DEFAULT_BOT_AGENT);
        assert_eq!(sanitize_bot_agent("   \t\n"), DEFAULT_BOT_AGENT);
        assert_eq!(sanitize_bot_agent("MyBot/1.2.0"), "MyBot/1.2.0");
        assert_eq!(
            sanitize_bot_agent("MyBot/1.2.0 LangChain/0.3.5"),
            "MyBot/1.2.0 LangChain/0.3.5"
        );
        assert_eq!(
            sanitize_bot_agent("MyBot/1.2.0 (built on macos)"),
            "MyBot/1.2.0 (built on macos)"
        );
        assert_eq!(
            sanitize_bot_agent("MyBot/1.2.0-rc.1+build.5"),
            "MyBot/1.2.0-rc.1+build.5"
        );
        assert_eq!(sanitize_bot_agent("My Bot ValidApp/1.0"), "ValidApp/1.0");
        assert_eq!(sanitize_bot_agent("中文/1.0"), DEFAULT_BOT_AGENT);
        assert_eq!(sanitize_bot_agent("(orphan) MyBot/1.0"), "MyBot/1.0");
        assert_eq!(sanitize_bot_agent("MyBot/1.0 (中文)"), "MyBot/1.0");

        let many: String = (0..50)
            .map(|i| format!("App{i}/1.0"))
            .collect::<Vec<_>>()
            .join(" ");
        let truncated = sanitize_bot_agent(&many);
        assert!(truncated.len() <= 256);
        assert!(truncated.starts_with("App0/1.0"));
    }

    #[test]
    fn cradle_hostname_and_url_query() {
        assert_eq!(cradle_hostname(Some("10086")).as_deref(), Some("g10086"));
        assert_eq!(cradle_hostname(Some("g10086")).as_deref(), Some("g10086"));
        assert!(cradle_hostname(Some("  ")).is_none());
        assert!(cradle_hostname(None).is_none());

        let url = build_api_url(
            "https://ilinkai.weixin.qq.com/",
            "ilink/bot/get_bot_qrcode?bot_type=3",
            Some("10086"),
        );
        assert!(url.contains("bot_type=3"));
        assert!(url.contains("_cradle_hostname=g10086"));
    }

    #[test]
    fn ensure_trailing_slash_adds() {
        assert_eq!(
            ensure_trailing_slash("https://example.com"),
            "https://example.com/"
        );
    }

    #[test]
    fn ensure_trailing_slash_noop() {
        assert_eq!(
            ensure_trailing_slash("https://example.com/"),
            "https://example.com/"
        );
    }

    #[test]
    fn random_wechat_uin_format() {
        use base64::Engine;
        let uin = random_wechat_uin();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&uin)
            .unwrap();
        let s = std::str::from_utf8(&decoded).unwrap();
        assert!(s.parse::<u32>().is_ok());
    }

    #[test]
    fn send_message_accepts_zero_ret_and_extracts_lossless_id() {
        assert_eq!(
            validate_send_message_response(r#"{"ret":0}"#).unwrap(),
            None
        );
        assert_eq!(
            validate_send_message_response(r#"{"ret":0,"message_id":18446744073709551615}"#)
                .unwrap()
                .as_deref(),
            Some("18446744073709551615")
        );
    }

    #[test]
    fn send_message_accepts_absent_ret() {
        assert_eq!(validate_send_message_response("{}").unwrap(), None);
    }

    #[test]
    fn send_message_rejects_empty_body() {
        assert!(matches!(
            validate_send_message_response(""),
            Err(Error::EmptyResponse)
        ));
        assert!(matches!(
            validate_send_message_response("   \n"),
            Err(Error::EmptyResponse)
        ));
    }

    #[test]
    fn send_message_rejects_non_zero_ret_with_errcode_and_msg() {
        let err =
            validate_send_message_response(r#"{"ret":-14,"errmsg":"stale token"}"#).unwrap_err();
        match err {
            Error::Api { errcode, errmsg } => {
                assert_eq!(errcode, -14);
                assert_eq!(errmsg, "stale token");
            }
            other => panic!("expected Error::Api, got {other:?}"),
        }
    }

    #[test]
    fn send_message_rejects_malformed_body() {
        // Cannot tell success from failure → must not be assumed OK.
        assert!(validate_send_message_response("not json").is_err());
    }

    /// End-to-end over the real HTTP path: an HTTP 200 carrying a business-level
    /// failure must surface as an error, which the pure-function tests above
    /// cannot prove on their own.
    #[tokio::test]
    async fn send_message_surfaces_server_ret_as_api_error() {
        use crate::messaging::send::build_text_message;
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let body = r#"{"ret":-14,"errmsg":"stale token"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
        });

        let cfg = WeixinConfig::builder()
            .token("t")
            .base_url(format!("http://{addr}/"))
            .build()
            .unwrap();
        let api = HttpApiClient::new(&cfg);
        let req = build_text_message("u1", "hi", None, None, api.base_info());
        assert!(matches!(
            api.send_message(&req).await,
            Err(Error::Api { errcode: -14, .. })
        ));
    }

    #[tokio::test]
    async fn api_timeout_covers_stalled_response_body() {
        use crate::messaging::send::build_text_message;
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            // Send headers + partial body, then hold connection open without finishing.
            let partial = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nContent-Type: application/json\r\n\r\n{\"ret\":";
            let _ = sock.write_all(partial.as_bytes()).await;
            let _ = sock.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let cfg = WeixinConfig::builder()
            .token("t")
            .base_url(format!("http://{addr}/"))
            .api_timeout(Duration::from_millis(80))
            .build()
            .unwrap();
        let api = HttpApiClient::new(&cfg);
        let req = build_text_message("u1", "hi", None, None, api.base_info());
        let err = api.send_message(&req).await.unwrap_err();
        assert_eq!(net_error::classify(&err), net_error::NetErrorKind::Timeout);
    }

    #[tokio::test]
    async fn route_tag_sends_header_and_cradle_query_param() {
        use crate::messaging::send::build_text_message;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = r#"{"message_id":42}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
            req_text
        });

        let cfg = WeixinConfig::builder()
            .token("t")
            .base_url(format!("http://{addr}/"))
            .route_tag(10086)
            .build()
            .unwrap();
        let api = HttpApiClient::new(&cfg);
        let req = build_text_message("u1", "hi", None, None, api.base_info());
        let srv_id = api.send_message(&req).await.unwrap();
        assert_eq!(srv_id.as_deref(), Some("42"));

        let captured = server.await.unwrap();
        assert!(captured.contains("POST /ilink/bot/sendmessage?_cradle_hostname=g10086 HTTP/1.1"));
        assert!(captured.to_ascii_lowercase().contains("skroutetag: 10086"));
    }
}
