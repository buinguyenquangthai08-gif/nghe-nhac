pub mod soundcloud;
pub mod spotify;
pub mod tiktok;
pub mod youtube;

use std::future::Future;
use std::sync::Arc;

use url::Url;

use crate::error::OmniError;
use crate::http::HttpClient;
use crate::models::{ImportResult, Platform, ResolvedStream, SearchCandidate, Track};
use crate::storage::Storage;

use self::soundcloud::SoundCloudAdapter;
use self::spotify::SpotifyAdapter;
use self::tiktok::TikTokAdapter;
use self::youtube::YouTubeAdapter;

/// Common trait implemented by all 4 platform extractors (YouTube, SoundCloud, TikTok, Spotify).
pub trait PlatformAdapter: Send + Sync {
    fn platform(&self) -> Platform;

    fn matches_url(&self, url: &str) -> bool;

    fn parse_url(
        &self,
        url: &str,
    ) -> impl Future<Output = Result<ImportResult, OmniError>> + Send;

    fn resolve_stream(
        &self,
        track_id: &str,
        source_url: &str,
    ) -> impl Future<Output = Result<ResolvedStream, OmniError>> + Send;

    fn search_audio(
        &self,
        _query: &str,
        _limit: usize,
    ) -> impl Future<Output = Result<Vec<SearchCandidate>, OmniError>> + Send {
        async { Ok(Vec::new()) }
    }
}

/// Unified registry owning all 4 platform adapters with zero duplicated HTTP/storage clients.
#[derive(Clone)]
pub struct ExtractorRegistry {
    youtube: Arc<YouTubeAdapter>,
    soundcloud: Arc<SoundCloudAdapter>,
    tiktok: Arc<TikTokAdapter>,
    spotify: Arc<SpotifyAdapter>,
}

impl ExtractorRegistry {
    pub fn new(http: HttpClient, storage: Arc<Storage>) -> Self {
        let youtube = Arc::new(YouTubeAdapter::new(http.clone()));
        let soundcloud = Arc::new(SoundCloudAdapter::new(http.clone(), Arc::clone(&storage)));
        let tiktok = Arc::new(TikTokAdapter::new(http.clone()));
        let spotify = Arc::new(SpotifyAdapter::new(
            http,
            Arc::clone(&youtube),
            Arc::clone(&soundcloud),
        ));
        Self {
            youtube,
            soundcloud,
            tiktok,
            spotify,
        }
    }

    pub fn youtube(&self) -> &Arc<YouTubeAdapter> {
        &self.youtube
    }

    pub fn soundcloud(&self) -> &Arc<SoundCloudAdapter> {
        &self.soundcloud
    }

    pub fn tiktok(&self) -> &Arc<TikTokAdapter> {
        &self.tiktok
    }

    pub fn spotify(&self) -> &Arc<SpotifyAdapter> {
        &self.spotify
    }

    pub async fn parse_url(&self, raw_url: &str) -> Result<ImportResult, OmniError> {
        let platform = detect_platform_from_url(raw_url)?;
        match platform {
            Platform::YouTube => self.youtube.parse_url(raw_url).await,
            Platform::SoundCloud => self.soundcloud.parse_url(raw_url).await,
            Platform::TikTok => self.tiktok.parse_url(raw_url).await,
            Platform::Spotify => self.spotify.parse_url(raw_url).await,
        }
    }

    pub async fn resolve_url_stream(
        &self,
        track_id: &str,
        raw_url: &str,
    ) -> Result<ResolvedStream, OmniError> {
        let platform = detect_platform_from_url(raw_url)?;
        match platform {
            Platform::YouTube => self.youtube.resolve_stream(track_id, raw_url).await,
            Platform::SoundCloud => self.soundcloud.resolve_stream(track_id, raw_url).await,
            Platform::TikTok => self.tiktok.resolve_stream(track_id, raw_url).await,
            Platform::Spotify => self.spotify.resolve_stream(track_id, raw_url).await,
        }
    }

    /// Resolve a persisted track, reusing previously matched YT/SC sources for Spotify
    /// and transparently falling back to re-search if the matched source became unavailable.
    pub async fn resolve_track(&self, track: &Track, skip_cached_bridge: bool) -> Result<ResolvedStream, OmniError> {
        match track.source_platform {
            Platform::YouTube => self.youtube.resolve_stream(&track.id, &track.source_url).await,
            Platform::SoundCloud => {
                self.soundcloud
                    .resolve_stream(&track.id, &track.source_url)
                    .await
            }
            Platform::TikTok => self.tiktok.resolve_stream(&track.id, &track.source_url).await,
            Platform::Spotify => {
                if !skip_cached_bridge {
                    if let (Some(plat), Some(ref resolved_url)) =
                        (track.resolved_platform, &track.resolved_source_url)
                    {
                        let attempt = match plat {
                            Platform::YouTube => {
                                self.youtube.resolve_stream(&track.id, resolved_url).await
                            }
                            Platform::SoundCloud => {
                                self.soundcloud.resolve_stream(&track.id, resolved_url).await
                            }
                            _ => Err(OmniError::UnsupportedPlatform(plat.as_str().into())),
                        };
                        if attempt.is_ok() {
                            return attempt;
                        }
                    }
                }
                self.spotify
                    .resolve_from_metadata(&track.id, &track.title, &track.artist, track.duration_ms)
                    .await
            }
        }
    }
}

/// Auto-detect which of the 4 supported platforms owns a pasted URL.
pub fn detect_platform_from_url(raw_url: &str) -> Result<Platform, OmniError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(OmniError::InvalidUrl("URL is empty".into()));
    }
    let parsed = Url::parse(trimmed)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| OmniError::InvalidUrl("URL is missing host".into()))?
        .to_ascii_lowercase();

    if host == "youtu.be"
        || host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube-nocookie.com")
    {
        return Ok(Platform::YouTube);
    }

    if host == "soundcloud.com"
        || host.ends_with(".soundcloud.com")
        || host == "on.soundcloud.com"
        || host == "snd.click"
    {
        return Ok(Platform::SoundCloud);
    }

    if host == "open.spotify.com"
        || host == "spotify.link"
        || host == "play.spotify.com"
    {
        return Ok(Platform::Spotify);
    }

    if host == "tiktok.com"
        || host.ends_with(".tiktok.com")
        || host == "vt.tiktok.com"
        || host == "vm.tiktok.com"
    {
        return Ok(Platform::TikTok);
    }

    Err(OmniError::UnsupportedPlatform(trimmed.to_string()))
}

/// Heuristic check whether a URL points to a playlist/album/collection vs a single track.
pub fn is_likely_playlist_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();

    if host.contains("youtube") {
        let has_list = parsed.query_pairs().any(|(k, _)| k == "list");
        return path.starts_with("/playlist") || (has_list && !path.starts_with("/watch"));
    }
    if host.contains("soundcloud") {
        return path.contains("/sets/");
    }
    if host.contains("spotify") {
        return path.contains("/playlist/") || path.contains("/album/");
    }
    if host.contains("tiktok") {
        return path.contains("/collection/") || path.contains("/playlist/");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_four_platforms() {
        assert_eq!(
            detect_platform_from_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ").unwrap(),
            Platform::YouTube
        );
        assert_eq!(
            detect_platform_from_url("https://music.youtube.com/playlist?list=PL123").unwrap(),
            Platform::YouTube
        );
        assert_eq!(
            detect_platform_from_url("https://youtu.be/dQw4w9WgXcQ").unwrap(),
            Platform::YouTube
        );
        assert_eq!(
            detect_platform_from_url("https://soundcloud.com/artist/track").unwrap(),
            Platform::SoundCloud
        );
        assert_eq!(
            detect_platform_from_url("https://on.soundcloud.com/abcde").unwrap(),
            Platform::SoundCloud
        );
        assert_eq!(
            detect_platform_from_url("https://open.spotify.com/track/12345").unwrap(),
            Platform::Spotify
        );
        assert_eq!(
            detect_platform_from_url("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M").unwrap(),
            Platform::Spotify
        );
        assert_eq!(
            detect_platform_from_url("https://vt.tiktok.com/ZSY12345/").unwrap(),
            Platform::TikTok
        );
        assert_eq!(
            detect_platform_from_url("https://www.tiktok.com/music/Original-Sound-12345").unwrap(),
            Platform::TikTok
        );
    }

    #[test]
    fn rejects_unknown_hosts() {
        assert!(matches!(
            detect_platform_from_url("https://example.com/song"),
            Err(OmniError::UnsupportedPlatform(_))
        ));
        assert!(matches!(
            detect_platform_from_url("not-a-url"),
            Err(OmniError::InvalidUrl(_))
        ));
    }

    #[test]
    fn distinguishes_playlist_urls() {
        assert!(is_likely_playlist_url("https://www.youtube.com/playlist?list=PL123"));
        assert!(!is_likely_playlist_url("https://www.youtube.com/watch?v=abc"));
        assert!(is_likely_playlist_url("https://soundcloud.com/user/sets/chill"));
        assert!(is_likely_playlist_url("https://open.spotify.com/album/123"));
        assert!(is_likely_playlist_url("https://www.tiktok.com/@user/collection/Mix-123"));
    }
}
