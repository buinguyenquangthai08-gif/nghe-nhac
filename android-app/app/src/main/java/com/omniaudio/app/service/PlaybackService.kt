package com.omniaudio.app.service

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionResult
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.omniaudio.app.bridge.OmniCoreBridge
import com.omniaudio.app.playback.PerTrackHttpDataSourceFactory
import com.omniaudio.app.playback.PlaybackCommands
import com.omniaudio.app.playback.PlaybackPreferences
import com.omniaudio.app.playback.PlaybackQueueManager
import com.omniaudio.app.playback.PlaybackStateHolder
import com.omniaudio.app.playback.RepeatMode
import com.omniaudio.app.playback.StreamHeaderRegistry
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import uniffi.omniaudio_core.ResolvedStream
import uniffi.omniaudio_core.StreamFormat
import uniffi.omniaudio_core.Track

/**
 * Ultra-low-RAM background playback service built on AndroidX Media3 (ExoPlayer).
 *
 * Key architecture guarantees:
 * - Isolated HTTP headers per stream (never leaks TikTok Cookie/Referer to other platforms).
 * - Audio-only DefaultLoadControl capped at 3 MB target buffer + video track disabled.
 * - Automatic stream refresh on HTTP 403/404/410 (up to 2 retries per track, preserving position).
 * - Next-track pre-fetching respecting Shuffle and Repeat modes.
 * - Hot-toggleable Game Mode AudioFocus (coexist with game audio vs standard focus).
 * - Survives task removal on Chinese ROMs (OriginOS) while playing; stops cleanly when paused.
 */
@OptIn(UnstableApi::class)
class PlaybackService : MediaSessionService() {
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    private lateinit var preferences: PlaybackPreferences
    private val headerRegistry = StreamHeaderRegistry()
    private val queueManager = PlaybackQueueManager()

    private lateinit var exoPlayer: ExoPlayer
    private var mediaSession: MediaSession? = null

    private var activeLoadJob: Job? = null
    private var prefetchJob: Job? = null
    private var tickerJob: Job? = null

    private var activeGeneration: Long = 0L
    private var prefetchedTrackId: String? = null
    private val retryCounts = HashMap<String, Int>()
    private var consecutiveSkips: Int = 0

    private val musicAudioAttributes = AudioAttributes.Builder()
        .setUsage(C.USAGE_MEDIA)
        .setContentType(C.AUDIO_CONTENT_TYPE_MUSIC)
        .build()

    override fun onCreate() {
        super.onCreate()
        OmniCoreBridge.initialize(applicationContext)
        preferences = PlaybackPreferences(applicationContext)

        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(
                /* minBufferMs = */ 15_000,
                /* maxBufferMs = */ 30_000,
                /* bufferForPlaybackMs = */ 2_000,
                /* bufferForPlaybackAfterRebufferMs = */ 4_000,
            )
            .setTargetBufferBytes(AUDIO_TARGET_BUFFER_BYTES)
            .setPrioritizeTimeOverSizeThresholds(false)
            .setBackBuffer(/* backBufferDurationMs = */ 5_000, /* retainBackBufferFromKeyframe = */ false)
            .build()

        val dataSourceFactory = PerTrackHttpDataSourceFactory(headerRegistry)
        val mediaSourceFactory = DefaultMediaSourceFactory(dataSourceFactory)

        exoPlayer = ExoPlayer.Builder(this)
            .setMediaSourceFactory(mediaSourceFactory)
            .setLoadControl(loadControl)
            .setAudioAttributes(musicAudioAttributes, /* handleAudioFocus = */ !preferences.gameModeAudioFocus)
            .setHandleAudioBecomingNoisy(true)
            .build()

        // Keep CPU & Wi-Fi active strictly while playing; auto-released on pause/idle.
        exoPlayer.setWakeMode(C.WAKE_MODE_NETWORK)

        // Never allocate video decoders or buffers even on container fallback streams (e.g. TikTok MP4).
        exoPlayer.trackSelectionParameters = exoPlayer.trackSelectionParameters
            .buildUpon()
            .setTrackTypeDisabled(C.TRACK_TYPE_VIDEO, true)
            .build()

        exoPlayer.addListener(playerListener)

        queueManager.setShuffle(preferences.shuffleEnabled)
        queueManager.setRepeat(preferences.repeatMode)

        PlaybackStateHolder.update {
            it.copy(
                shuffleEnabled = preferences.shuffleEnabled,
                repeatMode = preferences.repeatMode,
                gameModeAudioFocus = preferences.gameModeAudioFocus,
            )
        }

        val forwardingPlayer = OmniForwardingPlayer(exoPlayer)
        mediaSession = MediaSession.Builder(this, forwardingPlayer)
            .setCallback(sessionCallback)
            .build()
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession? {
        return mediaSession
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        val isActivelyPlaying = exoPlayer.playWhenReady &&
            exoPlayer.playbackState != Player.STATE_IDLE &&
            exoPlayer.playbackState != Player.STATE_ENDED &&
            !queueManager.isEmpty()

        if (!isActivelyPlaying) {
            stopSelf()
        }
        // When actively playing, keep the foreground MediaSessionService alive (OriginOS survival).
    }

    override fun onDestroy() {
        stopPositionTicker()
        activeLoadJob?.cancel()
        prefetchJob?.cancel()
        serviceScope.cancel()
        headerRegistry.clear()

        mediaSession?.run {
            release()
            mediaSession = null
        }
        exoPlayer.removeListener(playerListener)
        exoPlayer.release()
        super.onDestroy()
    }

    fun applyGameMode(enabled: Boolean) {
        preferences.gameModeAudioFocus = enabled
        // Game Mode ON => do NOT request/abandon AudioFocus so music coexists with game audio.
        exoPlayer.setAudioAttributes(musicAudioAttributes, /* handleAudioFocus = */ !enabled)
        PlaybackStateHolder.update { it.copy(gameModeAudioFocus = enabled) }
    }

    fun loadAndPlayPlaylist(playlistId: String, startIndex: Int = 0) {
        serviceScope.launch {
            runCatching { OmniCoreBridge.getPlaylist(playlistId) }
                .onSuccess { playlist ->
                    if (playlist.tracks.isEmpty()) {
                        PlaybackStateHolder.update {
                            it.copy(warningMessage = "Playlist '${playlist.name}' is empty.")
                        }
                        return@onSuccess
                    }
                    retryCounts.clear()
                    consecutiveSkips = 0
                    prefetchedTrackId = null
                    queueManager.loadQueue(
                        newTracks = playlist.tracks,
                        startIndex = startIndex,
                        shuffle = preferences.shuffleEnabled,
                        repeat = preferences.repeatMode,
                    )
                    syncQueueState()
                    playCurrentTrack(forceRefresh = false, resumePositionMs = 0L)
                }
                .onFailure { err ->
                    PlaybackStateHolder.update {
                        it.copy(errorMessage = err.message ?: "Failed to load playlist")
                    }
                }
        }
    }

    fun playQueueIndex(index: Int) {
        val target = queueManager.jumpToTrackIndex(index) ?: return
        retryCounts.remove(target.id)
        consecutiveSkips = 0
        syncQueueState()
        playCurrentTrack(forceRefresh = false, resumePositionMs = 0L)
    }

    fun setShuffleEnabled(enabled: Boolean) {
        preferences.shuffleEnabled = enabled
        queueManager.setShuffle(enabled)
        prefetchedTrackId = null
        syncQueueState()
        maybePrefetchNextTrack()
    }

    fun cycleRepeatMode() {
        val next = queueManager.cycleRepeat()
        preferences.repeatMode = next
        prefetchedTrackId = null
        syncQueueState()
        maybePrefetchNextTrack()
    }

    private fun skipNext(ignoreRepeatOne: Boolean) {
        val next = queueManager.moveNext(ignoreRepeatOne = ignoreRepeatOne)
        if (next == null) {
            exoPlayer.stop()
            stopPositionTicker()
            PlaybackStateHolder.update { it.copy(isPlaying = false, isBuffering = false) }
            return
        }
        retryCounts.remove(next.id)
        syncQueueState()
        playCurrentTrack(forceRefresh = false, resumePositionMs = 0L)
    }

    private fun skipPrevious() {
        val prev = queueManager.movePrevious() ?: return
        retryCounts.remove(prev.id)
        consecutiveSkips = 0
        syncQueueState()
        playCurrentTrack(forceRefresh = false, resumePositionMs = 0L)
    }

    private fun playCurrentTrack(forceRefresh: Boolean, resumePositionMs: Long) {
        val track = queueManager.currentTrack() ?: return
        val generation = ++activeGeneration
        activeLoadJob?.cancel()

        PlaybackStateHolder.update {
            it.copy(
                currentTrack = track,
                currentIndex = queueManager.currentTrackIndex(),
                isBuffering = true,
                isRefreshingStream = forceRefresh,
                errorMessage = null,
                durationMs = track.durationMs.coerceAtLeast(0L),
                positionMs = resumePositionMs,
            )
        }

        activeLoadJob = serviceScope.launch {
            try {
                val stream = OmniCoreBridge.resolveTrackStream(
                    trackId = track.id,
                    forceRefresh = forceRefresh,
                )
                if (generation != activeGeneration) return@launch

                applyResolvedStream(track, stream, resumePositionMs)
            } catch (ce: CancellationException) {
                throw ce
            } catch (err: Exception) {
                if (generation != activeGeneration) return@launch
                handleResolutionFailure(track, err)
            }
        }
    }

    private fun applyResolvedStream(
        track: Track,
        stream: ResolvedStream,
        resumePositionMs: Long,
    ) {
        // Replace active HTTP headers strictly for this stream before preparing ExoPlayer.
        headerRegistry.setActiveStream(stream.streamUrl, stream.headers)

        val mimeType = resolveMediaMimeType(stream)
        val metadataBuilder = MediaMetadata.Builder()
            .setTitle(track.title)
            .setArtist(track.artist)
            .setDisplayTitle(track.title)
        track.thumbnailUrl?.takeIf { it.isNotBlank() }?.let { thumb ->
            metadataBuilder.setArtworkUri(Uri.parse(thumb))
        }

        val mediaItemBuilder = MediaItem.Builder()
            .setMediaId(track.id)
            .setUri(stream.streamUrl)
            .setMediaMetadata(metadataBuilder.build())
        if (!mimeType.isNullOrBlank()) {
            mediaItemBuilder.setMimeType(mimeType)
        }

        val mediaItem = mediaItemBuilder.build()
        exoPlayer.setMediaItem(mediaItem, resumePositionMs.coerceAtLeast(0L))
        exoPlayer.prepare()
        exoPlayer.playWhenReady = true

        PlaybackStateHolder.update {
            it.copy(
                isRefreshingStream = false,
                activeStreamFormat = stream.format,
                activeResolvedPlatform = stream.resolvedPlatform,
                activeIsPreview = stream.isPreview,
                warningMessage = stream.warning,
            )
        }
    }

    private fun handleResolutionFailure(track: Track, error: Exception) {
        val currentRetries = retryCounts[track.id] ?: 0
        if (currentRetries < MAX_REFRESH_RETRIES) {
            retryCounts[track.id] = currentRetries + 1
            PlaybackStateHolder.update {
                it.copy(
                    isRefreshingStream = true,
                    warningMessage = "Retrying '${track.title}' (${currentRetries + 1}/$MAX_REFRESH_RETRIES)…",
                )
            }
            playCurrentTrack(forceRefresh = true, resumePositionMs = 0L)
            return
        }

        skipDeadTrack(
            track = track,
            reason = error.message ?: "Stream unavailable",
        )
    }

    private fun skipDeadTrack(track: Track, reason: String) {
        retryCounts.remove(track.id)
        consecutiveSkips += 1
        PlaybackStateHolder.update {
            it.copy(
                isRefreshingStream = false,
                warningMessage = "Skipped '${track.title}': $reason",
            )
        }

        if (consecutiveSkips >= queueManager.size()) {
            // Stop cleanly instead of spinning endlessly if every track in queue failed.
            consecutiveSkips = 0
            exoPlayer.stop()
            stopPositionTicker()
            PlaybackStateHolder.update {
                it.copy(
                    isPlaying = false,
                    isBuffering = false,
                    errorMessage = "Unable to play tracks in current queue.",
                )
            }
            return
        }

        skipNext(ignoreRepeatOne = true)
    }

    private fun maybePrefetchNextTrack() {
        val current = queueManager.currentTrack() ?: return
        val next = queueManager.peekNext() ?: return
        if (next.id == current.id || next.id == prefetchedTrackId) return

        prefetchedTrackId = next.id
        prefetchJob?.cancel()
        prefetchJob = serviceScope.launch {
            runCatching { OmniCoreBridge.prefetchNextStream(next.id) }
        }
    }

    private fun isRefreshableHttpError(error: PlaybackException): Boolean {
        var cause: Throwable? = error.cause
        var depth = 0
        while (cause != null && depth < 6) {
            if (cause is HttpDataSource.InvalidResponseCodeException) {
                return cause.responseCode in REFRESHABLE_HTTP_CODES
            }
            cause = cause.cause
            depth += 1
        }
        return error.errorCode == PlaybackException.ERROR_CODE_IO_BAD_HTTP_STATUS
    }

    private fun resolveMediaMimeType(stream: ResolvedStream): String? {
        return when (stream.format) {
            StreamFormat.HLS -> MimeTypes.APPLICATION_M3U8
            StreamFormat.OPUS -> MimeTypes.AUDIO_WEBM
            StreamFormat.M4A -> MimeTypes.AUDIO_MP4
            StreamFormat.MP3 -> MimeTypes.AUDIO_MPEG
            StreamFormat.UNKNOWN -> stream.mimeType.takeIf { it.isNotBlank() }
        }
    }

    private fun syncQueueState() {
        PlaybackStateHolder.update {
            it.copy(
                queue = queueManager.snapshot(),
                currentIndex = queueManager.currentTrackIndex(),
                currentTrack = queueManager.currentTrack(),
                shuffleEnabled = queueManager.shuffleEnabled,
                repeatMode = queueManager.repeatMode,
            )
        }
    }

    private fun startPositionTicker() {
        if (tickerJob?.isActive == true) return
        tickerJob = serviceScope.launch {
            while (isActive && exoPlayer.isPlaying) {
                val duration = exoPlayer.duration.takeIf { it > 0L && it != C.TIME_UNSET }
                    ?: queueManager.currentTrack()?.durationMs?.coerceAtLeast(0L)
                    ?: 0L
                PlaybackStateHolder.update {
                    it.copy(
                        positionMs = exoPlayer.currentPosition.coerceAtLeast(0L),
                        durationMs = duration,
                    )
                }
                delay(POSITION_POLL_INTERVAL_MS)
            }
        }
    }

    private fun stopPositionTicker() {
        tickerJob?.cancel()
        tickerJob = null
    }

    private val playerListener = object : Player.Listener {
        override fun onIsPlayingChanged(isPlaying: Boolean) {
            PlaybackStateHolder.update { it.copy(isPlaying = isPlaying) }
            if (isPlaying) {
                consecutiveSkips = 0
                queueManager.currentTrack()?.let { retryCounts.remove(it.id) }
                startPositionTicker()
                maybePrefetchNextTrack()
            } else {
                stopPositionTicker()
            }
        }

        override fun onPlaybackStateChanged(playbackState: Int) {
            when (playbackState) {
                Player.STATE_BUFFERING -> {
                    PlaybackStateHolder.update { it.copy(isBuffering = true) }
                }
                Player.STATE_READY -> {
                    val dur = exoPlayer.duration.takeIf { it > 0L && it != C.TIME_UNSET }
                        ?: queueManager.currentTrack()?.durationMs?.coerceAtLeast(0L)
                        ?: 0L
                    PlaybackStateHolder.update {
                        it.copy(isBuffering = false, durationMs = dur)
                    }
                    if (exoPlayer.playWhenReady) {
                        maybePrefetchNextTrack()
                    }
                }
                Player.STATE_ENDED -> {
                    stopPositionTicker()
                    skipNext(ignoreRepeatOne = false)
                }
                Player.STATE_IDLE -> {
                    stopPositionTicker()
                    PlaybackStateHolder.update { it.copy(isBuffering = false, isPlaying = false) }
                }
            }
        }

        override fun onPlayerError(error: PlaybackException) {
            stopPositionTicker()
            val track = queueManager.currentTrack() ?: return
            val resumePos = exoPlayer.currentPosition.coerceAtLeast(0L)

            if (isRefreshableHttpError(error)) {
                val retries = retryCounts[track.id] ?: 0
                if (retries < MAX_REFRESH_RETRIES) {
                    retryCounts[track.id] = retries + 1
                    PlaybackStateHolder.update {
                        it.copy(
                            isRefreshingStream = true,
                            warningMessage = "Stream expired, refreshing '${track.title}' (${retries + 1}/$MAX_REFRESH_RETRIES)…",
                        )
                    }
                    playCurrentTrack(forceRefresh = true, resumePositionMs = resumePos)
                    return
                }
            }

            skipDeadTrack(
                track = track,
                reason = error.errorCodeName,
            )
        }
    }

    private val sessionCallback = object : MediaSession.Callback {
        override fun onConnect(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
        ): MediaSession.ConnectionResult {
            val sessionCommands = MediaSession.ConnectionResult.DEFAULT_SESSION_COMMANDS.buildUpon()
                .add(SessionCommand(PlaybackCommands.CMD_SET_GAME_MODE, Bundle.EMPTY))
                .add(SessionCommand(PlaybackCommands.CMD_PLAY_PLAYLIST, Bundle.EMPTY))
                .add(SessionCommand(PlaybackCommands.CMD_PLAY_INDEX, Bundle.EMPTY))
                .add(SessionCommand(PlaybackCommands.CMD_SET_SHUFFLE, Bundle.EMPTY))
                .add(SessionCommand(PlaybackCommands.CMD_CYCLE_REPEAT, Bundle.EMPTY))
                .build()

            return MediaSession.ConnectionResult.AcceptedResultBuilder(session)
                .setAvailableSessionCommands(sessionCommands)
                .build()
        }

        override fun onCustomCommand(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            customCommand: SessionCommand,
            args: Bundle,
        ): ListenableFuture<SessionResult> {
            when (customCommand.customAction) {
                PlaybackCommands.CMD_SET_GAME_MODE -> {
                    applyGameMode(args.getBoolean(PlaybackCommands.EXTRA_ENABLED, false))
                }
                PlaybackCommands.CMD_PLAY_PLAYLIST -> {
                    val playlistId = args.getString(PlaybackCommands.EXTRA_PLAYLIST_ID).orEmpty()
                    val startIndex = args.getInt(PlaybackCommands.EXTRA_START_INDEX, 0)
                    if (playlistId.isNotBlank()) {
                        loadAndPlayPlaylist(playlistId, startIndex)
                    }
                }
                PlaybackCommands.CMD_PLAY_INDEX -> {
                    playQueueIndex(args.getInt(PlaybackCommands.EXTRA_START_INDEX, 0))
                }
                PlaybackCommands.CMD_SET_SHUFFLE -> {
                    setShuffleEnabled(args.getBoolean(PlaybackCommands.EXTRA_ENABLED, false))
                }
                PlaybackCommands.CMD_CYCLE_REPEAT -> {
                    cycleRepeatMode()
                }
                else -> return Futures.immediateFuture(
                    SessionResult(SessionResult.RESULT_ERROR_NOT_SUPPORTED)
                )
            }
            return Futures.immediateFuture(SessionResult(SessionResult.RESULT_SUCCESS))
        }
    }

    /**
     * Exposes Next/Previous hardware & lockscreen commands even though ExoPlayer loads
     * one isolated [MediaItem] at a time to enforce fresh signed URLs and header isolation.
     */
    private inner class OmniForwardingPlayer(player: Player) : ForwardingPlayer(player) {
        override fun getAvailableCommands(): Player.Commands {
            return super.getAvailableCommands().buildUpon()
                .add(Player.COMMAND_SEEK_TO_NEXT)
                .add(Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM)
                .add(Player.COMMAND_SEEK_TO_PREVIOUS)
                .add(Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM)
                .build()
        }

        override fun isCommandAvailable(command: Int): Boolean {
            return when (command) {
                Player.COMMAND_SEEK_TO_NEXT, Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM ->
                    queueManager.hasNext()
                Player.COMMAND_SEEK_TO_PREVIOUS, Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM ->
                    queueManager.hasPrevious()
                else -> super.isCommandAvailable(command)
            }
        }

        override fun hasNextMediaItem(): Boolean = queueManager.hasNext()

        override fun hasPreviousMediaItem(): Boolean = queueManager.hasPrevious()

        override fun seekToNext() {
            skipNext(ignoreRepeatOne = true)
        }

        override fun seekToNextMediaItem() {
            skipNext(ignoreRepeatOne = true)
        }

        override fun seekToPrevious() {
            if (currentPosition > PREVIOUS_RESTART_THRESHOLD_MS) {
                seekTo(0L)
            } else {
                skipPrevious()
            }
        }

        override fun seekToPreviousMediaItem() {
            if (currentPosition > PREVIOUS_RESTART_THRESHOLD_MS) {
                seekTo(0L)
            } else {
                skipPrevious()
            }
        }
    }

    companion object {
        private const val AUDIO_TARGET_BUFFER_BYTES = 3 * 1024 * 1024 // 3 MB ceiling
        private const val MAX_REFRESH_RETRIES = 2
        private const val POSITION_POLL_INTERVAL_MS = 500L
        private const val PREVIOUS_RESTART_THRESHOLD_MS = 3_000L
        private val REFRESHABLE_HTTP_CODES = setOf(403, 404, 410)
    }
}
