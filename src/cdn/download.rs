//! CDN download and decryption, with inactivity (stall) and optional total timeouts.

use std::time::Duration;

use crate::cdn::aes_ecb;
use crate::cdn::cdn_upload::build_cdn_download_url;
use crate::error::{Error, Result};
use crate::types::{CdnMedia, DEFAULT_MEDIA_DOWNLOAD_IDLE_TIMEOUT_MS};
use crate::util::net_error;

/// Timeout policy for a single CDN media download.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DownloadOptions {
    /// Optional total deadline covering response headers and body (`None` = unlimited).
    pub total_timeout: Option<Duration>,
    /// Maximum inactivity time waiting for headers or the next non-empty body chunk.
    pub idle_timeout: Duration,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            total_timeout: None,
            idle_timeout: Duration::from_millis(DEFAULT_MEDIA_DOWNLOAD_IDLE_TIMEOUT_MS),
        }
    }
}

impl DownloadOptions {
    /// Create default download options (`idle_timeout = 30s`, `total_timeout = None`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Set an optional total deadline (`Duration::ZERO` disables the total deadline).
    #[must_use]
    pub fn with_total_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.total_timeout = timeout.filter(|d| !d.is_zero());
        self
    }

    /// Set the per-step inactivity (stall) timeout.
    #[must_use]
    pub fn with_idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = timeout;
        self
    }
}

/// Resolve the download URL for a CDN media reference.
/// Prefers `full_url`, falls back to constructing from `encrypt_query_param`.
pub fn resolve_cdn_download_url(cdn_base_url: &str, media: &CdnMedia) -> Option<String> {
    if let Some(full) = &media.full_url {
        let trimmed = full.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    media
        .encrypt_query_param
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(|p| build_cdn_download_url(cdn_base_url, p))
}

async fn stream_body_with_idle_timeout(
    mut res: reqwest::Response,
    url: &str,
    idle_timeout: Duration,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let next_chunk = tokio::time::timeout(idle_timeout, res.chunk()).await;
        match next_chunk {
            Ok(Ok(Some(chunk))) => {
                if !chunk.is_empty() {
                    out.extend_from_slice(&chunk);
                }
            }
            Ok(Ok(None)) => return Ok(out),
            Ok(Err(e)) => {
                log_download_failure(url, "body", &Error::Http(e));
                return Err(Error::CdnUpload(
                    "CDN download body transfer failure".into(),
                ));
            }
            Err(_) => {
                let err = Error::Timeout("CDN download stalled waiting for data".into());
                log_download_failure(url, "stall", &err);
                return Err(err);
            }
        }
    }
}

async fn fetch_bytes_inner(url: &str, idle_timeout: Duration) -> Result<Vec<u8>> {
    if idle_timeout.is_zero() {
        return Err(Error::Config(
            "CDN download idle_timeout must be greater than zero".into(),
        ));
    }
    let client = reqwest::Client::new();
    let res = match tokio::time::timeout(idle_timeout, client.get(url).send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            log_download_failure(url, "request", &Error::Http(e));
            return Err(Error::CdnUpload("CDN download transport failure".into()));
        }
        Err(_) => {
            let err = Error::Timeout("CDN download stalled waiting for headers".into());
            log_download_failure(url, "headers", &err);
            return Err(err);
        }
    };

    if !res.status().is_success() {
        let status = res.status();
        let body_bytes = stream_body_with_idle_timeout(res, url, idle_timeout)
            .await
            .unwrap_or_default();
        let body = String::from_utf8_lossy(&body_bytes);
        return Err(Error::CdnUpload(format!("CDN download {status}: {body}")));
    }

    stream_body_with_idle_timeout(res, url, idle_timeout).await
}

/// Download raw bytes from a URL with progress-aware inactivity and optional total deadline.
///
/// Transport failures are logged with a redacted URL and a failure category; the
/// raw error text is never logged, since it can carry the full CDN URL including
/// its query string (standards §1.3).
async fn fetch_bytes_with_options(url: &str, options: DownloadOptions) -> Result<Vec<u8>> {
    if let Some(total) = options.total_timeout.filter(|d| !d.is_zero()) {
        if let Ok(res) =
            tokio::time::timeout(total, fetch_bytes_inner(url, options.idle_timeout)).await
        {
            res
        } else {
            let err = Error::Timeout("CDN download exceeded total timeout".into());
            log_download_failure(url, "total_timeout", &err);
            Err(err)
        }
    } else {
        fetch_bytes_inner(url, options.idle_timeout).await
    }
}

fn log_download_failure(url: &str, stage: &str, err: &Error) {
    let kind = net_error::classify(err);
    tracing::error!(
        stage,
        url = crate::util::redact::redact_url(url),
        kind = kind.as_str(),
        description = kind.description(),
        "CDN download transport failure"
    );
}

/// Download and AES-128-ECB decrypt a CDN media file using default timeout options.
///
/// `aes_key_base64` is the `CdnMedia.aes_key` field (see [`aes_ecb::parse_aes_key`] for formats).
pub async fn download_and_decrypt(
    cdn_base_url: &str,
    media: &CdnMedia,
    aes_key_base64: &str,
) -> Result<Vec<u8>> {
    download_and_decrypt_with_options(
        cdn_base_url,
        media,
        aes_key_base64,
        DownloadOptions::default(),
    )
    .await
}

/// Download and AES-128-ECB decrypt a CDN media file with explicit timeout options.
pub async fn download_and_decrypt_with_options(
    cdn_base_url: &str,
    media: &CdnMedia,
    aes_key_base64: &str,
    options: DownloadOptions,
) -> Result<Vec<u8>> {
    let key = aes_ecb::parse_aes_key(aes_key_base64)?;
    let url = resolve_cdn_download_url(cdn_base_url, media)
        .ok_or_else(|| Error::CdnUpload("no download URL available".into()))?;
    tracing::debug!(url = %crate::util::redact::redact_url(&url), "CDN download+decrypt");
    let encrypted = fetch_bytes_with_options(&url, options).await?;
    aes_ecb::decrypt(&encrypted, &key)
}

/// Download plain (unencrypted) bytes from the CDN using default timeout options.
pub async fn download_plain(cdn_base_url: &str, media: &CdnMedia) -> Result<Vec<u8>> {
    download_plain_with_options(cdn_base_url, media, DownloadOptions::default()).await
}

/// Download plain (unencrypted) bytes from the CDN with explicit timeout options.
pub async fn download_plain_with_options(
    cdn_base_url: &str,
    media: &CdnMedia,
    options: DownloadOptions,
) -> Result<Vec<u8>> {
    let url = resolve_cdn_download_url(cdn_base_url, media)
        .ok_or_else(|| Error::CdnUpload("no download URL available".into()))?;
    tracing::debug!(url = %crate::util::redact::redact_url(&url), "CDN download plain");
    fetch_bytes_with_options(&url, options).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn download_aborts_when_body_stalls_beyond_idle_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\npart")
                .await;
            let _ = sock.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let media = CdnMedia {
            full_url: Some(format!("http://{addr}/file")),
            ..Default::default()
        };
        let opts = DownloadOptions::new().with_idle_timeout(Duration::from_millis(60));
        let err = download_plain_with_options("https://cdn.invalid", &media, opts)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Timeout(_)));
    }

    #[tokio::test]
    async fn download_succeeds_past_idle_window_while_making_progress() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n")
                .await;
            for chunk in [b"aaaa", b"bbbb", b"cccc"] {
                tokio::time::sleep(Duration::from_millis(40)).await;
                let _ = sock.write_all(chunk).await;
                let _ = sock.flush().await;
            }
        });

        let media = CdnMedia {
            full_url: Some(format!("http://{addr}/file")),
            ..Default::default()
        };
        // Total transfer ~120ms > idle_timeout 90ms, yet no single gap exceeds 90ms.
        let opts = DownloadOptions::new().with_idle_timeout(Duration::from_millis(90));
        let bytes = download_plain_with_options("https://cdn.invalid", &media, opts)
            .await
            .unwrap();
        assert_eq!(bytes, b"aaaabbbbcccc");
    }

    #[tokio::test]
    async fn download_enforces_optional_total_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n")
                .await;
            for chunk in [b"aaaa", b"bbbb", b"cccc", b"dddd"] {
                tokio::time::sleep(Duration::from_millis(35)).await;
                let _ = sock.write_all(chunk).await;
                let _ = sock.flush().await;
            }
        });

        let media = CdnMedia {
            full_url: Some(format!("http://{addr}/file")),
            ..Default::default()
        };
        let opts = DownloadOptions::new()
            .with_idle_timeout(Duration::from_millis(100))
            .with_total_timeout(Some(Duration::from_millis(80)));
        let err = download_plain_with_options("https://cdn.invalid", &media, opts)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Timeout(_)));
    }
}
