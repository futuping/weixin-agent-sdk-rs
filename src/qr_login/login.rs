//! QR code login API — only HTTP calls, no credential persistence.

use std::fmt::Write as _;
use std::time::Duration;

use base64::Engine;

use crate::api::client::HttpApiClient;
use crate::error::{Error, Result};
use crate::types::{
    DEFAULT_ILINK_BOT_TYPE, DEFAULT_QR_POLL_TIMEOUT_MS, QrCodeResponse, QrStatusResponse,
};

/// QR login session returned by [`QrLoginApi::start`] / [`QrLoginApi::start_with_options`].
#[derive(Debug, Clone)]
pub struct QrLoginSession {
    /// QR code token string.
    pub qrcode: String,
    /// QR code image URL.
    pub qrcode_img_content: String,
    /// Optional overridden base URL for status polling (used after [`LoginStatus::ScannedButRedirect`]).
    pub poll_base_url: Option<String>,
}

impl QrLoginSession {
    /// Update the polling base URL when the server returns [`LoginStatus::ScannedButRedirect`].
    ///
    /// Empty strings are ignored so callers can pass `redirect_host` directly.
    pub fn set_redirect_host(&mut self, redirect_host: &str) {
        let trimmed = redirect_host.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return;
        }
        let url = if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            format!("{trimmed}/")
        } else {
            format!("https://{trimmed}/")
        };
        self.poll_base_url = Some(url);
    }
}

/// Options for starting a QR code login session via [`QrLoginApi::start_with_options`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct QrStartOptions {
    /// Bot type query parameter (defaults to [`DEFAULT_ILINK_BOT_TYPE`] = `"3"`).
    pub bot_type: Option<String>,
    /// Up to 10 existing local bot tokens so the server can detect duplicate binds.
    pub local_tokens: Vec<String>,
    /// When `true`, sends `bot_spam_business_data = base64({"verify_pin":1})` to force phone PIN verification.
    pub verify_pin: bool,
    /// 32-character hex ticket obtained from [`crate::RealNameAuthClient::get_auth_url`] when binding someone else's bot.
    pub bot_spam_ticket: Option<String>,
}

impl QrStartOptions {
    /// Create default QR start options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Override `bot_type` (default `"3"`).
    #[must_use]
    pub fn bot_type(mut self, bot_type: impl Into<String>) -> Self {
        self.bot_type = Some(bot_type.into());
        self
    }

    /// Provide existing local bot tokens (at most the first 10 are sent).
    #[must_use]
    pub fn local_tokens(mut self, tokens: Vec<String>) -> Self {
        self.local_tokens = tokens;
        self
    }

    /// Ask the security backend to force phone PIN verification on this bind.
    #[must_use]
    pub fn verify_pin(mut self, verify_pin: bool) -> Self {
        self.verify_pin = verify_pin;
        self
    }

    /// Attach a 32-character hex `bot_spam_ticket` from real-name authorization.
    #[must_use]
    pub fn bot_spam_ticket(mut self, ticket: impl Into<String>) -> Self {
        self.bot_spam_ticket = Some(ticket.into());
        self
    }
}

/// Encode `bot_spam_business_data` as standard base64 of UTF-8 JSON `{"verify_pin":0|1}`.
pub fn encode_bot_spam_business_data(verify_pin: bool) -> String {
    let flag = u8::from(verify_pin);
    let json = format!(r#"{{"verify_pin":{flag}}}"#);
    base64::engine::general_purpose::STANDARD.encode(json.as_bytes())
}

/// Returns `true` if a QR status string requires a phone PIN (`need_verifycode` or `confirmed_but_need_verifycode`).
pub fn status_needs_verify_code(status: &str) -> bool {
    status.contains("need_verifycode")
}

pub(crate) fn is_valid_spam_ticket(ticket: &str) -> bool {
    ticket.len() == 32 && ticket.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Login status returned by [`QrLoginApi::poll_status`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum LoginStatus {
    /// Waiting for scan.
    Wait,
    /// QR code scanned, awaiting confirmation.
    Scanned,
    /// Scanned but needs IDC redirect — call [`QrLoginSession::set_redirect_host`] before polling again.
    ScannedButRedirect {
        /// New host to redirect polling to.
        redirect_host: String,
    },
    /// Login confirmed.
    Confirmed {
        /// Bot authentication token.
        bot_token: String,
        /// Bot ID.
        ilink_bot_id: String,
        /// API base URL.
        base_url: String,
        /// User ID of the person who scanned.
        ilink_user_id: String,
    },
    /// QR code expired.
    Expired,
    /// Server requires a verification code (PIN displayed on phone).
    NeedVerifyCode,
    /// Too many wrong verification codes; QR code must be refreshed.
    VerifyCodeBlocked,
    /// Bot is already bound to this instance; no new credentials issued.
    BindedRedirect,
}

/// QR login API wrapper.
pub struct QrLoginApi<'a> {
    api: &'a HttpApiClient,
}

impl<'a> QrLoginApi<'a> {
    /// Create a new QR login API handle.
    pub(crate) fn new(api: &'a HttpApiClient) -> Self {
        Self { api }
    }

    /// Fetch a new QR code via POST. `bot_type` defaults to `"3"`.
    /// `local_tokens` sends up to 10 existing bot tokens to the server.
    pub async fn start(
        &self,
        bot_type: Option<&str>,
        local_tokens: &[String],
    ) -> Result<QrLoginSession> {
        let mut opts = QrStartOptions::new().local_tokens(local_tokens.to_vec());
        if let Some(bt) = bot_type {
            opts = opts.bot_type(bt);
        }
        self.start_with_options(&opts).await
    }

    /// Fetch a new QR code with extended bind options (`verify_pin`, `bot_spam_ticket`).
    pub async fn start_with_options(&self, opts: &QrStartOptions) -> Result<QrLoginSession> {
        let bt = opts.bot_type.as_deref().unwrap_or(DEFAULT_ILINK_BOT_TYPE);
        let endpoint = format!(
            "ilink/bot/get_bot_qrcode?bot_type={}",
            urlencoding::encode(bt)
        );
        let tokens: Vec<&str> = opts
            .local_tokens
            .iter()
            .take(10)
            .map(String::as_str)
            .collect();

        let mut payload = serde_json::Map::new();
        payload.insert("local_token_list".to_owned(), serde_json::json!(tokens));
        if opts.verify_pin {
            payload.insert(
                "bot_spam_business_data".to_owned(),
                serde_json::Value::String(encode_bot_spam_business_data(true)),
            );
        }
        if let Some(ticket) = &opts.bot_spam_ticket {
            if !is_valid_spam_ticket(ticket) {
                return Err(Error::Config(
                    "bot_spam_ticket must be a 32-character hex string".into(),
                ));
            }
            payload.insert(
                "bot_spam_ticket".to_owned(),
                serde_json::Value::String(ticket.clone()),
            );
        }

        let body = serde_json::Value::Object(payload);
        let raw = self.api.api_post(&endpoint, &body, None).await?;
        let resp: QrCodeResponse = serde_json::from_str(&raw)?;
        Ok(QrLoginSession {
            qrcode: resp.qrcode,
            qrcode_img_content: resp.qrcode_img_content,
            poll_base_url: None,
        })
    }

    /// Poll the login status for a QR session.
    ///
    /// Pass `verify_code` when the server returned [`LoginStatus::NeedVerifyCode`].
    /// When [`LoginStatus::ScannedButRedirect`] is returned, call
    /// [`QrLoginSession::set_redirect_host`] so subsequent polls target the IDC host.
    pub async fn poll_status(
        &self,
        session: &QrLoginSession,
        verify_code: Option<&str>,
    ) -> Result<LoginStatus> {
        let mut endpoint = format!(
            "ilink/bot/get_qrcode_status?qrcode={}",
            urlencoding::encode(&session.qrcode)
        );
        if let Some(code) = verify_code {
            let _ = write!(endpoint, "&verify_code={}", urlencoding::encode(code));
        }
        let raw = match self
            .api
            .api_get_with_base(
                session.poll_base_url.as_deref(),
                &endpoint,
                Duration::from_millis(DEFAULT_QR_POLL_TIMEOUT_MS),
            )
            .await
        {
            Ok(r) => r,
            Err(Error::Http(e)) if e.is_timeout() => {
                return Ok(LoginStatus::Wait);
            }
            Err(e) => return Err(e),
        };

        let resp: QrStatusResponse = serde_json::from_str(&raw)?;
        Ok(map_qr_status(resp))
    }
}

fn map_qr_status(resp: QrStatusResponse) -> LoginStatus {
    if status_needs_verify_code(&resp.status) {
        return LoginStatus::NeedVerifyCode;
    }
    match resp.status.as_str() {
        "scaned" => LoginStatus::Scanned,
        "scaned_but_redirect" => LoginStatus::ScannedButRedirect {
            redirect_host: resp.redirect_host.unwrap_or_default(),
        },
        "confirmed" => LoginStatus::Confirmed {
            bot_token: resp.bot_token.unwrap_or_default(),
            ilink_bot_id: resp.ilink_bot_id.unwrap_or_default(),
            base_url: resp.baseurl.unwrap_or_default(),
            ilink_user_id: resp.ilink_user_id.unwrap_or_default(),
        },
        "expired" => LoginStatus::Expired,
        "verify_code_blocked" => LoginStatus::VerifyCodeBlocked,
        "binded_redirect" => LoginStatus::BindedRedirect,
        _ => LoginStatus::Wait,
    }
}

/// Standalone QR login API that owns its HTTP client.
/// Use this when you need QR login before creating a full [`crate::WeixinClient`].
pub struct StandaloneQrLogin {
    api: HttpApiClient,
}

impl StandaloneQrLogin {
    /// Create from a [`crate::WeixinConfig`].
    pub fn new(config: &crate::config::WeixinConfig) -> Self {
        Self {
            api: HttpApiClient::new(config),
        }
    }

    /// Fetch a new QR code.
    pub async fn start(
        &self,
        bot_type: Option<&str>,
        local_tokens: &[String],
    ) -> Result<QrLoginSession> {
        QrLoginApi::new(&self.api)
            .start(bot_type, local_tokens)
            .await
    }

    /// Fetch a new QR code with extended bind options (`verify_pin`, `bot_spam_ticket`).
    pub async fn start_with_options(&self, opts: &QrStartOptions) -> Result<QrLoginSession> {
        QrLoginApi::new(&self.api).start_with_options(opts).await
    }

    /// Poll the login status.
    pub async fn poll_status(
        &self,
        session: &QrLoginSession,
        verify_code: Option<&str>,
    ) -> Result<LoginStatus> {
        QrLoginApi::new(&self.api)
            .poll_status(session, verify_code)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_verify_pin_matches_protocol_constant() {
        assert_eq!(
            encode_bot_spam_business_data(true),
            "eyJ2ZXJpZnlfcGluIjoxfQ=="
        );
        assert_eq!(
            encode_bot_spam_business_data(false),
            "eyJ2ZXJpZnlfcGluIjowfQ=="
        );
    }

    #[test]
    fn status_needs_verify_code_matches_all_need_verifycode_variants() {
        assert!(status_needs_verify_code("need_verifycode"));
        assert!(status_needs_verify_code("confirmed_but_need_verifycode"));
        assert!(!status_needs_verify_code("verify_code_blocked"));
        assert!(!status_needs_verify_code("confirmed"));

        let mapped = map_qr_status(QrStatusResponse {
            status: "confirmed_but_need_verifycode".into(),
            ..Default::default()
        });
        assert!(matches!(mapped, LoginStatus::NeedVerifyCode));
    }

    #[test]
    fn session_redirect_host_normalization() {
        let mut s = QrLoginSession {
            qrcode: "q".into(),
            qrcode_img_content: "u".into(),
            poll_base_url: None,
        };
        s.set_redirect_host("  ");
        assert!(s.poll_base_url.is_none());

        s.set_redirect_host("sz-ilinkai.weixin.qq.com");
        assert_eq!(
            s.poll_base_url.as_deref(),
            Some("https://sz-ilinkai.weixin.qq.com/")
        );

        s.set_redirect_host("http://127.0.0.1:8080/");
        assert_eq!(s.poll_base_url.as_deref(), Some("http://127.0.0.1:8080/"));
    }

    #[test]
    fn parse_verify_code_blocked_and_binded_redirect() {
        let resp: QrStatusResponse =
            serde_json::from_str(r#"{"status":"verify_code_blocked"}"#).unwrap();
        assert!(matches!(
            map_qr_status(resp),
            LoginStatus::VerifyCodeBlocked
        ));

        let resp2: QrStatusResponse =
            serde_json::from_str(r#"{"status":"binded_redirect"}"#).unwrap();
        assert!(matches!(map_qr_status(resp2), LoginStatus::BindedRedirect));
    }

    #[tokio::test]
    async fn start_with_options_sends_ticket_and_verify_pin_and_rejects_bad_ticket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = r#"{"qrcode":"qr-1","qrcode_img_content":"https://example.com/q"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
            req
        });

        let cfg = crate::config::WeixinConfig::builder()
            .token("")
            .base_url(format!("http://{addr}/"))
            .build()
            .unwrap();
        let qr = StandaloneQrLogin::new(&cfg);

        // Invalid ticket rejected locally before hitting network
        let bad = QrStartOptions::new().bot_spam_ticket("not-hex");
        assert!(qr.start_with_options(&bad).await.is_err());

        let valid = QrStartOptions::new()
            .verify_pin(true)
            .bot_spam_ticket("0123456789abcdef0123456789abcdef");
        let session = qr.start_with_options(&valid).await.unwrap();
        assert_eq!(session.qrcode, "qr-1");

        let captured = server.await.unwrap();
        assert!(captured.contains(r#""bot_spam_business_data":"eyJ2ZXJpZnlfcGluIjoxfQ==""#));
        assert!(captured.contains(r#""bot_spam_ticket":"0123456789abcdef0123456789abcdef""#));
    }

    #[tokio::test]
    async fn poll_status_follows_redirect_host() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = sock.read(&mut buf).await.unwrap();
            let body = r#"{"status":"confirmed","bot_token":"bt","ilink_bot_id":"bid","baseurl":"https://x","ilink_user_id":"uid"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
        });

        // Initial config points to an unreachable port; session override points to `addr`.
        let cfg = crate::config::WeixinConfig::builder()
            .token("")
            .base_url("http://127.0.0.1:1/")
            .build()
            .unwrap();
        let qr = StandaloneQrLogin::new(&cfg);
        let mut session = QrLoginSession {
            qrcode: "qr-redirect".into(),
            qrcode_img_content: "https://example.com/q".into(),
            poll_base_url: None,
        };
        session.set_redirect_host(&format!("http://{addr}"));
        let status = qr.poll_status(&session, None).await.unwrap();
        assert!(matches!(status, LoginStatus::Confirmed { .. }));
        server.await.unwrap();
    }
}
