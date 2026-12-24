use std::sync::Arc;

use omniaudio_core::extractors::ExtractorRegistry;
use omniaudio_core::http::HttpClient;
use omniaudio_core::storage::Storage;

fn setup() -> (tokio::runtime::Runtime, ExtractorRegistry, std::path::PathBuf) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("build tokio runtime");
    let http = HttpClient::new().expect("build http client");
    let db_path = std::env::temp_dir().join(format!(
        "omniaudio_live_test_{}.db",
        uuid::Uuid::new_v4()
    ));
    let storage = Arc::new(Storage::open(&db_path).expect("open sqlite"));
    let registry = ExtractorRegistry::new(http, storage);
    (rt, registry, db_path)
}

#[test]
#[ignore = "Live network test for YouTube InnerTube multi-client extractor"]
fn live_youtube_track_and_stream() {
    let (rt, reg, db_path) = setup();
    let url = std::env::var("OMNI_YT_URL")
        .unwrap_or_else(|_| "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string());

    let imported = rt.block_on(reg.parse_url(&url)).expect("YouTube parse_url");
    println!("[YT] Imported: {} ({} track(s))", imported.suggested_playlist_name, imported.tracks.len());
    assert!(!imported.tracks.is_empty());

    let stream = rt
        .block_on(reg.resolve_url_stream(&imported.tracks[0].id, &imported.tracks[0].source_url))
        .expect("YouTube resolve_stream");
    println!(
        "[YT] Stream: {:?} {} kbps, headers={}, url_prefix={}...",
        stream.format,
        stream.bitrate_kbps,
        stream.headers.len(),
        &stream.stream_url[..stream.stream_url.len().min(60)]
    );
    let _ = std::fs::remove_file(db_path);
}

#[test]
#[ignore = "Live network test for SoundCloud client_id scraper and API v2 transcoding"]
fn live_soundcloud_track_and_stream() {
    let (rt, reg, db_path) = setup();
    let url = std::env::var("OMNI_SC_URL")
        .unwrap_or_else(|_| "https://soundcloud.com/forss/flickermood".to_string());

    let imported = rt.block_on(reg.parse_url(&url)).expect("SoundCloud parse_url");
    println!("[SC] Imported: {} ({} track(s)) warnings={:?}", imported.suggested_playlist_name, imported.tracks.len(), imported.warnings);
    assert!(!imported.tracks.is_empty());

    let stream = rt
        .block_on(reg.resolve_url_stream(&imported.tracks[0].id, &imported.tracks[0].source_url))
        .expect("SoundCloud resolve_stream");
    println!(
        "[SC] Stream: {:?} preview={} warning={:?}",
        stream.format, stream.is_preview, stream.warning
    );
    let _ = std::fs::remove_file(db_path);
}

#[test]
#[ignore = "Live network test for TikTok rehydration parser and audio-only stream"]
fn live_tiktok_track_and_stream() {
    let (rt, reg, db_path) = setup();
    let url = match std::env::var("OMNI_TT_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            println!("[TT] Skipping default TikTok URL; set OMNI_TT_URL=<url> to test a live TikTok link.");
            let _ = std::fs::remove_file(db_path);
            return;
        }
    };

    let imported = rt.block_on(reg.parse_url(&url)).expect("TikTok parse_url");
    println!("[TT] Imported: {} ({} track(s))", imported.suggested_playlist_name, imported.tracks.len());
    assert!(!imported.tracks.is_empty());

    let stream = rt
        .block_on(reg.resolve_url_stream(&imported.tracks[0].id, &imported.tracks[0].source_url))
        .expect("TikTok resolve_stream");
    println!(
        "[TT] Stream: {:?} headers={:?}",
        stream.format,
        stream.headers.iter().map(|h| h.name.as_str()).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_file(db_path);
}

#[test]
#[ignore = "Live network test for Spotify embed __NEXT_DATA__ and YT/SC audio bridge"]
fn live_spotify_metadata_bridge() {
    let (rt, reg, db_path) = setup();
    let url = std::env::var("OMNI_SP_URL")
        .unwrap_or_else(|_| "https://open.spotify.com/track/0VjIjW4GlUZAMYd2vXMi3b".to_string());

    let imported = rt.block_on(reg.parse_url(&url)).expect("Spotify parse_url");
    println!(
        "[SP] Imported: '{}' by '{}' ({} ms)",
        imported.tracks[0].title, imported.tracks[0].artist, imported.tracks[0].duration_ms
    );
    assert!(!imported.tracks.is_empty());

    let stream = rt
        .block_on(reg.resolve_track(&imported.tracks[0], false))
        .expect("Spotify audio bridge resolve_track");
    println!(
        "[SP] Bridged via {:?} ({}) -> {:?} {} kbps",
        stream.resolved_platform, stream.resolved_source_url, stream.format, stream.bitrate_kbps
    );
    let _ = std::fs::remove_file(db_path);
}
