use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT_LANGUAGE, SET_COOKIE, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Client, Response};
use serde_json::Value;
use url::Url;

use crate::error::OmniError;

pub const DEFAULT_DESKTOP_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub const DEFAULT_MOBILE_UA: &str =
    "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Extract a query parameter value from a URL string without panicking.
pub fn extract_query_param(raw_url: &str, key: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

/// Parse all `Set-Cookie` response headers into a single `Cookie: k=v; ...` header string.
pub fn merge_set_cookies(headers: &HeaderMap, existing_cookie: Option<&str>) -> String {
    let mut jar: BTreeMap<String, String> = BTreeMap::new();

    if let Some(existing) = existing_cookie {
        for pair in existing.split(';') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if !k.is_empty() && !v.is_empty() {
                    jar.insert(k.to_string(), v.to_string());
                }
            }
        }
    }

    for value in headers.get_all(SET_COOKIE).iter() {
        if let Ok(raw) = value.to_str() {
            if let Some(first_segment) = raw.split(';').next() {
                if let Some((k, v)) = first_segment.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    if !k.is_empty() && !v.is_empty() {
                        jar.insert(k.to_string(), v.to_string());
                    }
                }
            }
        }
    }

    jar.into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Shared lightweight HTTP client backed by pure-Rust `rustls-tls`.
/// Designed for low connection-pool memory overhead on Android.
#[derive(Clone)]
pub struct HttpClient {
    client: Client,
}

pub struct HtmlResponse {
    pub final_url: String,
    pub body: String,
    pub cookie_header: String,
}

impl HttpClient {
    pub fn new() -> Result<Self, OmniError> {
        let mut default_headers = HeaderMap::new();
        default_headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_DESKTOP_UA));
        default_headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));

        let client = Client::builder()
            .default_headers(default_headers)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(Duration::from_secs(45))
            .redirect(Policy::limited(10))
            .build()
            .map_err(|e| OmniError::Network(format!("Failed to build HTTP client: {e}")))?;

        Ok(Self { client })
    }

    pub fn raw(&self) -> &Client {
        &self.client
    }

    /// Execute a GET request with exponential backoff on transient failures (429 / 5xx / timeout).
    pub async fn get_with_retry(
        &self,
        url: &str,
        extra_headers: &[(&str, &str)],
        max_attempts: u32,
    ) -> Result<Response, OmniError> {
        let attempts = max_attempts.max(1);
        let mut last_err = None;

        for attempt in 0..attempts {
            let mut req = self.client.get(url);
            req = apply_headers(req, extra_headers);

            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp);
                    }
                    let code = status.as_u16();
                    if (code == 429 || status.is_server_error()) && attempt + 1 < attempts {
                        last_err = Some(if code == 429 {
                            OmniError::RateLimited(format!("HTTP 429 for {url}"))
                        } else {
                            OmniError::Network(format!("HTTP {code} for {url}"))
                        });
                    } else if code == 401 || code == 403 || code == 410 {
                        return Err(OmniError::StreamUnavailable {
                            status: code,
                            detail: format!("GET {url} rejected"),
                        });
                    } else if code == 429 {
                        return Err(OmniError::RateLimited(format!("HTTP 429 for {url}")));
                    } else {
                        return Err(OmniError::Network(format!("HTTP {code} for {url}")));
                    }
                }
                Err(err) => {
                    if (err.is_timeout() || err.is_connect() || err.is_request())
                        && attempt + 1 < attempts
                    {
                        last_err = Some(OmniError::Network(err.to_string()));
                    } else {
                        return Err(err.into());
                    }
                }
            }

            let delay_ms = 250u64.saturating_mul(1u64 << attempt.min(4));
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }

        Err(last_err.unwrap_or_else(|| OmniError::Network(format!("Request failed for {url}"))))
    }

    /// Fetch HTML/text page while capturing final redirected URL and `Set-Cookie` headers.
    pub async fn get_html_with_cookies(
        &self,
        url: &str,
        extra_headers: &[(&str, &str)],
        max_attempts: u32,
    ) -> Result<HtmlResponse, OmniError> {
        let resp = self.get_with_retry(url, extra_headers, max_attempts).await?;
        let final_url = resp.url().to_string();
        let existing_cookie = extra_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .map(|(_, v)| *v);
        let cookie_header = merge_set_cookies(resp.headers(), existing_cookie);
        let body = resp.text().await?;
        Ok(HtmlResponse {
            final_url,
            body,
            cookie_header,
        })
    }

    /// Execute a POST JSON request with exponential backoff on transient failures.
    pub async fn post_json_with_retry(
        &self,
        url: &str,
        payload: &Value,
        extra_headers: &[(&str, &str)],
        max_attempts: u32,
    ) -> Result<Value, OmniError> {
        let attempts = max_attempts.max(1);
        let mut last_err = None;

        for attempt in 0..attempts {
            let mut req = self.client.post(url).json(payload);
            req = apply_headers(req, extra_headers);

            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        let json: Value = resp.json().await?;
                        return Ok(json);
                    }
                    let code = status.as_u16();
                    if (code == 429 || status.is_server_error()) && attempt + 1 < attempts {
                        last_err = Some(if code == 429 {
                            OmniError::RateLimited(format!("HTTP 429 for {url}"))
                        } else {
                            OmniError::Network(format!("HTTP {code} for {url}"))
                        });
                    } else if code == 401 || code == 403 || code == 410 {
                        return Err(OmniError::StreamUnavailable {
                            status: code,
                            detail: format!("POST {url} rejected"),
                        });
                    } else if code == 429 {
                        return Err(OmniError::RateLimited(format!("HTTP 429 for {url}")));
                    } else {
                        return Err(OmniError::Network(format!("HTTP {code} for {url}")));
                    }
                }
                Err(err) => {
                    if (err.is_timeout() || err.is_connect() || err.is_request())
                        && attempt + 1 < attempts
                    {
                        last_err = Some(OmniError::Network(err.to_string()));
                    } else {
                        return Err(err.into());
                    }
                }
            }

            let delay_ms = 250u64.saturating_mul(1u64 << attempt.min(4));
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }

        Err(last_err.unwrap_or_else(|| OmniError::Network(format!("POST failed for {url}"))))
    }

    /// Follow HTTP redirects (e.g., `vt.tiktok.com` / `vm.tiktok.com` / `on.soundcloud.com`)
    /// and return `(final_url, merged_cookie_header)`.
    pub async fn resolve_final_url(&self, url: &str) -> Result<String, OmniError> {
        let resp = self.client.head(url).send().await;

        match resp {
            Ok(r) if r.status().is_success() || r.status().is_client_error() => {
                Ok(r.url().to_string())
            }
            _ => {
                // Some edge servers reject HEAD; fall back to a lightweight ranged GET.
                let get_resp = self
                    .client
                    .get(url)
                    .header("Range", "bytes=0-0")
                    .send()
                    .await?;
                Ok(get_resp.url().to_string())
            }
        }
    }
}

fn apply_headers(mut req: reqwest::RequestBuilder, extra_headers: &[(&str, &str)]) -> reqwest::RequestBuilder {
    for (k, v) in extra_headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            req = req.header(name, val);
        }
    }
    req
}
