use std::collections::HashMap;
use std::sync::Arc;

use regex_lite::Regex;
use serde_json::Value;
use url::Url;

use crate::error::OmniError;
use crate::extractors::PlatformAdapter;
use crate::http::{extract_query_param, now_unix_secs, HttpClient, DEFAULT_DESKTOP_UA};
use crate::models::{
    HttpHeader, ImportResult, Platform, ResolvedStream, SearchCandidate, StreamFormat, Track,
};
use crate::storage::Storage;

const SOUNDCLOUD_API_V2: &str = "https://api-v2.soundcloud.com";
const CLIENT_ID_CACHE_KEY: &str = "soundcloud_client_id";
const CLIENT_ID_TTL_SECS: i64 = 86_400 * 3;
const TRACK_BATCH_SIZE: usize = 50;

pub struct SoundCloudAdapter {
    http: HttpClient,
    storage: Arc<Storage>,
}

impl SoundCloudAdapter {
    pub fn new(http: HttpClient, storage: Arc<Storage>) -> Self {
        Self { http, storage }
    }

    async fn get_client_id(&self, force_refresh: bool) -> Result<String, OmniError> {
        if !force_refresh {
            if let Some(cached) = self.storage.get_kv(CLIENT_ID_CACHE_KEY)? {
                if !cached.is_empty() {
                    return Ok(cached);
                }
            }
        }

        let fresh = self.scrape_public_client_id().await?;
        let _ = self
            .storage
            .set_kv(CLIENT_ID_CACHE_KEY, &fresh, Some(CLIENT_ID_TTL_SECS));
        Ok(fresh)
    }

    async fn scrape_public_client_id(&self) -> Result<String, OmniError> {
        let headers = [
            ("User-Agent", DEFAULT_DESKTOP_UA),
            ("Accept", "text/html,application/xhtml+xml"),
        ];
        let html = self
            .http
            .get_with_retry("https://soundcloud.com/", &headers, 2)
            .await?
            .text()
            .await?;

        let script_urls = extract_script_urls(&html);
        if script_urls.is_empty() {
            return Err(OmniError::Extraction(
                "No SoundCloud asset script URLs found on homepage".into(),
            ));
        }

        // Check from the end of the page first — SoundCloud's main bundle containing `client_id`
        // is normally among the last few script tags.
        for script_url in script_urls.into_iter().rev().take(8) {
            if let Ok(resp) = self.http.get_with_retry(&script_url, &headers, 1).await {
                if let Ok(js) = resp.text().await {
                    if let Some(client_id) = extract_client_id_from_js(&js) {
                        return Ok(client_id);
                    }
                }
            }
        }

        Err(OmniError::Extraction(
            "Failed to scrape public SoundCloud client_id from web scripts".into(),
        ))
    }

    /// Execute an authenticated API v2 GET request with automatic `client_id` renewal on 401/403.
    async fn api_get_json(&self, path_and_query: &[(String, String)], base_path: &str) -> Result<(Value, String), OmniError> {
        let mut client_id = self.get_client_id(false).await?;
        for attempt in 0..2 {
            let mut params = path_and_query.to_vec();
            params.push(("client_id".to_string(), client_id.clone()));
            let url = Url::parse_with_params(&format!("{SOUNDCLOUD_API_V2}{base_path}"), &params)?;
            let headers = [
                ("User-Agent", DEFAULT_DESKTOP_UA),
                ("Referer", "https://soundcloud.com/"),
                ("Origin", "https://soundcloud.com"),
            ];

            match self.http.get_with_retry(url.as_str(), &headers, 2).await {
                Ok(resp) => {
                    let json: Value = resp.json().await?;
                    return Ok((json, client_id));
                }
                Err(OmniError::StreamUnavailable { status, .. })
                    if (status == 401 || status == 403) && attempt == 0 =>
                {
                    let _ = self.storage.delete_kv(CLIENT_ID_CACHE_KEY);
                    client_id = self.get_client_id(true).await?;
                }
                Err(err) => return Err(err),
            }
        }

        Err(OmniError::Extraction(
            "SoundCloud API v2 request failed after client_id refresh".into(),
        ))
    }

    async fn canonicalize_url(&self, raw_url: &str) -> Result<String, OmniError> {
        let parsed = Url::parse(raw_url.trim())?;
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        if host == "on.soundcloud.com" || host == "snd.click" {
            self.http.resolve_final_url(raw_url.trim()).await
        } else {
            Ok(raw_url.trim().to_string())
        }
    }

    async fn fetch_tracks_batch(&self, ids: &[i64]) -> Result<Vec<Value>, OmniError> {
        let mut all = Vec::new();
        for chunk in ids.chunks(TRACK_BATCH_SIZE) {
            let ids_csv = chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let (json, _) = self
                .api_get_json(&[("ids".to_string(), ids_csv)], "/tracks")
                .await?;
            if let Some(arr) = json.as_array() {
                all.extend(arr.iter().cloned());
            }
        }
        Ok(all)
    }

    async fn resolve_transcoding_url(
        &self,
        transcoding_url: &str,
        client_id: &str,
    ) -> Result<String, OmniError> {
        let mut url = Url::parse(transcoding_url)?;
        url.query_pairs_mut().append_pair("client_id", client_id);
        let headers = [
            ("User-Agent", DEFAULT_DESKTOP_UA),
            ("Referer", "https://soundcloud.com/"),
            ("Origin", "https://soundcloud.com"),
        ];
        let json: Value = self
            .http
            .get_with_retry(url.as_str(), &headers, 2)
            .await?
            .json()
            .await?;

        json.get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                OmniError::Extraction("SoundCloud transcoding response missing 'url'".into())
            })
    }
}

impl PlatformAdapter for SoundCloudAdapter {
    fn platform(&self) -> Platform {
        Platform::SoundCloud
    }

    fn matches_url(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url.trim()) else {
            return false;
        };
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        host == "soundcloud.com"
            || host.ends_with(".soundcloud.com")
            || host == "on.soundcloud.com"
            || host == "snd.click"
    }

    async fn parse_url(&self, url: &str) -> Result<ImportResult, OmniError> {
        let canonical = self.canonicalize_url(url).await?;
        let (json, _) = self
            .api_get_json(&[("url".to_string(), canonical)], "/resolve")
            .await?;

        let kind = json.get("kind").and_then(Value::as_str).unwrap_or("");
        match kind {
            "track" => {
                let track = parse_track_object(&json).ok_or_else(|| {
                    OmniError::Extraction("Failed to parse SoundCloud track metadata".into())
                })?;
                let mut warnings = Vec::new();
                if track.is_preview {
                    warnings.push(format!(
                        "'{}' is a SoundCloud Go+ 30s preview (snipped).",
                        track.title
                    ));
                }
                Ok(ImportResult {
                    source_platform: Platform::SoundCloud,
                    suggested_playlist_name: track.title.clone(),
                    is_playlist: false,
                    tracks: vec![track],
                    warnings,
                })
            }
            "playlist" => {
                let title = json
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("SoundCloud Playlist")
                    .trim()
                    .to_string();
                let raw_tracks = json
                    .get("tracks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();

                let mut ordered_ids = Vec::new();
                let mut by_id: HashMap<i64, Value> = HashMap::new();
                let mut missing_ids = Vec::new();

                for item in raw_tracks {
                    if let Some(id) = item.get("id").and_then(Value::as_i64) {
                        ordered_ids.push(id);
                        if item.get("title").and_then(Value::as_str).is_some() {
                            by_id.insert(id, item);
                        } else {
                            missing_ids.push(id);
                        }
                    }
                }

                if !missing_ids.is_empty() {
                    if let Ok(fetched) = self.fetch_tracks_batch(&missing_ids).await {
                        for item in fetched {
                            if let Some(id) = item.get("id").and_then(Value::as_i64) {
                                by_id.insert(id, item);
                            }
                        }
                    }
                }

                let mut tracks = Vec::new();
                let mut snipped_count = 0usize;
                for id in ordered_ids {
                    if let Some(obj) = by_id.get(&id) {
                        if let Some(track) = parse_track_object(obj) {
                            if track.is_preview {
                                snipped_count += 1;
                            }
                            tracks.push(track);
                        }
                    }
                }

                if tracks.is_empty() {
                    return Err(OmniError::Extraction(
                        "SoundCloud playlist contains no accessible tracks".into(),
                    ));
                }

                let mut warnings = Vec::new();
                if snipped_count > 0 {
                    warnings.push(format!(
                        "{snipped_count} track(s) are SoundCloud Go+ 30s previews (snipped)."
                    ));
                }

                Ok(ImportResult {
                    source_platform: Platform::SoundCloud,
                    suggested_playlist_name: title,
                    is_playlist: true,
                    tracks,
                    warnings,
                })
            }
            other => Err(OmniError::Extraction(format!(
                "Unsupported SoundCloud resource kind: '{other}'"
            ))),
        }
    }

    async fn resolve_stream(&self, track_id: &str, source_url: &str) -> Result<ResolvedStream, OmniError> {
        let canonical = self.canonicalize_url(source_url).await?;
        let (json, client_id) = self
            .api_get_json(&[("url".to_string(), canonical.clone())], "/resolve")
            .await?;

        let selected = select_best_transcoding(&json).ok_or_else(|| {
            OmniError::Extraction(format!(
                "No playable SoundCloud transcoding found for {canonical}"
            ))
        })?;

        let final_url = match self
            .resolve_transcoding_url(&selected.transcoding_url, &client_id)
            .await
        {
            Ok(u) => u,
            Err(OmniError::StreamUnavailable { status, .. }) if status == 401 || status == 403 => {
                // One more attempt after forcing client_id renewal.
                let _ = self.storage.delete_kv(CLIENT_ID_CACHE_KEY);
                let fresh_id = self.get_client_id(true).await?;
                self.resolve_transcoding_url(&selected.transcoding_url, &fresh_id)
                    .await?
            }
            Err(err) => return Err(err),
        };

        let expires_at = extract_query_param(&final_url, "Expires")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(|| now_unix_secs() + 3600);

        let warning = if selected.is_preview {
            Some("SoundCloud Go+ 30s preview only (snipped)".to_string())
        } else {
            None
        };

        Ok(ResolvedStream {
            track_id: track_id.to_string(),
            stream_url: final_url,
            format: selected.format,
            mime_type: selected.mime_type,
            bitrate_kbps: selected.bitrate_kbps,
            expires_at,
            headers: vec![
                HttpHeader {
                    name: "User-Agent".into(),
                    value: DEFAULT_DESKTOP_UA.into(),
                },
                HttpHeader {
                    name: "Referer".into(),
                    value: "https://soundcloud.com/".into(),
                },
            ],
            resolved_platform: Platform::SoundCloud,
            resolved_source_url: json
                .get("permalink_url")
                .and_then(Value::as_str)
                .unwrap_or(&canonical)
                .to_string(),
            is_preview: selected.is_preview,
            warning,
        })
    }

    async fn search_audio(&self, query: &str, limit: usize) -> Result<Vec<SearchCandidate>, OmniError> {
        let (json, _) = self
            .api_get_json(
                &[
                    ("q".to_string(), query.to_string()),
                    ("limit".to_string(), limit.clamp(1, 20).to_string()),
                ],
                "/search/tracks",
            )
            .await?;

        let mut results = Vec::new();
        if let Some(arr) = json.get("collection").and_then(Value::as_array) {
            for item in arr {
                if item.get("policy").and_then(Value::as_str) == Some("SNIP") {
                    continue; // Avoid 30s previews when bridging Spotify tracks.
                }
                if let Some(track) = parse_track_object(item) {
                    results.push(SearchCandidate {
                        platform: Platform::SoundCloud,
                        source_url: track.source_url,
                        title: track.title,
                        artist: track.artist,
                        duration_ms: track.duration_ms,
                        thumbnail_url: track.thumbnail_url,
                    });
                }
            }
        }
        Ok(results)
    }
}

pub fn extract_script_urls(html: &str) -> Vec<String> {
    let re = Regex::new(r#"https://a-v2\.sndcdn\.com/assets/[^"'\s>]+\.js"#).expect("valid regex");
    re.find_iter(html).map(|m| m.as_str().to_string()).collect()
}

pub fn extract_client_id_from_js(js: &str) -> Option<String> {
    let re = Regex::new(r#"client_id\s*[:=]\s*["']([a-zA-Z0-9]{32})["']"#).expect("valid regex");
    re.captures(js)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

pub struct TranscodingChoice {
    pub transcoding_url: String,
    pub format: StreamFormat,
    pub mime_type: String,
    pub bitrate_kbps: i32,
    pub is_preview: bool,
}

/// Select preferred SoundCloud transcoding (`progressive` MP3 > `hls` opus/mp4/mpeg; non-snipped > snipped).
pub fn select_best_transcoding(track_json: &Value) -> Option<TranscodingChoice> {
    let transcodings = track_json.pointer("/media/transcodings")?.as_array()?;
    let policy_snip = track_json.get("policy").and_then(Value::as_str) == Some("SNIP");

    let mut best: Option<(i32, TranscodingChoice)> = None;

    for t in transcodings {
        let Some(url) = t.get("url").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let protocol = t
            .pointer("/format/protocol")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mime = t
            .pointer("/format/mime_type")
            .and_then(Value::as_str)
            .unwrap_or("audio/mpeg");
        let snipped = t.get("snipped").and_then(Value::as_bool).unwrap_or(false) || policy_snip;

        // Skip DRM-encrypted transcodings.
        if protocol.contains("encrypted") || protocol.contains("ctr") {
            continue;
        }

        let (base_score, format, clean_mime, bitrate) = if protocol == "progressive" {
            (100, StreamFormat::Mp3, "audio/mpeg".to_string(), 128)
        } else if protocol == "hls" && mime.contains("opus") {
            (90, StreamFormat::Hls, "application/x-mpegURL".to_string(), 64)
        } else if protocol == "hls" && mime.contains("mp4") {
            (85, StreamFormat::Hls, "application/x-mpegURL".to_string(), 160)
        } else if protocol == "hls" {
            (80, StreamFormat::Hls, "application/x-mpegURL".to_string(), 128)
        } else {
            continue;
        };

        let quality_bonus = match t.get("quality").and_then(Value::as_str) {
            Some("hq") => 20,
            _ => 0,
        };
        let snip_penalty = if snipped { -500 } else { 0 };
        let score = base_score + quality_bonus + snip_penalty;

        let choice = TranscodingChoice {
            transcoding_url: url.to_string(),
            format,
            mime_type: clean_mime,
            bitrate_kbps: bitrate,
            is_preview: snipped,
        };

        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, choice));
        }
    }

    best.map(|(_, c)| c)
}

pub fn parse_track_object(json: &Value) -> Option<Track> {
    let id = json.get("id")?.as_i64()?;
    let title = json.get("title")?.as_str()?.trim().to_string();
    if title.is_empty() {
        return None;
    }
    let artist = json
        .pointer("/user/username")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .trim()
        .to_string();
    let source_url = json
        .get("permalink_url")
        .and_then(Value::as_str)
        .map(str::to_string)?;
    let duration_ms = json
        .get("duration")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let thumbnail_url = json
        .get("artwork_url")
        .or_else(|| json.pointer("/user/avatar_url"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let policy_snip = json.get("policy").and_then(Value::as_str) == Some("SNIP");
    let all_transcodings_snipped = json
        .pointer("/media/transcodings")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .map(|arr| {
            arr.iter()
                .all(|t| t.get("snipped").and_then(Value::as_bool).unwrap_or(false))
        })
        .unwrap_or(false);

    Some(Track {
        id: format!("sc_{id}"),
        source_platform: Platform::SoundCloud,
        source_url,
        title,
        artist,
        duration_ms,
        thumbnail_url,
        cached_stream_url: None,
        stream_expires_at: None,
        resolved_platform: None,
        resolved_source_url: None,
        is_preview: policy_snip || all_transcodings_snipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_client_id_and_script_urls() {
        let html = r#"<script src="https://a-v2.sndcdn.com/assets/0-1234abcd.js"></script>"#;
        let scripts = extract_script_urls(html);
        assert_eq!(scripts, vec!["https://a-v2.sndcdn.com/assets/0-1234abcd.js"]);

        let js = r#"var x={client_id:"AbCdEfGhIjKlMnOpQrStUvWxYz012345",foo:1};"#;
        assert_eq!(
            extract_client_id_from_js(js),
            Some("AbCdEfGhIjKlMnOpQrStUvWxYz012345".into())
        );
    }

    #[test]
    fn prefers_non_snipped_progressive_and_flags_go_plus_preview() {
        let full_track = json!({
            "id": 1001,
            "title": "Midnight Drive",
            "user": { "username": "SynthLab" },
            "permalink_url": "https://soundcloud.com/synthlab/midnight-drive",
            "duration": 215000,
            "policy": "ALLOW",
            "media": {
                "transcodings": [
                    {
                        "url": "https://api-v2.soundcloud.com/media/hls/1001",
                        "format": { "protocol": "hls", "mime_type": "audio/mpeg" },
                        "snipped": false
                    },
                    {
                        "url": "https://api-v2.soundcloud.com/media/prog/1001",
                        "format": { "protocol": "progressive", "mime_type": "audio/mpeg" },
                        "snipped": false
                    }
                ]
            }
        });
        let choice = select_best_transcoding(&full_track).unwrap();
        assert_eq!(choice.format, StreamFormat::Mp3);
        assert!(!choice.is_preview);
        assert!(choice.transcoding_url.contains("/prog/"));

        let go_plus = json!({
            "id": 2002,
            "title": "Exclusive Single",
            "user": { "username": "BigLabel" },
            "permalink_url": "https://soundcloud.com/biglabel/exclusive",
            "duration": 30000,
            "policy": "SNIP",
            "media": {
                "transcodings": [
                    {
                        "url": "https://api-v2.soundcloud.com/media/hls/2002",
                        "format": { "protocol": "hls", "mime_type": "audio/mpeg" },
                        "snipped": true
                    }
                ]
            }
        });
        let parsed = parse_track_object(&go_plus).unwrap();
        assert!(parsed.is_preview);
        let choice_snip = select_best_transcoding(&go_plus).unwrap();
        assert!(choice_snip.is_preview);
        assert_eq!(choice_snip.format, StreamFormat::Hls);
    }
}
