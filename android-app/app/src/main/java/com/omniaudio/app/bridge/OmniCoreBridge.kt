package com.omniaudio.app.bridge

import android.content.Context
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.omniaudio_core.EngineInfo
import uniffi.omniaudio_core.ImportResult
import uniffi.omniaudio_core.OmniEngine
import uniffi.omniaudio_core.Platform
import uniffi.omniaudio_core.PlaylistSummary
import uniffi.omniaudio_core.ResolvedStream
import uniffi.omniaudio_core.Track
import uniffi.omniaudio_core.UnifiedPlaylist
import java.io.File

/**
 * Thin coroutine wrapper around the UniFFI-generated [OmniEngine] singleton.
 * Keeps all SQLite I/O and Rust network extraction off the Android main thread.
 */
object OmniCoreBridge {
    @Volatile
    private var engineInstance: OmniEngine? = null

    fun initialize(context: Context) {
        if (engineInstance != null) return
        synchronized(this) {
            if (engineInstance != null) return
            val dbFile = File(context.applicationContext.filesDir, "omniaudio.db")
            engineInstance = OmniEngine(dbFile.absolutePath)
        }
    }

    fun engine(): OmniEngine {
        return checkNotNull(engineInstance) {
            "OmniCoreBridge must be initialized in Application.onCreate()"
        }
    }

    suspend fun engineInfo(): EngineInfo = withContext(Dispatchers.IO) {
        engine().engineInfo()
    }

    suspend fun detectPlatform(url: String): Platform = withContext(Dispatchers.IO) {
        engine().detectPlatform(url)
    }

    suspend fun isPlaylistUrl(url: String): Boolean = withContext(Dispatchers.IO) {
        engine().isPlaylistUrl(url)
    }

    suspend fun importUrl(url: String): ImportResult = withContext(Dispatchers.IO) {
        engine().importUrl(url)
    }

    suspend fun importAndMerge(
        url: String,
        playlistId: String? = null,
        newPlaylistName: String? = null,
    ): UnifiedPlaylist = withContext(Dispatchers.IO) {
        engine().importAndMerge(url, playlistId, newPlaylistName)
    }

    suspend fun resolveTrackStream(
        trackId: String,
        forceRefresh: Boolean = false,
    ): ResolvedStream = withContext(Dispatchers.IO) {
        engine().resolveTrackStream(trackId, forceRefresh)
    }

    suspend fun prefetchNextStream(trackId: String): Boolean = withContext(Dispatchers.IO) {
        engine().prefetchNextStream(trackId)
    }

    suspend fun resolveUrlStream(url: String): ResolvedStream = withContext(Dispatchers.IO) {
        engine().resolveUrlStream(url)
    }

    suspend fun invalidateTrackStream(trackId: String) = withContext(Dispatchers.IO) {
        engine().invalidateTrackStream(trackId)
    }

    suspend fun listPlaylists(): List<PlaylistSummary> = withContext(Dispatchers.IO) {
        engine().listPlaylists()
    }

    suspend fun createPlaylist(name: String): PlaylistSummary = withContext(Dispatchers.IO) {
        engine().createPlaylist(name)
    }

    suspend fun getPlaylist(playlistId: String): UnifiedPlaylist = withContext(Dispatchers.IO) {
        engine().getPlaylist(playlistId)
    }

    suspend fun renamePlaylist(playlistId: String, newName: String) = withContext(Dispatchers.IO) {
        engine().renamePlaylist(playlistId, newName)
    }

    suspend fun deletePlaylist(playlistId: String) = withContext(Dispatchers.IO) {
        engine().deletePlaylist(playlistId)
    }

    suspend fun addTracksToPlaylist(playlistId: String, tracks: List<Track>): Int =
        withContext(Dispatchers.IO) {
            engine().addTracksToPlaylist(playlistId, tracks)
        }

    suspend fun removeTrackFromPlaylist(playlistId: String, trackId: String) =
        withContext(Dispatchers.IO) {
            engine().removeTrackFromPlaylist(playlistId, trackId)
        }

    suspend fun reorderPlaylistTracks(playlistId: String, orderedTrackIds: List<String>) =
        withContext(Dispatchers.IO) {
            engine().reorderPlaylistTracks(playlistId, orderedTrackIds)
        }
}
