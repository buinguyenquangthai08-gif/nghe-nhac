package com.omniaudio.app.playback

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import uniffi.omniaudio_core.Platform
import uniffi.omniaudio_core.StreamFormat
import uniffi.omniaudio_core.Track

data class PlaybackUiState(
    val queue: List<Track> = emptyList(),
    val currentIndex: Int = -1,
    val currentTrack: Track? = null,
    val isPlaying: Boolean = false,
    val isBuffering: Boolean = false,
    val isRefreshingStream: Boolean = false,
    val positionMs: Long = 0L,
    val durationMs: Long = 0L,
    val shuffleEnabled: Boolean = false,
    val repeatMode: RepeatMode = RepeatMode.OFF,
    val gameModeAudioFocus: Boolean = false,
    val activeStreamFormat: StreamFormat? = null,
    val activeResolvedPlatform: Platform? = null,
    val activeIsPreview: Boolean = false,
    val warningMessage: String? = null,
    val errorMessage: String? = null,
)

/**
 * Lightweight in-process playback state bus observed by the 3-screen UI.
 * Avoids heavy Parcelable IPC serialization for track queues.
 */
object PlaybackStateHolder {
    private val _state = MutableStateFlow(PlaybackUiState())
    val state: StateFlow<PlaybackUiState> = _state.asStateFlow()

    fun update(transform: (PlaybackUiState) -> PlaybackUiState) {
        _state.update(transform)
    }

    fun clearWarning() {
        _state.update { it.copy(warningMessage = null) }
    }

    fun clearError() {
        _state.update { it.copy(errorMessage = null) }
    }
}
