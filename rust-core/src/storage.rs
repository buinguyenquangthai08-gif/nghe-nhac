use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::error::OmniError;
use crate::http::now_unix_secs;
use crate::models::{
    HttpHeader, Platform, PlaylistSummary, ResolvedStream, StreamFormat, Track, UnifiedPlaylist,
};

/// SQLite storage backed by `rusqlite` with `bundled` SQLite amalgamation.
pub struct Storage {
    conn: Mutex<Connection>,
}

impl Storage {
    pub fn open(db_path: &Path) -> Result<Self, OmniError> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| OmniError::Storage(format!("Failed to create DB dir: {e}")))?;
            }
        }
        let conn = Connection::open(db_path)?;
        let storage = Self {
            conn: Mutex::new(conn),
        };
        storage.init_schema()?;
        Ok(storage)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, OmniError> {
        let conn = Connection::open_in_memory()?;
        let storage = Self {
            conn: Mutex::new(conn),
        };
        storage.init_schema()?;
        Ok(storage)
    }

    fn init_schema(&self) -> Result<(), OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;

        // Conservative memory PRAGMAs tuned for < 60 MB total Android RSS.
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA cache_size = -1024;
            PRAGMA temp_store = FILE;

            CREATE TABLE IF NOT EXISTS playlists (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tracks (
                id TEXT PRIMARY KEY,
                source_platform TEXT NOT NULL,
                source_url TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                duration_ms INTEGER NOT NULL DEFAULT 0,
                thumbnail_url TEXT,
                cached_stream_url TEXT,
                stream_expires_at INTEGER,
                resolved_platform TEXT,
                resolved_source_url TEXT,
                is_preview INTEGER NOT NULL DEFAULT 0,
                stream_format TEXT,
                stream_mime TEXT,
                stream_bitrate_kbps INTEGER NOT NULL DEFAULT 0,
                stream_headers_json TEXT,
                stream_warning TEXT,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS playlist_tracks (
                playlist_id TEXT NOT NULL,
                track_id TEXT NOT NULL,
                position INTEGER NOT NULL,
                added_at INTEGER NOT NULL,
                PRIMARY KEY (playlist_id, track_id),
                FOREIGN KEY (playlist_id) REFERENCES playlists(id) ON DELETE CASCADE,
                FOREIGN KEY (track_id) REFERENCES tracks(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_playlist_tracks_order
                ON playlist_tracks(playlist_id, position);

            CREATE TABLE IF NOT EXISTS kv_cache (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                expires_at INTEGER
            );
            "#,
        )?;

        // Forward-compatible column upgrades if an older DB from Milestone 1 exists locally.
        for sql in [
            "ALTER TABLE tracks ADD COLUMN is_preview INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE tracks ADD COLUMN stream_format TEXT",
            "ALTER TABLE tracks ADD COLUMN stream_mime TEXT",
            "ALTER TABLE tracks ADD COLUMN stream_bitrate_kbps INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE tracks ADD COLUMN stream_headers_json TEXT",
            "ALTER TABLE tracks ADD COLUMN stream_warning TEXT",
        ] {
            let _ = conn.execute(sql, []);
        }
        Ok(())
    }

    pub fn sqlite_version(&self) -> Result<String, OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let ver: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0))?;
        Ok(ver)
    }

    pub fn create_playlist(&self, name: &str) -> Result<PlaylistSummary, OmniError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(OmniError::Storage("Playlist name cannot be empty".into()));
        }
        let id = Uuid::new_v4().to_string();
        let created_at = now_unix_secs();

        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        conn.execute(
            "INSERT INTO playlists (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![id, trimmed, created_at],
        )?;

        Ok(PlaylistSummary {
            id,
            name: trimmed.to_string(),
            created_at,
            track_count: 0,
        })
    }

    pub fn list_playlists(&self) -> Result<Vec<PlaylistSummary>, OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let mut stmt = conn.prepare(
            r#"
            SELECT p.id, p.name, p.created_at, COUNT(pt.track_id) AS track_count
            FROM playlists p
            LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
            GROUP BY p.id
            ORDER BY p.created_at DESC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(PlaylistSummary {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at: row.get(2)?,
                track_count: row.get(3)?,
            })
        })?;

        let mut list = Vec::new();
        for item in rows {
            list.push(item?);
        }
        Ok(list)
    }

    pub fn get_playlist(&self, playlist_id: &str) -> Result<UnifiedPlaylist, OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;

        let (id, name, created_at): (String, String, i64) = conn
            .query_row(
                "SELECT id, name, created_at FROM playlists WHERE id = ?1",
                params![playlist_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| OmniError::NotFound(format!("Playlist {playlist_id}")))?;

        let mut stmt = conn.prepare(
            r#"
            SELECT
                t.id, t.source_platform, t.source_url, t.title, t.artist,
                t.duration_ms, t.thumbnail_url, t.cached_stream_url,
                t.stream_expires_at, t.resolved_platform, t.resolved_source_url,
                t.is_preview
            FROM playlist_tracks pt
            JOIN tracks t ON t.id = pt.track_id
            WHERE pt.playlist_id = ?1
            ORDER BY pt.position ASC
            "#,
        )?;

        let rows = stmt.query_map(params![playlist_id], row_to_track)?;
        let mut tracks = Vec::new();
        for item in rows {
            tracks.push(item?);
        }

        Ok(UnifiedPlaylist {
            id,
            name,
            created_at,
            tracks,
        })
    }

    pub fn rename_playlist(&self, playlist_id: &str, new_name: &str) -> Result<(), OmniError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(OmniError::Storage("Playlist name cannot be empty".into()));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let changed = conn.execute(
            "UPDATE playlists SET name = ?1 WHERE id = ?2",
            params![trimmed, playlist_id],
        )?;
        if changed == 0 {
            return Err(OmniError::NotFound(format!("Playlist {playlist_id}")));
        }
        Ok(())
    }

    pub fn delete_playlist(&self, playlist_id: &str) -> Result<(), OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let changed = conn.execute("DELETE FROM playlists WHERE id = ?1", params![playlist_id])?;
        if changed == 0 {
            return Err(OmniError::NotFound(format!("Playlist {playlist_id}")));
        }
        Ok(())
    }

    /// Upsert a track by `source_url` and return the canonical persisted track ID.
    pub fn upsert_track(&self, track: &Track) -> Result<String, OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let now = now_unix_secs();
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT id FROM tracks WHERE source_url = ?1",
                params![track.source_url],
                |r| r.get(0),
            )
            .optional()?;

        let canonical_id = existing_id.unwrap_or_else(|| {
            if track.id.is_empty() {
                Uuid::new_v4().to_string()
            } else {
                track.id.clone()
            }
        });

        conn.execute(
            r#"
            INSERT INTO tracks (
                id, source_platform, source_url, title, artist, duration_ms,
                thumbnail_url, cached_stream_url, stream_expires_at,
                resolved_platform, resolved_source_url, is_preview, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            ON CONFLICT(source_url) DO UPDATE SET
                title = excluded.title,
                artist = excluded.artist,
                duration_ms = CASE WHEN excluded.duration_ms > 0 THEN excluded.duration_ms ELSE tracks.duration_ms END,
                thumbnail_url = COALESCE(excluded.thumbnail_url, tracks.thumbnail_url),
                cached_stream_url = COALESCE(excluded.cached_stream_url, tracks.cached_stream_url),
                stream_expires_at = COALESCE(excluded.stream_expires_at, tracks.stream_expires_at),
                resolved_platform = COALESCE(excluded.resolved_platform, tracks.resolved_platform),
                resolved_source_url = COALESCE(excluded.resolved_source_url, tracks.resolved_source_url),
                is_preview = excluded.is_preview,
                updated_at = excluded.updated_at
            "#,
            params![
                canonical_id,
                track.source_platform.as_str(),
                track.source_url,
                track.title,
                track.artist,
                track.duration_ms,
                track.thumbnail_url,
                track.cached_stream_url,
                track.stream_expires_at,
                track.resolved_platform.map(|p| p.as_str()),
                track.resolved_source_url,
                if track.is_preview { 1 } else { 0 },
                now,
            ],
        )?;

        Ok(canonical_id)
    }

    pub fn add_tracks_to_playlist(
        &self,
        playlist_id: &str,
        tracks: &[Track],
    ) -> Result<i32, OmniError> {
        let mut added = 0i32;
        for track in tracks {
            let track_id = self.upsert_track(track)?;
            let conn = self
                .conn
                .lock()
                .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
            let max_pos: i32 = conn.query_row(
                "SELECT COALESCE(MAX(position), -1) FROM playlist_tracks WHERE playlist_id = ?1",
                params![playlist_id],
                |r| r.get(0),
            )?;
            let changed = conn.execute(
                r#"
                INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                VALUES (?1, ?2, ?3, ?4)
                "#,
                params![playlist_id, track_id, max_pos + 1, now_unix_secs()],
            )?;
            added += changed as i32;
        }
        Ok(added)
    }

    pub fn remove_track_from_playlist(
        &self,
        playlist_id: &str,
        track_id: &str,
    ) -> Result<(), OmniError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND track_id = ?2",
            params![playlist_id, track_id],
        )?;

        let remaining: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT track_id FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position ASC",
            )?;
            let rows = stmt.query_map(params![playlist_id], |r| r.get(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for (idx, tid) in remaining.iter().enumerate() {
            tx.execute(
                "UPDATE playlist_tracks SET position = ?1 WHERE playlist_id = ?2 AND track_id = ?3",
                params![idx as i32, playlist_id, tid],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn reorder_playlist_tracks(
        &self,
        playlist_id: &str,
        ordered_track_ids: &[String],
    ) -> Result<(), OmniError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let tx = conn.transaction()?;
        for (idx, track_id) in ordered_track_ids.iter().enumerate() {
            tx.execute(
                "UPDATE playlist_tracks SET position = ?1 WHERE playlist_id = ?2 AND track_id = ?3",
                params![idx as i32, playlist_id, track_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_track(&self, track_id: &str) -> Result<Track, OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        conn.query_row(
            r#"
            SELECT
                id, source_platform, source_url, title, artist,
                duration_ms, thumbnail_url, cached_stream_url,
                stream_expires_at, resolved_platform, resolved_source_url,
                is_preview
            FROM tracks WHERE id = ?1
            "#,
            params![track_id],
            row_to_track,
        )
        .optional()?
        .ok_or_else(|| OmniError::NotFound(format!("Track {track_id}")))
    }

    /// Return a still-valid cached [ResolvedStream] if it has at least `min_ttl_secs` remaining.
    pub fn get_cached_stream(
        &self,
        track_id: &str,
        min_ttl_secs: i64,
    ) -> Result<Option<ResolvedStream>, OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let now = now_unix_secs();

        let row: Option<(
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i32,
            Option<String>,
            i32,
            Option<String>,
        )> = conn
            .query_row(
                r#"
                SELECT
                    cached_stream_url, stream_expires_at, resolved_platform,
                    resolved_source_url, stream_format, stream_mime,
                    stream_bitrate_kbps, stream_headers_json, is_preview,
                    stream_warning
                FROM tracks WHERE id = ?1
                "#,
                params![track_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            Some(stream_url),
            Some(expires_at),
            Some(resolved_plat_raw),
            Some(resolved_source_url),
            format_raw,
            mime_raw,
            bitrate_kbps,
            headers_json,
            is_preview_int,
            warning,
        )) = row
        else {
            return Ok(None);
        };

        if stream_url.is_empty() || expires_at <= now + min_ttl_secs {
            return Ok(None);
        }

        let Some(resolved_platform) = Platform::from_db_str(&resolved_plat_raw) else {
            return Ok(None);
        };

        let headers: Vec<HttpHeader> = headers_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        Ok(Some(ResolvedStream {
            track_id: track_id.to_string(),
            stream_url,
            format: format_raw
                .as_deref()
                .map(StreamFormat::from_db_str)
                .unwrap_or(StreamFormat::Unknown),
            mime_type: mime_raw.unwrap_or_else(|| "audio/mp4".into()),
            bitrate_kbps,
            expires_at,
            headers,
            resolved_platform,
            resolved_source_url,
            is_preview: is_preview_int != 0,
            warning,
        }))
    }

    pub fn save_resolved_stream(&self, stream: &ResolvedStream) -> Result<(), OmniError> {
        let headers_json = serde_json::to_string(&stream.headers)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        conn.execute(
            r#"
            UPDATE tracks
            SET cached_stream_url = ?1,
                stream_expires_at = ?2,
                resolved_platform = ?3,
                resolved_source_url = ?4,
                stream_format = ?5,
                stream_mime = ?6,
                stream_bitrate_kbps = ?7,
                stream_headers_json = ?8,
                is_preview = ?9,
                stream_warning = ?10,
                updated_at = ?11
            WHERE id = ?12
            "#,
            params![
                stream.stream_url,
                stream.expires_at,
                stream.resolved_platform.as_str(),
                stream.resolved_source_url,
                stream.format.as_str(),
                stream.mime_type,
                stream.bitrate_kbps,
                headers_json,
                if stream.is_preview { 1 } else { 0 },
                stream.warning,
                now_unix_secs(),
                stream.track_id,
            ],
        )?;
        Ok(())
    }

    pub fn clear_stream_cache(&self, track_id: &str) -> Result<(), OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        conn.execute(
            r#"
            UPDATE tracks
            SET cached_stream_url = NULL,
                stream_expires_at = NULL,
                stream_headers_json = NULL,
                stream_warning = NULL
            WHERE id = ?1
            "#,
            params![track_id],
        )?;
        Ok(())
    }

    pub fn get_kv(&self, key: &str) -> Result<Option<String>, OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let now = now_unix_secs();
        let entry: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT value, expires_at FROM kv_cache WHERE key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        match entry {
            Some((_, Some(exp))) if exp <= now => {
                let _ = conn.execute("DELETE FROM kv_cache WHERE key = ?1", params![key]);
                Ok(None)
            }
            Some((value, _)) => Ok(Some(value)),
            None => Ok(None),
        }
    }

    pub fn set_kv(&self, key: &str, value: &str, ttl_secs: Option<i64>) -> Result<(), OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        let expires_at = ttl_secs.map(|ttl| now_unix_secs() + ttl);
        conn.execute(
            r#"
            INSERT INTO kv_cache (key, value, expires_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                expires_at = excluded.expires_at
            "#,
            params![key, value, expires_at],
        )?;
        Ok(())
    }

    pub fn delete_kv(&self, key: &str) -> Result<(), OmniError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| OmniError::Storage("Database lock poisoned".into()))?;
        conn.execute("DELETE FROM kv_cache WHERE key = ?1", params![key])?;
        Ok(())
    }
}

fn row_to_track(row: &rusqlite::Row<'_>) -> rusqlite::Result<Track> {
    let platform_raw: String = row.get(1)?;
    let resolved_raw: Option<String> = row.get(9)?;
    let is_preview_int: i32 = row.get(11)?;
    Ok(Track {
        id: row.get(0)?,
        source_platform: Platform::from_db_str(&platform_raw).unwrap_or(Platform::YouTube),
        source_url: row.get(2)?,
        title: row.get(3)?,
        artist: row.get(4)?,
        duration_ms: row.get(5)?,
        thumbnail_url: row.get(6)?,
        cached_stream_url: row.get(7)?,
        stream_expires_at: row.get(8)?,
        resolved_platform: resolved_raw.as_deref().and_then(Platform::from_db_str),
        resolved_source_url: row.get(10)?,
        is_preview: is_preview_int != 0,
    })
}
