use std::collections::HashSet;

use regex_lite::Regex;
use serde_json::Value;
use url::Url;

use crate::error::OmniError;
use crate::extractors::PlatformAdapter;
use crate::http::{extract_query_param, now_unix_secs, HttpClient, DEFAULT_DESKTOP_UA};
use crate::models::{HttpHeader, ImportResult, Platform, ResolvedStream, StreamFormat, Track};

const TIKTOK_REFERER: &str = "https://www.tiktok.com/";
const TIKTOK_ORIGIN: &str = "https://www.tiktok.com";
const MAX_COLLECTION_PAGES: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TikTokUrlKind {
    Video(String),
    Music(String),
    Collection(String),
    Playlist(String),
    Generic,
}

pub struct TikTokAdapter {
    http: HttpClient,
}

impl TikTokAdapter {
    pub fn new(http: HttpClient) -> Self {
        Self { http }
    }

    pub fn classify_url(raw_url: &str) -> TikTokUrlKind {
        let Ok(parsed) = Url::parse(raw_url.trim()) else {
            return TikTokUrlKind::Generic;
        };
        let path = parsed.path();

        if let Some(cap) = Regex::new(r"/(?:video|photo)/(\d+)")
            .expect("valid regex")
            .captures(path)
            .and_then(|c| c.get(1))
        {
            return TikTokUrlKind::Video(cap.as_str().to_string());
        }
        if path.contains("/music/") {
            if let Some(id) = extract_trailing_digits(path) {
                return TikTokUrlKind::Music(id);
            }
        }
        if path.contains("/collection/") {
            if let Some(id) = extract_trailing_digits(path) {
                return TikTokUrlKind::Collection(id);
            }
        }
        if path.contains("/playlist/") {
            if let Some(id) = extract_trailing_digits(path) {
                return TikTokUrlKind::Playlist(id);
            }
        }

        TikTokUrlKind::Generic
    }

    async fn resolve_short_link(&self, raw_url: &str) -> Result<String, OmniError> {
        let trimmed = raw_url.trim();
        let parsed = Url::parse(trimmed)?;
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        let is_short = host == "vt.tiktok.com"
            || host == "vm.tiktok.com"
            || parsed.path().starts_with("/t/");
        if is_short {
            self.http.resolve_final_url(trimmed).await
        } else {
            Ok(trimmed.to_string())
        }
    }

    async fn fetch_page_and_json(&self, url: &str) -> Result<(String, Value, String), OmniError> {
        let headers = [
            ("User-Agent", DEFAULT_DESKTOP_UA),
            ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            ("Referer", TIKTOK_REFERER),
        ];
        let html_resp = self.http.get_html_with_cookies(url, &headers, 2).await?;
        let json = extract_hydration_json(&html_resp.body).ok_or_else(|| {
            OmniError::Extraction(format!(
                "Could not find TikTok hydration JSON (__UNIVERSAL_DATA_FOR_REHYDRATION__ / SIGI_STATE) at {}",
                html_resp.final_url
            ))
        })?;
        Ok((html_resp.final_url, json, html_resp.cookie_header))
    }

    async fn fetch_collection_items_api(
        &self,
        is_collection: bool,
        id: &str,
        cookie: &str,
    ) -> Result<Vec<Track>, OmniError> {
        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = "0".to_string();

        for _ in 0..MAX_COLLECTION_PAGES {
            let api_url = if is_collection {
                format!(
                    "https://www.tiktok.com/api/collection/item_list/?aid=1988&collectionId={id}&count=30&cursor={cursor}"
                )
            } else {
                format!(
                    "https://www.tiktok.com/api/mix/item_list/?aid=1988&mixId={id}&count=30&cursor={cursor}"
                )
            };

            let mut headers = vec![
                ("User-Agent", DEFAULT_DESKTOP_UA),
                ("Referer", TIKTOK_REFERER),
                ("Accept", "application/json"),
            ];
            if !cookie.is_empty() {
                headers.push(("Cookie", cookie));
            }

            let resp = self.http.get_with_retry(&api_url, &headers, 2).await?;
            let json: Value = resp.json().await?;
            if let Some(items) = json.get("itemList").and_then(Value::as_array) {
                for item in items {
                    if let Some((track, _)) = parse_item_struct(item) {
                        if seen.insert(track.id.clone()) {
                            tracks.push(track);
                        }
                    }
                }
            }

            let has_more = json.get("hasMore").and_then(Value::as_bool).unwrap_or(false);
            let next_cursor = json
                .get("cursor")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();

            if !has_more || next_cursor.is_empty() || next_cursor == cursor {
                break;
            }
            cursor = next_cursor;
        }

        Ok(tracks)
    }

    async fn fetch_music_item_list_stream(
        &self,
        music_id: &str,
        cookie: &str,
    ) -> Result<Option<(String, bool)>, OmniError> {
        let api_url = format!(
            "https://www.tiktok.com/api/music/item_list/?aid=1988&musicID={music_id}&count=5&cursor=0"
        );
        let mut headers = vec![
            ("User-Agent", DEFAULT_DESKTOP_UA),
            ("Referer", TIKTOK_REFERER),
            ("Accept", "application/json"),
        ];
        if !cookie.is_empty() {
            headers.push(("Cookie", cookie));
        }

        let resp = self.http.get_with_retry(&api_url, &headers, 2).await?;
        let json: Value = resp.json().await?;
        if let Some(items) = json.get("itemList").and_then(Value::as_array) {
            for item in items {
                if let Some((_, Some(stream))) = parse_item_struct(item) {
                    return Ok(Some(stream));
                }
            }
        }
        Ok(None)
    }
}

impl PlatformAdapter for TikTokAdapter {
    fn platform(&self) -> Platform {
        Platform::TikTok
    }

    fn matches_url(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url.trim()) else {
            return false;
        };
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        host == "tiktok.com"
            || host.ends_with(".tiktok.com")
            || host == "vt.tiktok.com"
            || host == "vm.tiktok.com"
    }

    async fn parse_url(&self, url: &str) -> Result<ImportResult, OmniError> {
        let canonical = self.resolve_short_link(url).await?;
        let kind = Self::classify_url(&canonical);
        let (final_url, json, cookie) = self.fetch_page_and_json(&canonical).await?;

        match kind {
            TikTokUrlKind::Collection(ref id) | TikTokUrlKind::Playlist(ref id) => {
                let is_collection = matches!(kind, TikTokUrlKind::Collection(_));
                let mut tracks = extract_inline_item_list(&json);
                let mut warnings = Vec::new();

                if tracks.is_empty() {
                    match self
                        .fetch_collection_items_api(is_collection, id, &cookie)
                        .await
                    {
                        Ok(api_tracks) => tracks = api_tracks,
                        Err(err) => warnings.push(format!("TikTok API fallback failed: {err}")),
                    }
                }

                if tracks.is_empty() {
                    return Err(OmniError::Extraction(format!(
                        "No tracks found in TikTok collection/playlist {id}. Make sure it is public."
                    )));
                }

                let name = extract_collection_title(&json)
                    .unwrap_or_else(|| format!("TikTok Collection ({id})"));
                Ok(ImportResult {
                    source_platform: Platform::TikTok,
                    suggested_playlist_name: name,
                    is_playlist: true,
                    tracks,
                    warnings,
                })
            }
            TikTokUrlKind::Music(music_id) => {
                let (track, _) = parse_music_detail_json(&music_id, &final_url, &json)
                    .ok_or_else(|| {
                        OmniError::Extraction(format!(
                            "Could not parse TikTok sound metadata for {music_id}"
                        ))
                    })?;
                Ok(ImportResult {
                    source_platform: Platform::TikTok,
                    suggested_playlist_name: track.title.clone(),
                    is_playlist: false,
                    tracks: vec![track],
                    warnings: Vec::new(),
                })
            }
            TikTokUrlKind::Video(_) | TikTokUrlKind::Generic => {
                let (mut track, _) = parse_video_detail_json(&json).ok_or_else(|| {
                    OmniError::Extraction(format!(
                        "Could not parse TikTok video metadata from {final_url}"
                    ))
                })?;
                if track.source_url.is_empty() {
                    track.source_url = final_url;
                }
                Ok(ImportResult {
                    source_platform: Platform::TikTok,
                    suggested_playlist_name: track.title.clone(),
                    is_playlist: false,
                    tracks: vec![track],
                    warnings: Vec::new(),
                })
            }
        }
    }

    async fn resolve_stream(&self, track_id: &str, source_url: &str) -> Result<ResolvedStream, OmniError> {
        let canonical = self.resolve_short_link(source_url).await?;
        let kind = Self::classify_url(&canonical);
        let (final_url, json, cookie) = self.fetch_page_and_json(&canonical).await?;

        let stream_opt: Option<(String, bool)> = match kind {
            TikTokUrlKind::Music(ref music_id) => {
                let inline = parse_music_detail_json(music_id, &final_url, &json)
                    .and_then(|(_, url)| url.map(|u| (u, true)));
                if inline.is_some() {
                    inline
                } else {
                    self.fetch_music_item_list_stream(music_id, &cookie).await?
                }
            }
            _ => parse_video_detail_json(&json).and_then(|(_, s)| s),
        };

        let (stream_url, is_audio_only) = stream_opt.ok_or_else(|| {
            OmniError::Extraction(format!(
                "No direct TikTok audio stream URL found for {final_url}"
            ))
        })?;

        let expires_at = extract_query_param(&stream_url, "x-expires")
            .or_else(|| extract_query_param(&stream_url, "expire"))
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(|| now_unix_secs() + 1800);

        let mut headers = vec![
            HttpHeader {
                name: "User-Agent".into(),
                value: DEFAULT_DESKTOP_UA.into(),
            },
            HttpHeader {
                name: "Referer".into(),
                value: TIKTOK_REFERER.into(),
            },
            HttpHeader {
                name: "Origin".into(),
                value: TIKTOK_ORIGIN.into(),
            },
        ];
        if !cookie.is_empty() {
            headers.push(HttpHeader {
                name: "Cookie".into(),
                value: cookie,
            });
        }

        let warning = if is_audio_only {
            None
        } else {
            Some("Using TikTok container fallback (audio track extracted by ExoPlayer)".into())
        };

        let (format, mime_type) = if is_audio_only && stream_url.contains(".mp3") {
            (StreamFormat::Mp3, "audio/mpeg".to_string())
        } else {
            (StreamFormat::M4a, "audio/mp4".to_string())
        };

        Ok(ResolvedStream {
            track_id: track_id.to_string(),
            stream_url,
            format,
            mime_type,
            bitrate_kbps: 128,
            expires_at,
            headers,
            resolved_platform: Platform::TikTok,
            resolved_source_url: final_url,
            is_preview: false,
            warning,
        })
    }
}

/// Extract hydration JSON from `<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__">`
/// with fallback to `<script id="SIGI_STATE">`.
pub fn extract_hydration_json(html: &str) -> Option<Value> {
    let patterns = [
        r#"(?s)<script[^>]+id=["']__UNIVERSAL_DATA_FOR_REHYDRATION__["'][^>]*>(.*?)</script>"#,
        r#"(?s)<script[^>]+id=["']SIGI_STATE["'][^>]*>(.*?)</script>"#,
    ];

    for pattern in patterns {
        let re = Regex::new(pattern).expect("valid regex");
        if let Some(raw) = re.captures(html).and_then(|c| c.get(1)).map(|m| m.as_str().trim()) {
            if let Ok(json) = serde_json::from_str::<Value>(raw) {
                return Some(json);
            }
        }
    }
    None
}

/// Parse single video metadata + preferred audio stream `(stream_url, is_audio_only)`.
pub fn parse_video_detail_json(json: &Value) -> Option<(Track, Option<(String, bool)>)> {
    if let Some(item) = json.pointer("/__DEFAULT_SCOPE__/webapp.video-detail/itemInfo/itemStruct") {
        return parse_item_struct(item);
    }
    // SIGI_STATE fallback
    if let Some(module) = json.get("ItemModule").and_then(Value::as_object) {
        if let Some((_, item)) = module.iter().next() {
            return parse_item_struct(item);
        }
    }
    None
}

pub fn parse_item_struct(item: &Value) -> Option<(Track, Option<(String, bool)>)> {
    let id = item.get("id").and_then(|v| {
        v.as_str()
            .map(str::to_string)
            .or_else(|| v.as_i64().map(|n| n.to_string()))
    })?;

    let music = item.get("music");
    let music_title = music
        .and_then(|m| m.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let desc = item
        .get("desc")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let title = if !music_title.is_empty() && music_title != "original sound" {
        music_title.to_string()
    } else if !desc.is_empty() {
        desc.chars().take(90).collect()
    } else {
        format!("TikTok Audio {id}")
    };

    let author_unique = item
        .pointer("/author/uniqueId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let artist = music
        .and_then(|m| m.get("authorName"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| item.pointer("/author/nickname").and_then(Value::as_str))
        .unwrap_or("TikTok Creator")
        .trim()
        .to_string();

    let duration_secs = music
        .and_then(|m| m.get("duration"))
        .and_then(Value::as_i64)
        .filter(|&d| d > 0)
        .or_else(|| item.pointer("/video/duration").and_then(Value::as_i64))
        .unwrap_or(0);

    let thumbnail_url = music
        .and_then(|m| m.get("coverMedium").or_else(|| m.get("coverLarge")))
        .and_then(Value::as_str)
        .or_else(|| item.pointer("/video/cover").and_then(Value::as_str))
        .map(str::to_string);

    let source_url = if !author_unique.is_empty() {
        format!("https://www.tiktok.com/@{author_unique}/video/{id}")
    } else {
        format!("https://www.tiktok.com/video/{id}")
    };

    // Audio-only strictly preferred (`music.playUrl`). Discard video unless audio URL is empty.
    let audio_url = music
        .and_then(|m| m.get("playUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|u| (u.to_string(), true));

    let stream = audio_url.or_else(|| {
        item.pointer("/video/playAddr")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|u| (u.to_string(), false))
    });

    Some((
        Track {
            id: format!("tt_{id}"),
            source_platform: Platform::TikTok,
            source_url,
            title,
            artist,
            duration_ms: duration_secs.saturating_mul(1000),
            thumbnail_url,
            cached_stream_url: None,
            stream_expires_at: None,
            resolved_platform: None,
            resolved_source_url: None,
            is_preview: false,
        },
        stream,
    ))
}

pub fn parse_music_detail_json(
    music_id: &str,
    canonical_url: &str,
    json: &Value,
) -> Option<(Track, Option<String>)> {
    let music_obj = json
        .pointer("/__DEFAULT_SCOPE__/webapp.music-detail/musicInfo/music")
        .or_else(|| {
            json.pointer(&format!("/MusicModule/{music_id}"))
        })?;

    let title = music_obj
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("TikTok Sound")
        .trim()
        .to_string();
    let artist = music_obj
        .get("authorName")
        .and_then(Value::as_str)
        .unwrap_or("TikTok Artist")
        .trim()
        .to_string();
    let duration_secs = music_obj
        .get("duration")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let thumbnail_url = music_obj
        .get("coverMedium")
        .or_else(|| music_obj.get("coverLarge"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let play_url = music_obj
        .get("playUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);

    Some((
        Track {
            id: format!("tt_m_{music_id}"),
            source_platform: Platform::TikTok,
            source_url: canonical_url.to_string(),
            title,
            artist,
            duration_ms: duration_secs.saturating_mul(1000),
            thumbnail_url,
            cached_stream_url: None,
            stream_expires_at: None,
            resolved_platform: None,
            resolved_source_url: None,
            is_preview: false,
        },
        play_url,
    ))
}

fn extract_inline_item_list(json: &Value) -> Vec<Track> {
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();

    for ptr in [
        "/__DEFAULT_SCOPE__/webapp.collection-detail/itemList",
        "/__DEFAULT_SCOPE__/webapp.playlist-detail/itemList",
    ] {
        if let Some(arr) = json.pointer(ptr).and_then(Value::as_array) {
            for item in arr {
                if let Some((t, _)) = parse_item_struct(item) {
                    if seen.insert(t.id.clone()) {
                        tracks.push(t);
                    }
                }
            }
        }
    }

    if tracks.is_empty() {
        if let Some(module) = json.get("ItemModule").and_then(Value::as_object) {
            for item in module.values() {
                if let Some((t, _)) = parse_item_struct(item) {
                    if seen.insert(t.id.clone()) {
                        tracks.push(t);
                    }
                }
            }
        }
    }

    tracks
}

fn extract_collection_title(json: &Value) -> Option<String> {
    json.pointer("/__DEFAULT_SCOPE__/webapp.collection-detail/collectionInfo/name")
        .or_else(|| json.pointer("/__DEFAULT_SCOPE__/webapp.playlist-detail/mixInfo/mixName"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn extract_trailing_digits(path: &str) -> Option<String> {
    let clean = path.trim_end_matches('/');
    let re = Regex::new(r"(\d+)$").expect("valid regex");
    re.captures(clean)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_tiktok_url_variants() {
        assert_eq!(
            TikTokAdapter::classify_url("https://www.tiktok.com/@dj/video/7401234567890123456"),
            TikTokUrlKind::Video("7401234567890123456".into())
        );
        assert_eq!(
            TikTokAdapter::classify_url("https://www.tiktok.com/music/Original-Sound-730000111222"),
            TikTokUrlKind::Music("730000111222".into())
        );
        assert_eq!(
            TikTokAdapter::classify_url("https://www.tiktok.com/@u/collection/Chill-Mix-722334455"),
            TikTokUrlKind::Collection("722334455".into())
        );
    }

    #[test]
    fn parses_universal_rehydration_and_prefers_audio_only() {
        let html = r#"
        <html><head></head><body>
        <script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">
        {
          "__DEFAULT_SCOPE__": {
            "webapp.video-detail": {
              "itemInfo": {
                "itemStruct": {
                  "id": "740111222333",
                  "desc": "Vibe check #music",
                  "author": { "uniqueId": "creator1", "nickname": "Creator One" },
                  "music": {
                    "id": "999",
                    "title": "Sunset Loop",
                    "authorName": "Lofi Kid",
                    "playUrl": "https://sf16-ies-music-va.tiktokcdn.com/audio.mp3?x-expires=1800000500",
                    "duration": 29
                  },
                  "video": {
                    "duration": 29,
                    "playAddr": "https://v16.tiktokcdn.com/video.mp4"
                  }
                }
              }
            }
          }
        }
        </script>
        </body></html>
        "#;

        let json = extract_hydration_json(html).expect("should parse rehydration json");
        let (track, stream) = parse_video_detail_json(&json).expect("should parse video detail");
        assert_eq!(track.title, "Sunset Loop");
        assert_eq!(track.artist, "Lofi Kid");
        assert_eq!(track.duration_ms, 29_000);
        let (url, is_audio_only) = stream.expect("should have audio stream");
        assert!(is_audio_only);
        assert!(url.contains("audio.mp3"));
    }

    #[test]
    fn falls_back_to_sigi_state_and_music_detail() {
        let html = r#"
        <script id="SIGI_STATE" type="application/json">
        {
          "MusicModule": {
            "555666": {
              "title": "Viral Beat",
              "authorName": "DJ Test",
              "duration": 18,
              "playUrl": "https://sf16.tiktokcdn.com/beat.mp3"
            }
          }
        }
        </script>
        "#;
        let json = extract_hydration_json(html).unwrap();
        let (track, url) = parse_music_detail_json("555666", "https://www.tiktok.com/music/Viral-555666", &json).unwrap();
        assert_eq!(track.id, "tt_m_555666");
        assert_eq!(track.duration_ms, 18_000);
        assert_eq!(url.as_deref(), Some("https://sf16.tiktokcdn.com/beat.mp3"));
    }
}
