pub mod error;
pub mod extractors;
pub mod http;
pub mod matcher;
pub mod models;
pub mod storage;

use std::path::PathBuf;
use std::sync::Arc;

use tokio::runtime::Runtime;

use crate::error::OmniError;
use crate::extractors::{detect_platform_from_url, is_likely_playlist_url, ExtractorRegistry};
use crate::http::HttpClient;
use crate::models::{
    EngineInfo, ImportResult, Platform, PlaylistSummary, ResolvedStream, Track, UnifiedPlaylist,
};
use crate::storage::Storage;

uniffi::setup_scaffolding!();

/// Refresh cached stream URLs when fewer than 2 minutes remain before expiry.
const STREAM_CACHE_SAFETY_BUFFER_SECS: i64 = 120;

/// Main UniFFI entry point owned as a singleton inside the Android shell.
#[derive(uniffi::Object)]
pub struct OmniEngine {
    runtime: Runtime,
    http: HttpClient,
    storage: Arc<Storage>,
    extractors: ExtractorRegistry,
}

#[uniffi::export]
impl OmniEngine {
    /// Initialize the Rust core engine with a SQLite database file path.
    /// Uses a compact 2-worker Tokio runtime with 1 MB virtual thread stacks so deep
    /// YouTube/TikTok JSON parsing under `rustls` never overflows while RSS stays low.
    #[uniffi::constructor]
    pub fn new(db_path: String) -> Result<Arc<Self>, OmniError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(1024 * 1024)
            .thread_name("omni-rt")
            .enable_io()
            .enable_time()
            .build()
            .map_err(|e| OmniError::Runtime(format!("Failed to start Tokio runtime: {e}")))?;

        let http = HttpClient::new()?;
        let storage = Arc::new(Storage::open(&PathBuf::from(db_path))?);
        let extractors = ExtractorRegistry::new(http.clone(), Arc::clone(&storage));

        Ok(Arc::new(Self {
            runtime,
            http,
            storage,
            extractors,
        }))
    }

    pub fn engine_info(&self) -> Result<EngineInfo, OmniError> {
        Ok(EngineInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            tls_backend: "rustls-tls".to_string(),
            sqlite_version: self.storage.sqlite_version()?,
            supported_platforms: vec![
                Platform::YouTube,
                Platform::SoundCloud,
                Platform::Spotify,
                Platform::TikTok,
            ],
        })
    }

    pub fn detect_platform(&self, url: String) -> Result<Platform, OmniError> {
        detect_platform_from_url(&url)
    }

    pub fn is_playlist_url(&self, url: String) -> bool {
        is_likely_playlist_url(&url)
    }

    /// Parse any supported URL (single track or playlist/album/collection) without saving yet.
    pub fn import_url(&self, url: String) -> Result<ImportResult, OmniError> {
        self.runtime.block_on(self.extractors.parse_url(&url))
    }

    /// Parse a pasted URL and merge all extracted tracks into an existing or newly created playlist.
    pub fn import_and_merge(
        &self,
        url: String,
        playlist_id: Option<String>,
        new_playlist_name: Option<String>,
    ) -> Result<UnifiedPlaylist, OmniError> {
        let imported = self.runtime.block_on(self.extractors.parse_url(&url))?;
        let target_id = match playlist_id {
            Some(pid) if !pid.trim().is_empty() => pid,
            _ => {
                let name = new_playlist_name
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(imported.suggested_playlist_name);
                self.storage.create_playlist(&name)?.id
            }
        };
        self.storage
            .add_tracks_to_playlist(&target_id, &imported.tracks)?;
        self.storage.get_playlist(&target_id)
    }

    /// Resolve a playable audio stream for a stored track, using SQLite cache unless
    /// `force_refresh` is true or the signed URL is close to expiry.
    pub fn resolve_track_stream(
        &self,
        track_id: String,
        force_refresh: bool,
    ) -> Result<ResolvedStream, OmniError> {
        if !force_refresh {
            if let Some(cached) = self
                .storage
                .get_cached_stream(&track_id, STREAM_CACHE_SAFETY_BUFFER_SECS)?
            {
                return Ok(cached);
            }
        } else {
            let _ = self.storage.clear_stream_cache(&track_id);
        }

        let track = self.storage.get_track(&track_id)?;
        let stream = self
            .runtime
            .block_on(self.extractors.resolve_track(&track, force_refresh))?;
        self.storage.save_resolved_stream(&stream)?;
        Ok(stream)
    }

    /// Pre-fetch and cache the next queued track's stream URL in SQLite.
    pub fn prefetch_next_stream(&self, track_id: String) -> Result<bool, OmniError> {
        if self
            .storage
            .get_cached_stream(&track_id, STREAM_CACHE_SAFETY_BUFFER_SECS)?
            .is_some()
        {
            return Ok(true);
        }
        let track = self.storage.get_track(&track_id)?;
        match self
            .runtime
            .block_on(self.extractors.resolve_track(&track, false))
        {
            Ok(stream) => {
                self.storage.save_resolved_stream(&stream)?;
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }

    /// Direct URL stream resolver (useful for previews and diagnostics).
    pub fn resolve_url_stream(&self, url: String) -> Result<ResolvedStream, OmniError> {
        self.runtime
            .block_on(self.extractors.resolve_url_stream("preview", &url))
    }

    pub fn create_playlist(&self, name: String) -> Result<PlaylistSummary, OmniError> {
        self.storage.create_playlist(&name)
    }

    pub fn list_playlists(&self) -> Result<Vec<PlaylistSummary>, OmniError> {
        self.storage.list_playlists()
    }

    pub fn get_playlist(&self, playlist_id: String) -> Result<UnifiedPlaylist, OmniError> {
        self.storage.get_playlist(&playlist_id)
    }

    pub fn rename_playlist(&self, playlist_id: String, new_name: String) -> Result<(), OmniError> {
        self.storage.rename_playlist(&playlist_id, &new_name)
    }

    pub fn delete_playlist(&self, playlist_id: String) -> Result<(), OmniError> {
        self.storage.delete_playlist(&playlist_id)
    }

    pub fn add_tracks_to_playlist(
        &self,
        playlist_id: String,
        tracks: Vec<Track>,
    ) -> Result<i32, OmniError> {
        self.storage.add_tracks_to_playlist(&playlist_id, &tracks)
    }

    pub fn remove_track_from_playlist(
        &self,
        playlist_id: String,
        track_id: String,
    ) -> Result<(), OmniError> {
        self.storage
            .remove_track_from_playlist(&playlist_id, &track_id)
    }

    pub fn reorder_playlist_tracks(
        &self,
        playlist_id: String,
        ordered_track_ids: Vec<String>,
    ) -> Result<(), OmniError> {
        self.storage
            .reorder_playlist_tracks(&playlist_id, &ordered_track_ids)
    }

    pub fn invalidate_track_stream(&self, track_id: String) -> Result<(), OmniError> {
        self.storage.clear_stream_cache(&track_id)
    }
}

impl OmniEngine {
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    pub fn storage(&self) -> &Arc<Storage> {
        &self.storage
    }

    pub fn extractors(&self) -> &ExtractorRegistry {
        &self.extractors
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::now_unix_secs;
    use crate::matcher::pick_best_candidate;
    use crate::models::{HttpHeader, SearchCandidate, StreamFormat};

    #[test]
    fn sqlite_unified_playlist_mixes_all_platforms() {
        let storage = Storage::open_in_memory().unwrap();
        let pl = storage.create_playlist("Mixed Vibes").unwrap();

        let tracks = vec![
            Track {
                id: "t1".into(),
                source_platform: Platform::YouTube,
                source_url: "https://www.youtube.com/watch?v=yt1".into(),
                title: "Track YT".into(),
                artist: "Artist A".into(),
                duration_ms: 180_000,
                thumbnail_url: None,
                cached_stream_url: None,
                stream_expires_at: None,
                resolved_platform: None,
                resolved_source_url: None,
                is_preview: false,
            },
            Track {
                id: "t2".into(),
                source_platform: Platform::SoundCloud,
                source_url: "https://soundcloud.com/a/sc1".into(),
                title: "Track SC".into(),
                artist: "Artist B".into(),
                duration_ms: 200_000,
                thumbnail_url: None,
                cached_stream_url: None,
                stream_expires_at: None,
                resolved_platform: None,
                resolved_source_url: None,
                is_preview: false,
            },
            Track {
                id: "t3".into(),
                source_platform: Platform::Spotify,
                source_url: "https://open.spotify.com/track/sp1".into(),
                title: "Track SP".into(),
                artist: "Artist C".into(),
                duration_ms: 195_000,
                thumbnail_url: None,
                cached_stream_url: None,
                stream_expires_at: None,
                resolved_platform: None,
                resolved_source_url: None,
                is_preview: false,
            },
            Track {
                id: "t4".into(),
                source_platform: Platform::TikTok,
                source_url: "https://www.tiktok.com/@u/video/123".into(),
                title: "Track TT".into(),
                artist: "Artist D".into(),
                duration_ms: 32_000,
                thumbnail_url: None,
                cached_stream_url: None,
                stream_expires_at: None,
                resolved_platform: None,
                resolved_source_url: None,
                is_preview: false,
            },
        ];

        assert_eq!(storage.add_tracks_to_playlist(&pl.id, &tracks).unwrap(), 4);
        let loaded = storage.get_playlist(&pl.id).unwrap();
        assert_eq!(loaded.tracks.len(), 4);
        assert_eq!(loaded.tracks[0].source_platform, Platform::YouTube);
        assert_eq!(loaded.tracks[3].source_platform, Platform::TikTok);

        let rev: Vec<String> = loaded.tracks.iter().rev().map(|t| t.id.clone()).collect();
        storage.reorder_playlist_tracks(&pl.id, &rev).unwrap();
        let reordered = storage.get_playlist(&pl.id).unwrap();
        assert_eq!(reordered.tracks[0].source_platform, Platform::TikTok);
    }

    #[test]
    fn sqlite_caches_and_expires_resolved_stream_with_headers() {
        let storage = Storage::open_in_memory().unwrap();
        let track = Track {
            id: "tt_1".into(),
            source_platform: Platform::TikTok,
            source_url: "https://www.tiktok.com/@u/video/1".into(),
            title: "Clip".into(),
            artist: "Creator".into(),
            duration_ms: 15_000,
            thumbnail_url: None,
            cached_stream_url: None,
            stream_expires_at: None,
            resolved_platform: None,
            resolved_source_url: None,
            is_preview: false,
        };
        storage.upsert_track(&track).unwrap();

        let stream = ResolvedStream {
            track_id: "tt_1".into(),
            stream_url: "https://cdn.tiktok.com/audio.mp3".into(),
            format: StreamFormat::Mp3,
            mime_type: "audio/mpeg".into(),
            bitrate_kbps: 128,
            expires_at: now_unix_secs() + 600,
            headers: vec![
                HttpHeader {
                    name: "Referer".into(),
                    value: "https://www.tiktok.com/".into(),
                },
                HttpHeader {
                    name: "Cookie".into(),
                    value: "tt_chain_token=abc123".into(),
                },
            ],
            resolved_platform: Platform::TikTok,
            resolved_source_url: track.source_url.clone(),
            is_preview: false,
            warning: None,
        };
        storage.save_resolved_stream(&stream).unwrap();

        let cached = storage
            .get_cached_stream("tt_1", 120)
            .unwrap()
            .expect("should hit cache");
        assert_eq!(cached.headers.len(), 2);
        assert_eq!(cached.format, StreamFormat::Mp3);
        assert!(storage.get_cached_stream("tt_1", 700).unwrap().is_none());
    }

    #[test]
    fn matcher_prefers_exact_duration_and_avoids_covers() {
        let candidates = vec![
            SearchCandidate {
                platform: Platform::YouTube,
                source_url: "https://youtube.com/watch?v=cover".into(),
                title: "Blinding Lights (Acoustic Cover)".into(),
                artist: "Random Singer".into(),
                duration_ms: 201_000,
                thumbnail_url: None,
            },
            SearchCandidate {
                platform: Platform::YouTube,
                source_url: "https://youtube.com/watch?v=exact".into(),
                title: "Blinding Lights (Official Audio)".into(),
                artist: "The Weeknd - Topic".into(),
                duration_ms: 200_500,
                thumbnail_url: None,
            },
        ];

        let best = pick_best_candidate("Blinding Lights", "The Weeknd", 200_000, &candidates)
            .expect("should pick exact match");
        assert_eq!(best.source_url, "https://youtube.com/watch?v=exact");
    }

    #[test]
    fn matcher_allows_remix_when_target_title_is_remix() {
        let candidates = vec![
            SearchCandidate {
                platform: Platform::YouTube,
                source_url: "https://youtube.com/watch?v=orig".into(),
                title: "Song Title".into(),
                artist: "Main Artist".into(),
                duration_ms: 190_000,
                thumbnail_url: None,
            },
            SearchCandidate {
                platform: Platform::YouTube,
                source_url: "https://youtube.com/watch?v=rmx".into(),
                title: "Song Title (Remix)".into(),
                artist: "Main Artist".into(),
                duration_ms: 200_000,
                thumbnail_url: None,
            },
        ];
        let best = pick_best_candidate("Song Title (Remix)", "Main Artist", 200_000, &candidates)
            .expect("should pick remix");
        assert_eq!(best.source_url, "https://youtube.com/watch?v=rmx");
    }

    #[test]
    fn matcher_rejects_unrelated_title_with_same_duration() {
        let candidates = vec![SearchCandidate {
            platform: Platform::SoundCloud,
            source_url: "https://soundcloud.com/random/unrelated".into(),
            title: "Completely Different Beat".into(),
            artist: "Random DJ".into(),
            duration_ms: 200_000,
            thumbnail_url: None,
        }];
        assert!(pick_best_candidate("Blinding Lights", "The Weeknd", 200_040, &candidates).is_none());
    }
}
