use std::sync::Arc;

use regex_lite::Regex;
use serde_json::Value;
use url::Url;

use crate::error::OmniError;
use crate::extractors::soundcloud::SoundCloudAdapter;
use crate::extractors::youtube::YouTubeAdapter;
use crate::extractors::PlatformAdapter;
use crate::http::{HttpClient, DEFAULT_DESKTOP_UA};
use crate::matcher::score_candidate;
use crate::models::{ImportResult, Platform, ResolvedStream, SearchCandidate, Track};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotifyResource {
    Track(String),
    Album(String),
    Playlist(String),
}

impl SpotifyResource {
    pub fn embed_url(&self) -> String {
        match self {
            SpotifyResource::Track(id) => format!("https://open.spotify.com/embed/track/{id}"),
            SpotifyResource::Album(id) => format!("https://open.spotify.com/embed/album/{id}"),
            SpotifyResource::Playlist(id) => format!("https://open.spotify.com/embed/playlist/{id}"),
        }
    }

    pub fn canonical_url(&self) -> String {
        match self {
            SpotifyResource::Track(id) => format!("https://open.spotify.com/track/{id}"),
            SpotifyResource::Album(id) => format!("https://open.spotify.com/album/{id}"),
            SpotifyResource::Playlist(id) => format!("https://open.spotify.com/playlist/{id}"),
        }
    }
}

/// Spotify Metadata-to-Audio Bridge (ZERO DRM / ZERO Premium / ZERO API keys).
/// Parses public Embed `__NEXT_DATA__` (with oEmbed fallback), then resolves the
/// best-matching audio stream via YouTube Adapter (SoundCloud as fallback).
pub struct SpotifyAdapter {
    http: HttpClient,
    youtube: Arc<YouTubeAdapter>,
    soundcloud: Arc<SoundCloudAdapter>,
}

impl SpotifyAdapter {
    pub fn new(
        http: HttpClient,
        youtube: Arc<YouTubeAdapter>,
        soundcloud: Arc<SoundCloudAdapter>,
    ) -> Self {
        Self {
            http,
            youtube,
            soundcloud,
        }
    }

    pub fn parse_resource(raw_url: &str) -> Option<SpotifyResource> {
        let parsed = Url::parse(raw_url.trim()).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        if host != "open.spotify.com" && host != "play.spotify.com" {
            return None;
        }
        let segments: Vec<&str> = parsed
            .path_segments()?
            .filter(|s| !s.is_empty())
            .collect();

        // Strip optional locale prefix (/intl-vi/track/...) or /embed/ prefix.
        let filtered: Vec<&str> = segments
            .into_iter()
            .filter(|s| !s.starts_with("intl-") && *s != "embed")
            .collect();

        match filtered.as_slice() {
            ["track", id, ..] => Some(SpotifyResource::Track((*id).to_string())),
            ["album", id, ..] => Some(SpotifyResource::Album((*id).to_string())),
            ["playlist", id, ..] => Some(SpotifyResource::Playlist((*id).to_string())),
            _ => None,
        }
    }

    async fn canonicalize_url(&self, raw_url: &str) -> Result<String, OmniError> {
        let parsed = Url::parse(raw_url.trim())?;
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        if host == "spotify.link" {
            self.http.resolve_final_url(raw_url.trim()).await
        } else {
            Ok(raw_url.trim().to_string())
        }
    }

    async fn fetch_embed_next_data(&self, resource: &SpotifyResource) -> Result<Value, OmniError> {
        let headers = [
            ("User-Agent", DEFAULT_DESKTOP_UA),
            ("Accept", "text/html,application/xhtml+xml"),
            ("Referer", "https://open.spotify.com/"),
        ];
        let html = self
            .http
            .get_with_retry(&resource.embed_url(), &headers, 2)
            .await?
            .text()
            .await?;

        extract_next_data_json(&html).ok_or_else(|| {
            OmniError::Extraction(format!(
                "Could not find __NEXT_DATA__ in Spotify embed page {}",
                resource.embed_url()
            ))
        })
    }

    async fn fetch_oembed_fallback(&self, resource: &SpotifyResource) -> Result<ImportResult, OmniError> {
        let oembed_url = Url::parse_with_params(
            "https://open.spotify.com/oembed",
            &[("url", resource.canonical_url())],
        )?;
        let json: Value = self
            .http
            .get_with_retry(oembed_url.as_str(), &[("User-Agent", DEFAULT_DESKTOP_UA)], 2)
            .await?
            .json()
            .await?;

        let raw_title = json
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Spotify Track")
            .trim();
        let thumbnail_url = json
            .get("thumbnail_url")
            .and_then(Value::as_str)
            .map(str::to_string);

        let (title, artist) = if let Some((t, a)) = raw_title.split_once(" - ") {
            (t.trim().to_string(), a.trim().to_string())
        } else {
            (raw_title.to_string(), "Unknown Artist".to_string())
        };

        let id = match resource {
            SpotifyResource::Track(id)
            | SpotifyResource::Album(id)
            | SpotifyResource::Playlist(id) => format!("sp_{id}"),
        };

        let is_playlist = !matches!(resource, SpotifyResource::Track(_));
        if is_playlist {
            return Err(OmniError::Extraction(format!(
                "Spotify embed __NEXT_DATA__ unavailable for '{title}' and oEmbed cannot list playlist tracks."
            )));
        }

        Ok(ImportResult {
            source_platform: Platform::Spotify,
            suggested_playlist_name: title.clone(),
            is_playlist: false,
            tracks: vec![Track {
                id,
                source_platform: Platform::Spotify,
                source_url: resource.canonical_url(),
                title,
                artist,
                duration_ms: 0,
                thumbnail_url,
                cached_stream_url: None,
                stream_expires_at: None,
                resolved_platform: None,
                resolved_source_url: None,
                is_preview: false,
            }],
            warnings: vec!["Fetched Spotify metadata via oEmbed fallback (duration unknown).".into()],
        })
    }

    /// Resolve a Spotify track's metadata into a playable YouTube (or SoundCloud fallback) stream.
    pub async fn resolve_from_metadata(
        &self,
        track_id: &str,
        title: &str,
        artist: &str,
        duration_ms: i64,
    ) -> Result<ResolvedStream, OmniError> {
        let primary_artist = artist
            .split(',')
            .next()
            .unwrap_or(artist)
            .trim();
        let query = if primary_artist.is_empty() || primary_artist.eq_ignore_ascii_case("unknown artist") {
            title.trim().to_string()
        } else {
            format!("{primary_artist} - {}", title.trim())
        };

        let mut errors = Vec::new();

        // 1) Primary bridge: YouTube search + matcher ranking
        match self.youtube.search_audio(&query, 8).await {
            Ok(candidates) => {
                let ranked = rank_candidates(title, artist, duration_ms, candidates);
                for cand in ranked.into_iter().take(3) {
                    match self.youtube.resolve_stream(track_id, &cand.source_url).await {
                        Ok(stream) => return Ok(stream),
                        Err(err) => errors.push(format!("YT {} failed: {err}", cand.source_url)),
                    }
                }
            }
            Err(err) => errors.push(format!("YT search failed: {err}")),
        }

        // 2) Fallback bridge: SoundCloud search + matcher ranking
        match self.soundcloud.search_audio(&query, 8).await {
            Ok(candidates) => {
                let ranked = rank_candidates(title, artist, duration_ms, candidates);
                for cand in ranked.into_iter().take(2) {
                    match self.soundcloud.resolve_stream(track_id, &cand.source_url).await {
                        Ok(stream) => return Ok(stream),
                        Err(err) => errors.push(format!("SC {} failed: {err}", cand.source_url)),
                    }
                }
            }
            Err(err) => errors.push(format!("SC search failed: {err}")),
        }

        Err(OmniError::Extraction(format!(
            "No matching audio stream found for Spotify track '{title}' by '{artist}' ({})",
            errors.join(" | ")
        )))
    }
}

impl PlatformAdapter for SpotifyAdapter {
    fn platform(&self) -> Platform {
        Platform::Spotify
    }

    fn matches_url(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url.trim()) else {
            return false;
        };
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        host == "open.spotify.com" || host == "spotify.link" || host == "play.spotify.com"
    }

    async fn parse_url(&self, url: &str) -> Result<ImportResult, OmniError> {
        let canonical = self.canonicalize_url(url).await?;
        let resource = Self::parse_resource(&canonical).ok_or_else(|| {
            OmniError::InvalidUrl(format!("Unsupported Spotify URL: {canonical}"))
        })?;

        match self.fetch_embed_next_data(&resource).await {
            Ok(next_data) => parse_embed_entity(&resource, &next_data).ok_or_else(|| {
                OmniError::Extraction(format!(
                    "Could not parse Spotify entity metadata from {}",
                    resource.embed_url()
                ))
            }),
            Err(embed_err) => match self.fetch_oembed_fallback(&resource).await {
                Ok(res) => Ok(res),
                Err(_) => Err(embed_err),
            },
        }
    }

    async fn resolve_stream(&self, track_id: &str, source_url: &str) -> Result<ResolvedStream, OmniError> {
        let parsed = self.parse_url(source_url).await?;
        let track = parsed.tracks.first().ok_or_else(|| {
            OmniError::Extraction(format!("Spotify track metadata missing for {source_url}"))
        })?;
        self.resolve_from_metadata(track_id, &track.title, &track.artist, track.duration_ms)
            .await
    }
}

fn rank_candidates(
    target_title: &str,
    target_artist: &str,
    target_duration_ms: i64,
    candidates: Vec<SearchCandidate>,
) -> Vec<SearchCandidate> {
    let mut scored: Vec<(f64, SearchCandidate)> = candidates
        .into_iter()
        .map(|c| {
            let s = score_candidate(target_title, target_artist, target_duration_ms, &c);
            (s, c)
        })
        .filter(|(s, _)| *s >= crate::matcher::MIN_MATCH_SCORE)
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().map(|(_, c)| c).collect()
}

pub fn extract_next_data_json(html: &str) -> Option<Value> {
    let re = Regex::new(r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#)
        .expect("valid regex");
    let raw = re.captures(html)?.get(1)?.as_str().trim();
    serde_json::from_str(raw).ok()
}

pub fn parse_embed_entity(resource: &SpotifyResource, next_data: &Value) -> Option<ImportResult> {
    let entity = next_data.pointer("/props/pageProps/state/data/entity")?;
    let entity_name = entity
        .get("name")
        .or_else(|| entity.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Spotify")
        .trim()
        .to_string();

    let cover_thumb = entity
        .pointer("/visualIdentity/image")
        .or_else(|| entity.pointer("/coverArt/sources"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|img| img.get("url"))
        .and_then(Value::as_str)
        .map(str::to_string);

    match resource {
        SpotifyResource::Track(id) => {
            let artist = extract_artist_string(entity);
            let duration_ms = entity
                .get("duration")
                .and_then(Value::as_i64)
                .unwrap_or(0);

            Some(ImportResult {
                source_platform: Platform::Spotify,
                suggested_playlist_name: entity_name.clone(),
                is_playlist: false,
                tracks: vec![Track {
                    id: format!("sp_{id}"),
                    source_platform: Platform::Spotify,
                    source_url: resource.canonical_url(),
                    title: entity_name,
                    artist,
                    duration_ms,
                    thumbnail_url: cover_thumb,
                    cached_stream_url: None,
                    stream_expires_at: None,
                    resolved_platform: None,
                    resolved_source_url: None,
                    is_preview: false,
                }],
                warnings: Vec::new(),
            })
        }
        SpotifyResource::Album(_) | SpotifyResource::Playlist(_) => {
            let raw_list = entity.get("trackList")?.as_array()?;
            let mut tracks = Vec::with_capacity(raw_list.len());

            for item in raw_list {
                let title = match item.get("title").and_then(Value::as_str) {
                    Some(t) if !t.trim().is_empty() => t.trim().to_string(),
                    _ => continue,
                };
                let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
                let tid = uri
                    .strip_prefix("spotify:track:")
                    .unwrap_or(uri)
                    .trim();
                if tid.is_empty() {
                    continue;
                }
                let artist = item
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .map(normalize_whitespace)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Unknown Artist".into());
                let duration_ms = item
                    .get("duration")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);

                tracks.push(Track {
                    id: format!("sp_{tid}"),
                    source_platform: Platform::Spotify,
                    source_url: format!("https://open.spotify.com/track/{tid}"),
                    title,
                    artist,
                    duration_ms,
                    thumbnail_url: cover_thumb.clone(),
                    cached_stream_url: None,
                    stream_expires_at: None,
                    resolved_platform: None,
                    resolved_source_url: None,
                    is_preview: false,
                });
            }

            if tracks.is_empty() {
                return None;
            }

            Some(ImportResult {
                source_platform: Platform::Spotify,
                suggested_playlist_name: entity_name,
                is_playlist: true,
                tracks,
                warnings: Vec::new(),
            })
        }
    }
}

fn extract_artist_string(entity: &Value) -> String {
    if let Some(artists) = entity.get("artists").and_then(Value::as_array) {
        let joined: Vec<&str> = artists
            .iter()
            .filter_map(|a| a.get("name").and_then(Value::as_str))
            .collect();
        if !joined.is_empty() {
            return joined.join(", ");
        }
    }
    entity
        .get("subtitle")
        .and_then(Value::as_str)
        .map(normalize_whitespace)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown Artist".into())
}

fn normalize_whitespace(raw: &str) -> String {
    raw.replace('\u{00a0}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spotify_urls_with_optional_locale() {
        assert_eq!(
            SpotifyAdapter::parse_resource("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC"),
            Some(SpotifyResource::Track("4uLU6hMCjMI75M1A2tKUQC".into()))
        );
        assert_eq!(
            SpotifyAdapter::parse_resource("https://open.spotify.com/intl-vi/album/1A2B3C"),
            Some(SpotifyResource::Album("1A2B3C".into()))
        );
        assert_eq!(
            SpotifyAdapter::parse_resource("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=xyz"),
            Some(SpotifyResource::Playlist("37i9dQZF1DXcBWIGoYBM5M".into()))
        );
    }

    #[test]
    fn parses_spotify_embed_next_data_track_and_playlist() {
        let track_html = r#"
        <html><body><script id="__NEXT_DATA__" type="application/json">
        {
          "props": { "pageProps": { "state": { "data": { "entity": {
            "type": "track",
            "name": "Blinding Lights",
            "artists": [{ "name": "The Weeknd" }],
            "duration": 200040,
            "visualIdentity": { "image": [{ "url": "https://i.scdn.co/image/cover.jpg" }] }
          }}}}}
        }
        </script></body></html>
        "#;
        let next = extract_next_data_json(track_html).unwrap();
        let res = parse_embed_entity(&SpotifyResource::Track("0VjIjW4GlUZAMYd2vXMi3b".into()), &next).unwrap();
        assert!(!res.is_playlist);
        assert_eq!(res.tracks.len(), 1);
        assert_eq!(res.tracks[0].title, "Blinding Lights");
        assert_eq!(res.tracks[0].artist, "The Weeknd");
        assert_eq!(res.tracks[0].duration_ms, 200_040);

        let pl_html = r#"
        <script id="__NEXT_DATA__" type="application/json">
        {
          "props": { "pageProps": { "state": { "data": { "entity": {
            "type": "playlist",
            "name": "Night Coding",
            "trackList": [
              {
                "uri": "spotify:track:aaa111",
                "title": "Song A",
                "subtitle": "Artist\u00a0One, Artist Two",
                "duration": 180000
              },
              {
                "uri": "spotify:track:bbb222",
                "title": "Song B",
                "subtitle": "Artist Three",
                "duration": 210000
              }
            ]
          }}}}}
        }
        </script>
        "#;
        let pl_next = extract_next_data_json(pl_html).unwrap();
        let pl_res = parse_embed_entity(&SpotifyResource::Playlist("pl123".into()), &pl_next).unwrap();
        assert!(pl_res.is_playlist);
        assert_eq!(pl_res.suggested_playlist_name, "Night Coding");
        assert_eq!(pl_res.tracks.len(), 2);
        assert_eq!(pl_res.tracks[0].artist, "Artist One, Artist Two");
        assert_eq!(pl_res.tracks[1].source_url, "https://open.spotify.com/track/bbb222");
    }
}
