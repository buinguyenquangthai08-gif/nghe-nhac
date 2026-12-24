use serde::{Deserialize, Serialize};

/// Supported music platforms across OmniAudio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, uniffi::Enum)]
pub enum Platform {
    YouTube,
    SoundCloud,
    Spotify,
    TikTok,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::YouTube => "youtube",
            Platform::SoundCloud => "soundcloud",
            Platform::Spotify => "spotify",
            Platform::TikTok => "tiktok",
        }
    }

    pub fn from_db_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "youtube" | "ytb" => Some(Platform::YouTube),
            "soundcloud" | "scl" => Some(Platform::SoundCloud),
            "spotify" | "sptf" => Some(Platform::Spotify),
            "tiktok" | "tt" => Some(Platform::TikTok),
            _ => None,
        }
    }

    pub fn badge(&self) -> &'static str {
        match self {
            Platform::YouTube => "YTB",
            Platform::SoundCloud => "SCL",
            Platform::Spotify => "SPTF",
            Platform::TikTok => "TT",
        }
    }
}

/// Container/codec hint forwarded to ExoPlayer (Media3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum StreamFormat {
    Opus,
    M4a,
    Mp3,
    Hls,
    Unknown,
}

impl StreamFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            StreamFormat::Opus => "opus",
            StreamFormat::M4a => "m4a",
            StreamFormat::Mp3 => "mp3",
            StreamFormat::Hls => "hls",
            StreamFormat::Unknown => "unknown",
        }
    }

    pub fn from_db_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "opus" => StreamFormat::Opus,
            "m4a" => StreamFormat::M4a,
            "mp3" => StreamFormat::Mp3,
            "hls" => StreamFormat::Hls,
            _ => StreamFormat::Unknown,
        }
    }
}

/// HTTP header key/value pair that Media3 ExoPlayer must attach to stream requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct HttpHeader {
    pub name: String,
    pub value: String,
}

/// Unified track model shared across all 4 platforms and SQLite storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct Track {
    pub id: String,
    pub source_platform: Platform,
    pub source_url: String,
    pub title: String,
    pub artist: String,
    /// Duration in milliseconds (0 if unknown before playback).
    pub duration_ms: i64,
    pub thumbnail_url: Option<String>,
    pub cached_stream_url: Option<String>,
    /// Unix timestamp in seconds when `cached_stream_url` expires.
    pub stream_expires_at: Option<i64>,
    /// Optional platform identifier of the resolved audio backend (used for Spotify bridge).
    pub resolved_platform: Option<Platform>,
    pub resolved_source_url: Option<String>,
    /// True if upstream marks this track as preview-only (e.g., SoundCloud Go+ 30s snippet).
    pub is_preview: bool,
}

/// A single playlist that can freely mix tracks from YouTube, SoundCloud, Spotify, and TikTok.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct UnifiedPlaylist {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub tracks: Vec<Track>,
}

/// Lightweight playlist summary for fast list rendering with minimal RAM usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct PlaylistSummary {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub track_count: i32,
}

/// Direct playable audio stream ready for AndroidX Media3 ExoPlayer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct ResolvedStream {
    pub track_id: String,
    pub stream_url: String,
    pub format: StreamFormat,
    pub mime_type: String,
    pub bitrate_kbps: i32,
    pub expires_at: i64,
    pub headers: Vec<HttpHeader>,
    pub resolved_platform: Platform,
    pub resolved_source_url: String,
    /// True if stream is a truncated preview (e.g., SoundCloud Go+ `snipped` 30s clip).
    pub is_preview: bool,
    /// Optional warning message displayed to the user (e.g., preview-only or fallback container).
    pub warning: Option<String>,
}

/// Metadata summary returned by the Rust engine for diagnostics and UI verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct EngineInfo {
    pub version: String,
    pub tls_backend: String,
    pub sqlite_version: String,
    pub supported_platforms: Vec<Platform>,
}

/// Normalized result of parsing a pasted link (single track or full playlist/album/collection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct ImportResult {
    pub source_platform: Platform,
    pub suggested_playlist_name: String,
    pub is_playlist: bool,
    pub tracks: Vec<Track>,
    pub warnings: Vec<String>,
}

/// Lightweight metadata extracted during search before full stream resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCandidate {
    pub platform: Platform,
    pub source_url: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: i64,
    pub thumbnail_url: Option<String>,
}
