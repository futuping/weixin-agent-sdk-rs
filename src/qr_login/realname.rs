//! Real-name authorization CGI (`weixin110.qq.com/security/acct/botrealnameverifycgi`).
//!
//! Required only when binding a bot that belongs to someone other than the
//! operator. Self-binds go straight to [`super::login::QrLoginApi::start`].

use std::fmt;
use std::time::Duration;

use crate::api::client::append_cradle_hostname;
use crate::error::{Error, Result};
use crate::qr_login::login::is_valid_spam_ticket;
use crate::types::CHANNEL_VERSION;
use crate::util::{net_error, now_ms, redact};

/// Default origin for the real-name verification CGI.
pub const ACCTWEB_DEFAULT_ORIGIN: &str = "https://weixin110.qq.com";
/// Fixed CGI path on the acctweb origin.
pub const ACCTWEB_CGI_PATH: &str = "/security/acct/botrealnameverifycgi";
/// Maximum total wait duration for real-name authorization (480s).
pub const REALNAME_AUTH_WAIT_TIMEOUT: Duration = Duration::from_secs(480);

const DEFAULT_ACCTWEB_TIMEOUT: Duration = Duration::from_secs(10);

/// Ticket and authorization QR URL returned by `step=get_auth_url`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RealNameAuthTicket {
    /// 32-character hex ticket to pass into [`super::login::QrStartOptions::bot_spam_ticket`].
    pub bot_spam_ticket: String,
    /// URL to render as the real-name authorization QR code for the operator to scan.
    pub auth_url: String,
    /// Ticket expiration timestamp in Unix seconds.
    pub expire_time_sec: u64,
}

/// Real-name authorization status returned by `step=query_auth_result`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RealNameAuthStatus {
    /// `0` — Operator has not finished authorizing yet; keep polling (~1s interval).
    Pending,
    /// `1` — Real-name authorization approved; proceed to `get_bot_qrcode` with this ticket.
    Approved,
    /// `2` — Real-name authorization rejected; stop the bind flow.
    Rejected,
    /// `3` — Ticket is invalid; fetch a fresh ticket via `get_auth_url` at most once.
    TicketInvalid,
}

/// Validate and normalize an `http://` or `https://` origin (`scheme://host[:port]`),
/// discarding any path/query component.
pub(crate) fn normalize_http_origin(raw: &str, field_name: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Config(format!("{field_name} must not be empty")));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| Error::Config(format!("{field_name} is not a valid URL")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(Error::Config(format!(
            "{field_name} must use http or https scheme"
        )));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(Error::Config(format!("{field_name} is missing a host")));
    }
    Ok(parsed.origin().ascii_serialization())
}

fn read_u64_field(value: &serde_json::Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    if let Some(s) = value.as_str() {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            return s.parse().ok();
        }
    }
    None
}

fn unwrap_data_envelope(root: &serde_json::Value) -> &serde_json::Value {
    root.get("data").filter(|v| v.is_object()).unwrap_or(root)
}

pub(crate) fn parse_ticket_response(raw: &str, now_sec: u64) -> Result<RealNameAuthTicket> {
    let root: serde_json::Value = serde_json::from_str(raw)?;
    if !root.is_object() {
        return Err(Error::Api {
            errcode: -1,
            errmsg: "get_auth_url response is not a JSON object".into(),
        });
    }
    if let Some(ret) = root.get("ret").and_then(serde_json::Value::as_i64) {
        if ret != 0 {
            return Err(Error::Api {
                errcode: i32::try_from(ret).unwrap_or(-1),
                errmsg: "get_auth_url rejected".into(),
            });
        }
    }
    if let Some(errcode) = root.get("errcode").and_then(serde_json::Value::as_i64) {
        if errcode != 0 {
            return Err(Error::Api {
                errcode: i32::try_from(errcode).unwrap_or(-1),
                errmsg: "get_auth_url rejected".into(),
            });
        }
    }

    let body = unwrap_data_envelope(&root);
    let ticket = body
        .get("bot_spam_ticket")
        .and_then(serde_json::Value::as_str)
        .filter(|t| is_valid_spam_ticket(t))
        .ok_or_else(|| Error::Api {
            errcode: -1,
            errmsg: "get_auth_url missing valid 32-hex bot_spam_ticket".into(),
        })?;
    let auth_url = body
        .get("auth_url")
        .and_then(serde_json::Value::as_str)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| Error::Api {
            errcode: -1,
            errmsg: "get_auth_url missing non-empty auth_url".into(),
        })?;
    let expire_time_sec = body
        .get("expire_time")
        .and_then(read_u64_field)
        .filter(|&exp| exp > now_sec)
        .ok_or_else(|| Error::Api {
            errcode: -1,
            errmsg: "get_auth_url expire_time missing or already expired".into(),
        })?;

    Ok(RealNameAuthTicket {
        bot_spam_ticket: ticket.to_owned(),
        auth_url: auth_url.to_owned(),
        expire_time_sec,
    })
}

pub(crate) fn parse_auth_status_response(raw: &str) -> Result<RealNameAuthStatus> {
    let root: serde_json::Value = serde_json::from_str(raw)?;
    if !root.is_object() {
        return Err(Error::Api {
            errcode: -1,
            errmsg: "query_auth_result response is not a JSON object".into(),
        });
    }
    if let Some(ret) = root.get("ret").and_then(serde_json::Value::as_i64) {
        if ret != 0 {
            return Err(Error::Api {
                errcode: i32::try_from(ret).unwrap_or(-1),
                errmsg: "query_auth_result rejected".into(),
            });
        }
    }

    let body = unwrap_data_envelope(&root);
    let status = body
        .get("auth_status")
        .and_then(read_u64_field)
        .ok_or_else(|| Error::Api {
            errcode: -1,
            errmsg: "query_auth_result missing auth_status".into(),
        })?;

    match status {
        0 => Ok(RealNameAuthStatus::Pending),
        1 => Ok(RealNameAuthStatus::Approved),
        2 => Ok(RealNameAuthStatus::Rejected),
        3 => Ok(RealNameAuthStatus::TicketInvalid),
        other => Err(Error::Api {
            errcode: -1,
            errmsg: format!("query_auth_result unrecognized auth_status={other}"),
        }),
    }
}

/// Pure protocol client for the `WeChat` security real-name verification CGI.
///
/// Only sends `Accept: application/json` (no Bot `Authorization` or `base_info`),
/// matching the upstream `botrealnameverifycgi` specification.
pub struct RealNameAuthClient {
    origin: String,
    route_tag: Option<String>,
    plugin_version: String,
    timeout: Duration,
    http: reqwest::Client,
}

impl Default for RealNameAuthClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RealNameAuthClient {
    /// Create a client targeting [`ACCTWEB_DEFAULT_ORIGIN`] (`https://weixin110.qq.com`).
    pub fn new() -> Self {
        Self {
            origin: ACCTWEB_DEFAULT_ORIGIN.to_owned(),
            route_tag: None,
            plugin_version: CHANNEL_VERSION.to_owned(),
            timeout: DEFAULT_ACCTWEB_TIMEOUT,
            http: reqwest::Client::new(),
        }
    }

    /// Override the acctweb origin (`scheme://host[:port]`); any path component is ignored.
    pub fn with_origin(mut self, origin: &str) -> Result<Self> {
        self.origin = normalize_http_origin(origin, "acctweb_origin")?;
        Ok(self)
    }

    /// Route real-name CGI requests through an HTTP(S) proxy (`scheme://host[:port]`).
    pub fn with_proxy(mut self, proxy_url: &str) -> Result<Self> {
        let normalized = normalize_http_origin(proxy_url, "acctweb_proxy")?;
        let proxy = reqwest::Proxy::all(&normalized)
            .map_err(|_| Error::Config("invalid acctweb_proxy".into()))?;
        self.http = reqwest::Client::builder()
            .proxy(proxy)
            .build()
            .map_err(Error::Http)?;
        Ok(self)
    }

    /// Attach a `route_tag` (appended as `_cradle_hostname=g<tag>`).
    #[must_use]
    pub fn with_route_tag(mut self, tag: impl fmt::Display) -> Self {
        let rendered = tag.to_string();
        let trimmed = rendered.trim();
        self.route_tag = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
        self
    }

    /// Override `plugin_version` sent to `get_auth_url` (defaults to [`CHANNEL_VERSION`]).
    #[must_use]
    pub fn with_plugin_version(mut self, version: impl Into<String>) -> Self {
        self.plugin_version = version.into();
        self
    }

    /// Override per-request timeout (defaults to 10s).
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn build_url(&self, step: &str, params: &[(&str, &str)]) -> Result<String> {
        let mut url = url::Url::parse(&format!("{}{ACCTWEB_CGI_PATH}", self.origin))
            .map_err(|_| Error::Config("invalid acctweb URL".into()))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("step", step);
            for &(k, v) in params {
                qp.append_pair(k, v);
            }
        }
        append_cradle_hostname(&mut url, self.route_tag.as_deref());
        Ok(url.into())
    }

    async fn get_raw(&self, step: &str, params: &[(&str, &str)]) -> Result<String> {
        let url = self.build_url(step, params)?;
        tracing::debug!(step, url = redact::redact_url(&url), "acctweb GET");

        let response = match self
            .http
            .get(&url)
            .timeout(self.timeout)
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let err = Error::Http(e);
                let kind = net_error::classify(&err);
                tracing::warn!(
                    step,
                    url = redact::redact_url(&url),
                    kind = kind.as_str(),
                    "acctweb GET transport failure"
                );
                return Err(err);
            }
        };

        let status = response.status();
        let raw = match response.text().await {
            Ok(t) => t,
            Err(e) => {
                let err = Error::Http(e);
                let kind = net_error::classify(&err);
                tracing::warn!(
                    step,
                    url = redact::redact_url(&url),
                    kind = kind.as_str(),
                    "acctweb body read failure"
                );
                return Err(err);
            }
        };

        if !status.is_success() {
            tracing::warn!(
                step,
                status = %status,
                body = redact::redact_body_default(&raw),
                "acctweb HTTP error"
            );
            return Err(Error::Api {
                errcode: i32::from(status.as_u16()),
                errmsg: raw,
            });
        }
        Ok(raw)
    }

    /// Fetch a `bot_spam_ticket` and real-name authorization QR URL (`step=get_auth_url`).
    pub async fn get_auth_url(&self) -> Result<RealNameAuthTicket> {
        let raw = self
            .get_raw("get_auth_url", &[("plugin_version", &self.plugin_version)])
            .await?;
        let now_sec = now_ms() / 1_000;
        parse_ticket_response(&raw, now_sec)
    }

    /// Poll real-name authorization status for a `bot_spam_ticket` (`step=query_auth_result`).
    ///
    /// Per the upstream protocol, callers polling in a loop should treat transient
    /// transport/HTTP errors on `query_auth_result` as [`RealNameAuthStatus::Pending`]
    /// until `expire_time_sec` or [`REALNAME_AUTH_WAIT_TIMEOUT`] is reached.
    pub async fn query_auth_result(&self, bot_spam_ticket: &str) -> Result<RealNameAuthStatus> {
        if !is_valid_spam_ticket(bot_spam_ticket) {
            return Err(Error::Config(
                "bot_spam_ticket must be a 32-character hex string".into(),
            ));
        }
        let raw = self
            .get_raw("query_auth_result", &[("bot_spam_ticket", bot_spam_ticket)])
            .await?;
        parse_auth_status_response(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_TICKET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn parses_top_level_and_wrapped_ticket_responses() {
        let top = format!(
            r#"{{"bot_spam_ticket":"{VALID_TICKET}","auth_url":"liteapp://auth","expire_time":1800000000}}"#
        );
        let t1 = parse_ticket_response(&top, 1_700_000_000).unwrap();
        assert_eq!(t1.bot_spam_ticket, VALID_TICKET);
        assert_eq!(t1.auth_url, "liteapp://auth");
        assert_eq!(t1.expire_time_sec, 1_800_000_000);

        let wrapped = format!(
            r#"{{"data":{{"bot_spam_ticket":"{VALID_TICKET}","auth_url":"liteapp://auth","expire_time":"1800000000"}}}}"#
        );
        let t2 = parse_ticket_response(&wrapped, 1_700_000_000).unwrap();
        assert_eq!(t1, t2);
    }

    #[test]
    fn rejects_invalid_or_expired_ticket_responses() {
        // Expired
        let expired = format!(
            r#"{{"bot_spam_ticket":"{VALID_TICKET}","auth_url":"liteapp://auth","expire_time":1700000000}}"#
        );
        assert!(parse_ticket_response(&expired, 1_700_000_000).is_err());

        // Non-zero ret
        let bad_ret = format!(
            r#"{{"ret":1,"bot_spam_ticket":"{VALID_TICKET}","auth_url":"liteapp://auth","expire_time":1800000000}}"#
        );
        assert!(parse_ticket_response(&bad_ret, 1_700_000_000).is_err());

        // Bad hex ticket
        let bad_hex =
            r#"{"bot_spam_ticket":"short","auth_url":"liteapp://auth","expire_time":1800000000}"#;
        assert!(parse_ticket_response(bad_hex, 1_700_000_000).is_err());
    }

    #[test]
    fn parses_all_auth_statuses_and_rejects_unknown() {
        assert_eq!(
            parse_auth_status_response(r#"{"auth_status":0}"#).unwrap(),
            RealNameAuthStatus::Pending
        );
        assert_eq!(
            parse_auth_status_response(r#"{"data":{"auth_status":"1"}}"#).unwrap(),
            RealNameAuthStatus::Approved
        );
        assert_eq!(
            parse_auth_status_response(r#"{"auth_status":2}"#).unwrap(),
            RealNameAuthStatus::Rejected
        );
        assert_eq!(
            parse_auth_status_response(r#"{"auth_status":3}"#).unwrap(),
            RealNameAuthStatus::TicketInvalid
        );
        assert!(parse_auth_status_response(r#"{"auth_status":9}"#).is_err());
    }

    #[test]
    fn normalize_origin_strips_path_and_rejects_non_http() {
        assert_eq!(
            normalize_http_origin("http://10.0.0.1:8088/ignored/path", "origin").unwrap(),
            "http://10.0.0.1:8088"
        );
        assert!(normalize_http_origin("ftp://example.com", "origin").is_err());
        assert!(normalize_http_origin("not-a-url", "origin").is_err());
    }

    #[tokio::test]
    async fn client_sends_expected_cgi_query_and_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = format!(
                r#"{{"bot_spam_ticket":"{VALID_TICKET}","auth_url":"liteapp://ok","expire_time":4102444800}}"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
            req
        });

        let client = RealNameAuthClient::new()
            .with_origin(&format!("http://{addr}/extra"))
            .unwrap()
            .with_route_tag(10086)
            .with_plugin_version("3.0.0-beta-1/my-host-1.0");
        let ticket = client.get_auth_url().await.unwrap();
        assert_eq!(ticket.bot_spam_ticket, VALID_TICKET);

        let captured = server.await.unwrap();
        assert!(captured.contains("GET /security/acct/botrealnameverifycgi?"));
        assert!(captured.contains("step=get_auth_url"));
        assert!(captured.contains("plugin_version=3.0.0-beta-1%2Fmy-host-1.0"));
        assert!(captured.contains("_cradle_hostname=g10086"));
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("accept: application/json")
        );
        assert!(!captured.to_ascii_lowercase().contains("authorization:"));
    }
}
