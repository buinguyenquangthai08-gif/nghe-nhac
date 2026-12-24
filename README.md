# OmniAudio

Ultra-lightweight unified cross-platform music player for Android powered by a **Rust Core** (`UniFFI` + `rustls-tls` + `rusqlite`) and a **thin native Kotlin shell** with **AndroidX Media3 (ExoPlayer)**.

Supported platforms:
- YouTube (InnerTube `ANDROID` / `IOS` audio-only streams)
- SoundCloud (dynamic public `client_id` + API v2)
- TikTok (video, sound/music, and collection audio-only streams with short-link redirect handling)
- Spotify (metadata-to-audio bridge via YouTube / SoundCloud — no DRM or Premium lock)

## Project Structure

- `rust-core/` — Core data models, SQLite unified playlist persistence, HTTP client (`rustls-tls`), platform extractors, and UniFFI bridge (`omniaudio_core`).
- `android-app/` — Minimalist native Kotlin Android shell (XML Views + ViewBinding, NO Compose/WebView), Media3 ExoPlayer playback service, and R8 shrinking.
- `.github/workflows/build-apk.yml` — Automated cloud build using `cargo-ndk` (`arm64-v8a`) + `uniffi-bindgen` + Gradle APK artifact output.

## Development Status

- [x] **Milestone 1:** Project skeleton, UniFFI bridge, Android shell skeleton, GitHub Actions CI workflow
- [x] **Milestone 2:** 4-platform Rust extractor engine + SQLite playlist CRUD & unit/live tests
- [x] **Milestone 3:** Android `MediaSessionService` + ExoPlayer with custom HTTP headers & Game Mode AudioFocus
- [x] **Milestone 4:** 3-screen minimalist dark UI, R8/release optimization, and CI APK verification

## Local Verification (Rust Core)

```bash
cd rust-core
cargo check
cargo test

# Live network extractor verification (optional env vars: OMNI_YT_URL, OMNI_SC_URL, OMNI_TT_URL, OMNI_SP_URL)
cargo test --test live_extractors -- --ignored --nocapture
```

## Generating Kotlin UniFFI Bindings Locally

```bash
cd rust-core
cargo build --release
cargo run --bin uniffi-bindgen -- generate \
  --library target/release/libomniaudio_core.so \
  --language kotlin \
  --out-dir ../android-app/app/src/main/java
```