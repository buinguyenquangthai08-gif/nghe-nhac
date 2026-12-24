use thiserror::Error;

/// Unified error type exposed to Kotlin via UniFFI.
#[derive(Debug, Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum OmniError {
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),

    #[error("Unsupported platform for URL: {0}")]
    UnsupportedPlatform(String),

    #[error("Network request failed: {0}")]
    Network(String),

    #[error("Extraction failed: {0}")]
    Extraction(String),

    #[error("Stream URL expired or unavailable (HTTP {status}): {detail}")]
    StreamUnavailable { status: u16, detail: String },

    #[error("Storage error: {0}")]
    Storage(String),

    #[error("Playlist not found: {0}")]
    NotFound(String),

    #[error("Runtime initialization error: {0}")]
    Runtime(String),

    #[error("Rate limited by upstream platform: {0}")]
    RateLimited(String),
}

impl From<rusqlite::Error> for OmniError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

impl From<reqwest::Error> for OmniError {
    fn from(err: reqwest::Error) -> Self {
        if let Some(status) = err.status() {
            let code = status.as_u16();
            if code == 403 || code == 410 {
                return Self::StreamUnavailable {
                    status: code,
                    detail: err.to_string(),
                };
            }
        }
        Self::Network(err.to_string())
    }
}

impl From<url::ParseError> for OmniError {
    fn from(err: url::ParseError) -> Self {
        Self::InvalidUrl(err.to_string())
    }
}

impl From<serde_json::Error> for OmniError {
    fn from(err: serde_json::Error) -> Self {
        Self::Extraction(format!("JSON parse error: {err}"))
    }
}
