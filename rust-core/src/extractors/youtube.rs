use std::collections::HashSet;

use serde_json::{json, Value};
use url::Url;

use crate::error::OmniError;
use crate::extractors::PlatformAdapter;
use crate::http::{extract_query_param, now_unix_secs, HttpClient, DEFAULT_DESKTOP_UA};
use crate::models::{
    HttpHeader, ImportResult, Platform, ResolvedStream, SearchCandidate, StreamFormat, Track,
};

const INNERTUBE_PLAYER_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const INNERTUBE_BROWSE_URL: &str = "https://www.youtube.com/youtubei/v1/browse?prettyPrint=false";
const INNERTUBE_SEARCH_URL: &str = "https://www.youtube.com/youtubei/v1/search?prettyPrint=false";
const WEB_CLIENT_VERSION: &str = "2.20250218.01.00";
const MAX_PLAYLIST_PAGES: usize = 25;

#[derive(Debug, Clone, Copy)]
struct InnerTubeClient {
    name: &'static str,
    version: &'static str,
    header_id: &'static str,
    user_agent: &'static str,
    os_name: &'static str,
    os_version: &'static str,
    device_make: Option<&'static str>,
    device_model: Option<&'static str>,
    android_sdk: Option<u32>,
    embed_url: Option<&'static str>,
}

/// Ordered InnerTube client fallback chain to minimize HTTP 403 / LOGIN_REQUIRED blocks.
const PLAYER_CLIENT_CHAIN: &[InnerTubeClient] = &[
    InnerTubeClient {
        name: "ANDROID_VR",
        version: "1.60.19",
        header_id: "28",
        user_agent: "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        os_name: "Android",
        os_version: "12L",
        device_make: Some("Oculus"),
        device_model: Some("Quest 3"),
        android_sdk: Some(32),
        embed_url: None,
    },
    InnerTubeClient {
        name: "IOS",
        version: "20.10.4",
        header_id: "5",
        user_agent: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        os_name: "iPhone",
        os_version: "18.3.2.22D82",
        device_make: Some("Apple"),
        device_model: Some("iPhone16,2"),
        android_sdk: None,
        embed_url: None,
    },
    InnerTubeClient {
        name: "ANDROID",
        version: "20.10.38",
        header_id: "3",
        user_agent: "com.google.android.youtube/20.10.38 (Linux; U; Android 14) gzip",
        os_name: "Android",
        os_version: "14",
        device_make: None,
        device_model: None,
        android_sdk: Some(34),
        embed_url: None,
    },
    InnerTubeClient {
        name: "TVHTML5",
        version: "7.20250218.00.00",
        header_id: "7",
        user_agent: "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version",
        os_name: "Linux",
        os_version: "",
        device_make: None,
        device_model: None,
        android_sdk: None,
        embed_url: None,
    },
];

pub struct YouTubeAdapter {
    http: HttpClient,
}

impl YouTubeAdapter {
    pub fn new(http: HttpClient) -> Self {
        Self { http }
    }

    pub fn parse_video_id(raw_url: &str) -> Option<String> {
        let parsed = Url::parse(raw_url.trim()).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let path = parsed.path();

        if host == "youtu.be" {
            let seg = path.trim_start_matches('/').split('/').next()?;
            return sanitize_video_id(seg);
        }

        if host == "youtube.com"
            || host.ends_with(".youtube.com")
            || host == "youtube-nocookie.com"
            || host.ends_with(".youtube-nocookie.com")
        {
            if let Some(v) = parsed.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v) {
                return sanitize_video_id(&v);
            }
            for prefix in ["/shorts/", "/embed/", "/live/", "/v/"] {
                if let Some(rest) = path.strip_prefix(prefix) {
                    let seg = rest.split('/').next()?;
                    return sanitize_video_id(seg);
                }
            }
        }
        None
    }

    pub fn parse_playlist_id(raw_url: &str) -> Option<String> {
        let parsed = Url::parse(raw_url.trim()).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        if !(host == "youtube.com" || host.ends_with(".youtube.com") || host == "youtu.be") {
            return None;
        }
        let list = parsed
            .query_pairs()
            .find(|(k, _)| k == "list")
            .map(|(_, v)| v.into_owned())?;
        let trimmed = list.trim();
        if trimmed.len() >= 2 && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            Some(trimmed.to_string())
        } else {
            None
        }
    }

    async fn fetch_player_json(&self, video_id: &str, client: &InnerTubeClient) -> Result<Value, OmniError> {
        let mut client_obj = json!({
            "clientName": client.name,
            "clientVersion": client.version,
            "hl": "en",
            "gl": "US",
            "osName": client.os_name,
            "osVersion": client.os_version,
        });
        if let Some(make) = client.device_make {
            client_obj["deviceMake"] = json!(make);
        }
        if let Some(model) = client.device_model {
            client_obj["deviceModel"] = json!(model);
        }
        if let Some(sdk) = client.android_sdk {
            client_obj["androidSdkVersion"] = json!(sdk);
        }

        let mut context = json!({ "client": client_obj });
        if let Some(embed_url) = client.embed_url {
            context["thirdParty"] = json!({ "embedUrl": embed_url });
        }

        let payload = json!({
            "context": context,
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
        });

        let headers = [
            ("User-Agent", client.user_agent),
            ("X-YouTube-Client-Name", client.header_id),
            ("X-YouTube-Client-Version", client.version),
            ("Origin", "https://www.youtube.com"),
            ("Referer", "https://www.youtube.com/"),
        ];

        self.http
            .post_json_with_retry(INNERTUBE_PLAYER_URL, &payload, &headers, 2)
            .await
    }

    async fn fetch_single_video(&self, video_id: &str) -> Result<Track, OmniError> {
        let mut last_err = String::new();
        for client in PLAYER_CLIENT_CHAIN {
            match self.fetch_player_json(video_id, client).await {
                Ok(json) => {
                    if let Some(track) = parse_track_from_player_json(video_id, &json) {
                        return Ok(track);
                    }
                    let reason = extract_playability_reason(&json);
                    last_err = format!("{} returned unplayable: {reason}", client.name);
                }
                Err(err) => {
                    last_err = format!("{} failed: {err}", client.name);
                }
            }
        }
        Err(OmniError::Extraction(format!(
            "Failed to fetch YouTube video metadata for {video_id}: {last_err}"
        )))
    }

    async fn fetch_playlist(&self, playlist_id: &str) -> Result<ImportResult, OmniError> {
        let context = web_context();
        let initial_payload = json!({
            "context": context,
            "browseId": format!("VL{playlist_id}"),
        });
        let headers = [
            ("User-Agent", DEFAULT_DESKTOP_UA),
            ("X-YouTube-Client-Name", "1"),
            ("X-YouTube-Client-Version", WEB_CLIENT_VERSION),
            ("Origin", "https://www.youtube.com"),
            ("Referer", "https://www.youtube.com/"),
        ];

        let first_page = self
            .http
            .post_json_with_retry(INNERTUBE_BROWSE_URL, &initial_payload, &headers, 3)
            .await?;

        let playlist_title = extract_playlist_title(&first_page)
            .unwrap_or_else(|| format!("YouTube Playlist ({playlist_id})"));

        let mut seen_ids = HashSet::new();
        let mut seen_tokens = HashSet::new();
        let mut tracks = Vec::new();
        let mut warnings = Vec::new();

        let mut next_token = collect_playlist_page(&first_page, &mut seen_ids, &mut tracks);
        let mut pages_fetched = 1usize;

        while let Some(token) = next_token.take() {
            if pages_fetched >= MAX_PLAYLIST_PAGES {
                warnings.push(format!(
                    "Playlist capped at {MAX_PLAYLIST_PAGES} pages ({} tracks imported)",
                    tracks.len()
                ));
                break;
            }
            if !seen_tokens.insert(token.clone()) {
                break;
            }

            let cont_payload = json!({
                "context": web_context(),
                "continuation": token,
            });
            match self
                .http
                .post_json_with_retry(INNERTUBE_BROWSE_URL, &cont_payload, &headers, 2)
                .await
            {
                Ok(page_json) => {
                    next_token = collect_playlist_page(&page_json, &mut seen_ids, &mut tracks);
                    pages_fetched += 1;
                }
                Err(err) => {
                    warnings.push(format!(
                        "Stopped pagination on page {}: {err}",
                        pages_fetched + 1
                    ));
                    break;
                }
            }
        }

        if tracks.is_empty() {
            return Err(OmniError::Extraction(format!(
                "No playable tracks found in YouTube playlist {playlist_id}"
            )));
        }

        Ok(ImportResult {
            source_platform: Platform::YouTube,
            suggested_playlist_name: playlist_title,
            is_playlist: true,
            tracks,
            warnings,
        })
    }
}

impl PlatformAdapter for YouTubeAdapter {
    fn platform(&self) -> Platform {
        Platform::YouTube
    }

    fn matches_url(&self, url: &str) -> bool {
        Self::parse_video_id(url).is_some() || Self::parse_playlist_id(url).is_some()
    }

    async fn parse_url(&self, url: &str) -> Result<ImportResult, OmniError> {
        let playlist_id = Self::parse_playlist_id(url);
        let video_id = Self::parse_video_id(url);

        if let Some(list_id) = playlist_id {
            match self.fetch_playlist(&list_id).await {
                Ok(result) => return Ok(result),
                Err(err) => {
                    // For watch?v=...&list=..., gracefully fall back to the single video
                    // if the list is private or an auto-mix unavailable anonymously.
                    if let Some(vid) = video_id {
                        let track = self.fetch_single_video(&vid).await?;
                        return Ok(ImportResult {
                            source_platform: Platform::YouTube,
                            suggested_playlist_name: track.title.clone(),
                            is_playlist: false,
                            tracks: vec![track],
                            warnings: vec![format!(
                                "Could not load playlist '{list_id}' ({err}); imported single video instead."
                            )],
                        });
                    }
                    return Err(err);
                }
            }
        }

        let vid = video_id.ok_or_else(|| {
            OmniError::InvalidUrl(format!("Could not extract YouTube video or playlist ID from {url}"))
        })?;
        let track = self.fetch_single_video(&vid).await?;
        Ok(ImportResult {
            source_platform: Platform::YouTube,
            suggested_playlist_name: track.title.clone(),
            is_playlist: false,
            tracks: vec![track],
            warnings: Vec::new(),
        })
    }

    async fn resolve_stream(&self, track_id: &str, source_url: &str) -> Result<ResolvedStream, OmniError> {
        let video_id = Self::parse_video_id(source_url).ok_or_else(|| {
            OmniError::InvalidUrl(format!("Invalid YouTube track URL: {source_url}"))
        })?;

        let mut errors = Vec::new();
        for client in PLAYER_CLIENT_CHAIN {
            match self.fetch_player_json(&video_id, client).await {
                Ok(json) => {
                    if let Some(stream) =
                        select_best_audio_stream(track_id, &video_id, &json, client.user_agent)
                    {
                        return Ok(stream);
                    }
                    let reason = extract_playability_reason(&json);
                    errors.push(format!("{}: {reason}", client.name));
                }
                Err(err) => {
                    errors.push(format!("{}: {err}", client.name));
                }
            }
        }

        Err(OmniError::Extraction(format!(
            "All YouTube InnerTube clients failed for {video_id} ({})",
            errors.join(" | ")
        )))
    }

    async fn search_audio(&self, query: &str, limit: usize) -> Result<Vec<SearchCandidate>, OmniError> {
        let payload = json!({
            "context": web_context(),
            "query": query,
            // Filter strictly to Video results (skip channels, playlists, shelves).
            "params": "EgIQAQ==",
        });
        let headers = [
            ("User-Agent", DEFAULT_DESKTOP_UA),
            ("X-YouTube-Client-Name", "1"),
            ("X-YouTube-Client-Version", WEB_CLIENT_VERSION),
            ("Origin", "https://www.youtube.com"),
            ("Referer", "https://www.youtube.com/"),
        ];

        let json = self
            .http
            .post_json_with_retry(INNERTUBE_SEARCH_URL, &payload, &headers, 2)
            .await?;
        Ok(parse_search_candidates(&json, limit))
    }
}

fn web_context() -> Value {
    json!({
        "client": {
            "clientName": "WEB",
            "clientVersion": WEB_CLIENT_VERSION,
            "hl": "en",
            "gl": "US",
        }
    })
}

fn sanitize_video_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 11
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn extract_playability_reason(json: &Value) -> String {
    let status = json
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN");
    let reason = json
        .pointer("/playabilityStatus/reason")
        .and_then(Value::as_str)
        .unwrap_or("no direct audio stream");
    format!("{status}: {reason}")
}

/// Extract basic track metadata from an InnerTube `/player` JSON payload.
pub fn parse_track_from_player_json(video_id: &str, json: &Value) -> Option<Track> {
    let details = json.get("videoDetails")?;
    let title = details.get("title")?.as_str()?.trim().to_string();
    if title.is_empty() {
        return None;
    }
    let artist = details
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .trim()
        .to_string();
    let duration_secs: i64 = details
        .get("lengthSeconds")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| v.as_i64())
        })
        .unwrap_or(0);
    let thumbnail_url = pick_thumbnail(details.pointer("/thumbnail/thumbnails"));

    Some(Track {
        id: format!("yt_{video_id}"),
        source_platform: Platform::YouTube,
        source_url: format!("https://www.youtube.com/watch?v={video_id}"),
        title,
        artist,
        duration_ms: duration_secs.saturating_mul(1000),
        thumbnail_url,
        cached_stream_url: None,
        stream_expires_at: None,
        resolved_platform: None,
        resolved_source_url: None,
        is_preview: false,
    })
}

/// Select the best direct audio-only stream (`opus` preferred, then `m4a`) from InnerTube `/player` JSON.
pub fn select_best_audio_stream(
    track_id: &str,
    video_id: &str,
    json: &Value,
    user_agent: &str,
) -> Option<ResolvedStream> {
    let status = json
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !status.is_empty() && status != "OK" {
        return None;
    }

    let adaptive = json
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array);
    let fallback_formats = json.pointer("/streamingData/formats").and_then(Value::as_array);

    #[derive(Clone)]
    struct Candidate {
        url: String,
        mime: String,
        format: StreamFormat,
        bitrate_bps: i64,
        score: i64,
    }

    let mut best: Option<Candidate> = None;

    if let Some(arr) = adaptive {
        for fmt in arr {
            let Some(url) = fmt.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()) else {
                continue;
            };
            let mime = fmt.get("mimeType").and_then(Value::as_str).unwrap_or("");
            if !mime.starts_with("audio/") {
                continue;
            }
            let itag = fmt.get("itag").and_then(Value::as_i64).unwrap_or(0);
            let bitrate_bps = fmt.get("averageBitrate").or_else(|| fmt.get("bitrate")).and_then(Value::as_i64).unwrap_or(0);
            let (stream_fmt, clean_mime) = if mime.contains("opus") || mime.contains("webm") {
                (StreamFormat::Opus, "audio/webm".to_string())
            } else if mime.contains("mp4") {
                (StreamFormat::M4a, "audio/mp4".to_string())
            } else {
                (StreamFormat::Unknown, mime.split(';').next().unwrap_or("audio/mp4").to_string())
            };

            // Strongly prefer opus itag 251 / m4a itag 140 (~128-160 kbps sweet spot for mobile).
            let mut score = match stream_fmt {
                StreamFormat::Opus => 10_000,
                StreamFormat::M4a => 9_000,
                _ => 5_000,
            };
            if matches!(itag, 251 | 140) {
                score += 500;
            }
            score += (bitrate_bps / 1000).min(192);

            let cand = Candidate {
                url: url.to_string(),
                mime: clean_mime,
                format: stream_fmt,
                bitrate_bps,
                score,
            };
            if best.as_ref().map(|b| cand.score > b.score).unwrap_or(true) {
                best = Some(cand);
            }
        }
    }

    // Last-resort muxed format if adaptiveFormats yielded no unciphered URL.
    if best.is_none() {
        if let Some(arr) = fallback_formats {
            for fmt in arr {
                let Some(url) = fmt.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()) else {
                    continue;
                };
                let bitrate_bps = fmt.get("bitrate").and_then(Value::as_i64).unwrap_or(0);
                best = Some(Candidate {
                    url: url.to_string(),
                    mime: "audio/mp4".to_string(),
                    format: StreamFormat::M4a,
                    bitrate_bps,
                    score: 1_000,
                });
                break;
            }
        }
    }

    let chosen = best?;
    let expires_at = extract_query_param(&chosen.url, "expire")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or_else(|| now_unix_secs() + 5 * 3600);

    Some(ResolvedStream {
        track_id: track_id.to_string(),
        stream_url: chosen.url,
        format: chosen.format,
        mime_type: chosen.mime,
        bitrate_kbps: (chosen.bitrate_bps / 1000) as i32,
        expires_at,
        headers: vec![
            HttpHeader {
                name: "User-Agent".into(),
                value: user_agent.into(),
            },
            HttpHeader {
                name: "Origin".into(),
                value: "https://www.youtube.com".into(),
            },
            HttpHeader {
                name: "Referer".into(),
                value: "https://www.youtube.com/".into(),
            },
        ],
        resolved_platform: Platform::YouTube,
        resolved_source_url: format!("https://www.youtube.com/watch?v={video_id}"),
        is_preview: false,
        warning: None,
    })
}

fn extract_playlist_title(json: &Value) -> Option<String> {
    if let Some(s) = json
        .pointer("/metadata/playlistMetadataRenderer/title")
        .and_then(Value::as_str)
    {
        return Some(s.trim().to_string());
    }
    if let Some(text) = json
        .pointer("/header/playlistHeaderRenderer/title")
        .and_then(extract_yt_text)
    {
        return Some(text);
    }
    None
}

/// Iteratively traverse an InnerTube browse response (initial or continuation page)
/// to collect `playlistVideoRenderer` entries and the next `continuation` token.
pub fn collect_playlist_page(
    root: &Value,
    seen_ids: &mut HashSet<String>,
    out_tracks: &mut Vec<Track>,
) -> Option<String> {
    let mut stack = vec![root];
    let mut next_continuation: Option<String> = None;

    while let Some(node) = stack.pop() {
        match node {
            Value::Object(map) => {
                if let Some(renderer) = map.get("playlistVideoRenderer") {
                    if let Some(track) = parse_playlist_video_renderer(renderer) {
                        let vid = track.id.clone();
                        if seen_ids.insert(vid) {
                            out_tracks.push(track);
                        }
                    }
                    continue;
                }
                if let Some(cont) = map.get("continuationItemRenderer") {
                    if next_continuation.is_none() {
                        next_continuation = cont
                            .pointer("/continuationEndpoint/continuationCommand/token")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    continue;
                }
                for val in map.values() {
                    if matches!(val, Value::Object(_) | Value::Array(_)) {
                        stack.push(val);
                    }
                }
            }
            Value::Array(arr) => {
                for val in arr.iter().rev() {
                    if matches!(val, Value::Object(_) | Value::Array(_)) {
                        stack.push(val);
                    }
                }
            }
            _ => {}
        }
    }

    next_continuation
}

fn parse_playlist_video_renderer(renderer: &Value) -> Option<Track> {
    let video_id = renderer.get("videoId")?.as_str()?;
    let title = renderer.get("title").and_then(extract_yt_text)?;
    let artist = renderer
        .get("shortBylineText")
        .or_else(|| renderer.get("longBylineText"))
        .and_then(extract_yt_text)
        .unwrap_or_else(|| "Unknown Artist".into());
    let duration_ms = renderer
        .get("lengthSeconds")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| v.as_i64())
        })
        .map(|s| s.saturating_mul(1000))
        .or_else(|| {
            renderer
                .get("lengthText")
                .and_then(extract_yt_text)
                .map(|t| parse_duration_text_ms(&t))
        })
        .unwrap_or(0);
    let thumbnail_url = pick_thumbnail(renderer.pointer("/thumbnail/thumbnails"));

    Some(Track {
        id: format!("yt_{video_id}"),
        source_platform: Platform::YouTube,
        source_url: format!("https://www.youtube.com/watch?v={video_id}"),
        title,
        artist,
        duration_ms,
        thumbnail_url,
        cached_stream_url: None,
        stream_expires_at: None,
        resolved_platform: None,
        resolved_source_url: None,
        is_preview: false,
    })
}

/// Iteratively extract `videoRenderer` search candidates from InnerTube `/search` JSON.
pub fn parse_search_candidates(root: &Value, limit: usize) -> Vec<SearchCandidate> {
    let mut stack = vec![root];
    let mut results = Vec::new();
    let mut seen = HashSet::new();

    while let Some(node) = stack.pop() {
        if results.len() >= limit {
            break;
        }
        match node {
            Value::Object(map) => {
                if let Some(vr) = map.get("videoRenderer") {
                    if let Some(cand) = parse_video_renderer_candidate(vr) {
                        if seen.insert(cand.source_url.clone()) {
                            results.push(cand);
                        }
                    }
                    continue;
                }
                for val in map.values() {
                    if matches!(val, Value::Object(_) | Value::Array(_)) {
                        stack.push(val);
                    }
                }
            }
            Value::Array(arr) => {
                for val in arr.iter().rev() {
                    if matches!(val, Value::Object(_) | Value::Array(_)) {
                        stack.push(val);
                    }
                }
            }
            _ => {}
        }
    }

    results
}

fn parse_video_renderer_candidate(vr: &Value) -> Option<SearchCandidate> {
    let video_id = vr.get("videoId")?.as_str()?;
    let title = vr.get("title").and_then(extract_yt_text)?;
    let artist = vr
        .get("ownerText")
        .or_else(|| vr.get("shortBylineText"))
        .or_else(|| vr.get("longBylineText"))
        .and_then(extract_yt_text)
        .unwrap_or_default();
    let duration_ms = vr
        .get("lengthText")
        .and_then(extract_yt_text)
        .map(|t| parse_duration_text_ms(&t))
        .unwrap_or(0);
    let thumbnail_url = pick_thumbnail(vr.pointer("/thumbnail/thumbnails"));

    Some(SearchCandidate {
        platform: Platform::YouTube,
        source_url: format!("https://www.youtube.com/watch?v={video_id}"),
        title,
        artist,
        duration_ms,
        thumbnail_url,
    })
}

fn extract_yt_text(node: &Value) -> Option<String> {
    if let Some(simple) = node.get("simpleText").and_then(Value::as_str) {
        let trimmed = simple.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(runs) = node.get("runs").and_then(Value::as_array) {
        let joined: String = runs
            .iter()
            .filter_map(|r| r.get("text").and_then(Value::as_str))
            .collect();
        let trimmed = joined.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn parse_duration_text_ms(text: &str) -> i64 {
    let parts: Vec<i64> = text
        .trim()
        .split(':')
        .filter_map(|p| p.trim().parse::<i64>().ok())
        .collect();
    match parts.as_slice() {
        [secs] => secs.saturating_mul(1000),
        [mins, secs] => (mins * 60 + secs).saturating_mul(1000),
        [hours, mins, secs] => (hours * 3600 + mins * 60 + secs).saturating_mul(1000),
        _ => 0,
    }
}

fn pick_thumbnail(node: Option<&Value>) -> Option<String> {
    let arr = node?.as_array()?;
    // Choose a compact thumbnail (first or ~medium) to keep memory footprint low.
    arr.first()
        .and_then(|v| v.get("url"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_video_and_playlist_urls() {
        assert_eq!(
            YouTubeAdapter::parse_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".into())
        );
        assert_eq!(
            YouTubeAdapter::parse_video_id("https://youtu.be/dQw4w9WgXcQ?t=12"),
            Some("dQw4w9WgXcQ".into())
        );
        assert_eq!(
            YouTubeAdapter::parse_video_id("https://www.youtube.com/shorts/abc12345678"),
            Some("abc12345678".into())
        );
        assert_eq!(
            YouTubeAdapter::parse_video_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=PL999"),
            Some("dQw4w9WgXcQ".into())
        );
        assert_eq!(
            YouTubeAdapter::parse_playlist_id("https://www.youtube.com/playlist?list=PL123_abc-45"),
            Some("PL123_abc-45".into())
        );
        assert_eq!(
            YouTubeAdapter::parse_playlist_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL123"),
            Some("PL123".into())
        );
    }

    #[test]
    fn selects_opus_audio_stream_over_m4a_from_player_json() {
        let mock = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "videoId": "dQw4w9WgXcQ",
                "title": "Never Gonna Give You Up",
                "author": "Rick Astley",
                "lengthSeconds": "213",
                "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg" }] }
            },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "itag": 140,
                        "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                        "averageBitrate": 129000,
                        "url": "https://rr1.googlevideo.com/videoplayback?expire=1800000000&itag=140"
                    },
                    {
                        "itag": 251,
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "averageBitrate": 136000,
                        "url": "https://rr1.googlevideo.com/videoplayback?expire=1800000100&itag=251"
                    }
                ]
            }
        });

        let stream = select_best_audio_stream("yt_dQw4w9WgXcQ", "dQw4w9WgXcQ", &mock, "TestUA")
            .expect("should select opus stream");
        assert_eq!(stream.format, StreamFormat::Opus);
        assert_eq!(stream.mime_type, "audio/webm");
        assert_eq!(stream.expires_at, 1_800_000_100);
        assert!(stream.headers.iter().any(|h| h.name == "User-Agent" && h.value == "TestUA"));
    }

    #[test]
    fn collects_playlist_items_and_continuation_token() {
        let mock = json!({
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "playlistVideoListRenderer": {
                                            "contents": [
                                                {
                                                    "playlistVideoRenderer": {
                                                        "videoId": "vid00000001",
                                                        "title": { "runs": [{ "text": "Song One" }] },
                                                        "shortBylineText": { "runs": [{ "text": "Artist One" }] },
                                                        "lengthSeconds": "185"
                                                    }
                                                },
                                                {
                                                    "continuationItemRenderer": {
                                                        "continuationEndpoint": {
                                                            "continuationCommand": {
                                                                "token": "NEXT_PAGE_TOKEN_XYZ"
                                                            }
                                                        }
                                                    }
                                                }
                                            ]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });

        let mut seen = HashSet::new();
        let mut tracks = Vec::new();
        let next = collect_playlist_page(&mock, &mut seen, &mut tracks);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Song One");
        assert_eq!(tracks[0].duration_ms, 185_000);
        assert_eq!(next, Some("NEXT_PAGE_TOKEN_XYZ".into()));
    }

    #[test]
    fn parses_duration_text_correctly() {
        assert_eq!(parse_duration_text_ms("3:45"), 225_000);
        assert_eq!(parse_duration_text_ms("1:02:03"), 3_723_000);
        assert_eq!(parse_duration_text_ms("42"), 42_000);
    }
}
