//! Protocol-level configuration for the SDK.

use std::fmt;
use std::time::Duration;

use crate::api::client::sanitize_bot_agent;
use crate::error::{Error, Result};
use crate::types::{DEFAULT_BOT_AGENT, DEFAULT_MEDIA_DOWNLOAD_IDLE_TIMEOUT_MS};

/// Default API base URL.
pub const DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com/";
/// Default CDN base URL (no trailing slash).
pub const DEFAULT_CDN_BASE_URL: &str = "https://novac2c.cdn.weixin.qq.com/c2c";
/// Default long-poll timeout.
pub const DEFAULT_LONG_POLL_TIMEOUT: Duration = Duration::from_secs(35);
/// Default API request timeout.
pub const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(15);
/// Default idle (stall) timeout for CDN media downloads.
pub const DEFAULT_DOWNLOAD_IDLE_TIMEOUT: Duration =
    Duration::from_millis(DEFAULT_MEDIA_DOWNLOAD_IDLE_TIMEOUT_MS);

/// SDK protocol configuration — no persistence paths.
#[derive(Debug, Clone)]
pub struct WeixinConfig {
    /// iLink API base URL.
    pub base_url: String,
    /// CDN base URL.
    pub cdn_base_url: String,
    /// Bot authentication token.
    pub token: String,
    /// Optional route tag (`SKRouteTag` header + `_cradle_hostname=g<tag>` query param).
    pub route_tag: Option<String>,
    /// Long-poll timeout for `getUpdates`.
    pub long_poll_timeout: Duration,
    /// Timeout for regular API calls.
    pub api_timeout: Duration,
    /// Bot agent string sent in all API requests (UA-style `Name/Version`).
    pub bot_agent: String,
    /// Whether to apply markdown filter on outbound text. Default: `true`.
    pub markdown_filter_enabled: bool,
    /// Optional total wall-clock timeout for a CDN media download (`None` = unlimited).
    pub download_timeout: Option<Duration>,
    /// Maximum inactivity (stall) duration during a CDN media download. Default: 30s.
    pub download_idle_timeout: Duration,
}

/// Builder for [`WeixinConfig`].
#[derive(Debug, Default)]
#[must_use]
pub struct WeixinConfigBuilder {
    base_url: Option<String>,
    cdn_base_url: Option<String>,
    token: Option<String>,
    route_tag: Option<String>,
    long_poll_timeout: Option<Duration>,
    api_timeout: Option<Duration>,
    bot_agent: Option<String>,
    markdown_filter_enabled: Option<bool>,
    download_timeout: Option<Duration>,
    download_idle_timeout: Option<Duration>,
}

impl WeixinConfig {
    /// Create a new builder.
    pub fn builder() -> WeixinConfigBuilder {
        WeixinConfigBuilder::default()
    }
}

impl WeixinConfigBuilder {
    /// Set the API base URL (default: `https://ilinkai.weixin.qq.com/`).
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// Set the CDN base URL.
    pub fn cdn_base_url(mut self, url: impl Into<String>) -> Self {
        self.cdn_base_url = Some(url.into());
        self
    }

    /// Set the bot token (required).
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Set the optional route tag (accepts integers like `10086` or strings like `"g10086"`).
    pub fn route_tag(mut self, tag: impl fmt::Display) -> Self {
        let rendered = tag.to_string();
        let trimmed = rendered.trim();
        self.route_tag = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
        self
    }

    /// Set the long-poll timeout.
    pub fn long_poll_timeout(mut self, d: Duration) -> Self {
        self.long_poll_timeout = Some(d);
        self
    }

    /// Set the regular API timeout.
    pub fn api_timeout(mut self, d: Duration) -> Self {
        self.api_timeout = Some(d);
        self
    }

    /// Set the bot agent string (UA-style `Name/Version`; sanitized on build).
    pub fn bot_agent(mut self, agent: impl Into<String>) -> Self {
        self.bot_agent = Some(agent.into());
        self
    }

    /// Enable or disable the outbound markdown filter (default: `true`).
    pub fn markdown_filter(mut self, enabled: bool) -> Self {
        self.markdown_filter_enabled = Some(enabled);
        self
    }

    /// Set an optional total wall-clock timeout for CDN downloads (`Duration::ZERO` = unlimited).
    pub fn download_timeout(mut self, d: Duration) -> Self {
        self.download_timeout = if d.is_zero() { None } else { Some(d) };
        self
    }

    /// Set the inactivity (stall) timeout for CDN downloads (must be > 0, default: 30s).
    pub fn download_idle_timeout(mut self, d: Duration) -> Self {
        self.download_idle_timeout = Some(d);
        self
    }

    /// Build the config. Returns an error if `token` is missing or timeouts are invalid.
    pub fn build(self) -> Result<WeixinConfig> {
        let token = self
            .token
            .ok_or_else(|| Error::Config("token is required".into()))?;
        let download_idle_timeout = self
            .download_idle_timeout
            .unwrap_or(DEFAULT_DOWNLOAD_IDLE_TIMEOUT);
        if download_idle_timeout.is_zero() {
            return Err(Error::Config(
                "download_idle_timeout must be greater than zero".into(),
            ));
        }
        let bot_agent = match self.bot_agent {
            Some(raw) => sanitize_bot_agent(&raw),
            None => DEFAULT_BOT_AGENT.to_owned(),
        };
        Ok(WeixinConfig {
            base_url: self.base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_owned()),
            cdn_base_url: self
                .cdn_base_url
                .unwrap_or_else(|| DEFAULT_CDN_BASE_URL.to_owned()),
            token,
            route_tag: self.route_tag,
            long_poll_timeout: self.long_poll_timeout.unwrap_or(DEFAULT_LONG_POLL_TIMEOUT),
            api_timeout: self.api_timeout.unwrap_or(DEFAULT_API_TIMEOUT),
            bot_agent,
            markdown_filter_enabled: self.markdown_filter_enabled.unwrap_or(true),
            download_timeout: self.download_timeout,
            download_idle_timeout,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_defaults() {
        let cfg = WeixinConfig::builder().token("tok").build().unwrap();
        assert_eq!(cfg.base_url, DEFAULT_BASE_URL);
        assert_eq!(cfg.cdn_base_url, DEFAULT_CDN_BASE_URL);
        assert_eq!(cfg.long_poll_timeout, DEFAULT_LONG_POLL_TIMEOUT);
        assert_eq!(cfg.api_timeout, DEFAULT_API_TIMEOUT);
        assert!(cfg.route_tag.is_none());
        assert_eq!(cfg.bot_agent, DEFAULT_BOT_AGENT);
        assert!(cfg.markdown_filter_enabled);
        assert!(cfg.download_timeout.is_none());
        assert_eq!(cfg.download_idle_timeout, DEFAULT_DOWNLOAD_IDLE_TIMEOUT);
    }

    #[test]
    fn missing_token_error() {
        let result = WeixinConfig::builder().build();
        assert!(result.is_err());
    }

    #[test]
    fn zero_idle_timeout_rejected() {
        let result = WeixinConfig::builder()
            .token("tok")
            .download_idle_timeout(Duration::ZERO)
            .build();
        assert!(result.is_err());
    }

    #[test]
    fn custom_values() {
        let cfg = WeixinConfig::builder()
            .token("my_token")
            .base_url("https://custom.example.com/")
            .cdn_base_url("https://cdn.example.com")
            .route_tag(42)
            .long_poll_timeout(Duration::from_secs(10))
            .api_timeout(Duration::from_secs(5))
            .bot_agent("my-bot/1.0")
            .markdown_filter(false)
            .download_timeout(Duration::from_secs(120))
            .download_idle_timeout(Duration::from_secs(45))
            .build()
            .unwrap();
        assert_eq!(cfg.token, "my_token");
        assert_eq!(cfg.base_url, "https://custom.example.com/");
        assert_eq!(cfg.cdn_base_url, "https://cdn.example.com");
        assert_eq!(cfg.route_tag.as_deref(), Some("42"));
        assert_eq!(cfg.long_poll_timeout, Duration::from_secs(10));
        assert_eq!(cfg.api_timeout, Duration::from_secs(5));
        assert_eq!(cfg.bot_agent, "my-bot/1.0");
        assert!(!cfg.markdown_filter_enabled);
        assert_eq!(cfg.download_timeout, Some(Duration::from_secs(120)));
        assert_eq!(cfg.download_idle_timeout, Duration::from_secs(45));
    }

    #[test]
    fn string_route_tag_and_zero_download_timeout() {
        let cfg = WeixinConfig::builder()
            .token("tok")
            .route_tag("g10086")
            .download_timeout(Duration::ZERO)
            .build()
            .unwrap();
        assert_eq!(cfg.route_tag.as_deref(), Some("g10086"));
        assert!(cfg.download_timeout.is_none());
    }
}
