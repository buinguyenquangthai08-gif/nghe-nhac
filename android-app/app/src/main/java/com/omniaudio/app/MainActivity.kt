package com.omniaudio.app

import android.Manifest
import android.app.AlertDialog
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.text.Editable
import android.text.TextWatcher
import android.view.View
import android.widget.ArrayAdapter
import android.widget.EditText
import android.widget.SeekBar
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.media3.session.MediaController
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionToken
import androidx.recyclerview.widget.LinearLayoutManager
import com.google.common.util.concurrent.ListenableFuture
import com.omniaudio.app.bridge.OmniCoreBridge
import com.omniaudio.app.databinding.ActivityMainBinding
import com.omniaudio.app.playback.DevicePermissionsHelper
import com.omniaudio.app.playback.PlaybackCommands
import com.omniaudio.app.playback.PlaybackPreferences
import com.omniaudio.app.playback.PlaybackStateHolder
import com.omniaudio.app.playback.PlaybackUiState
import com.omniaudio.app.playback.RepeatMode
import com.omniaudio.app.service.PlaybackService
import com.omniaudio.app.ui.FormatUtils
import com.omniaudio.app.ui.PlaylistChipsAdapter
import com.omniaudio.app.ui.TrackListAdapter
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import uniffi.omniaudio_core.ImportResult
import uniffi.omniaudio_core.PlaylistSummary
import uniffi.omniaudio_core.Track
import uniffi.omniaudio_core.UnifiedPlaylist

/**
 * Minimalist 3-screen OmniAudio host (XML Views + ViewBinding, zero Compose/WebView):
 * Tab 0: Unified Playlists (YTB / SCL / SPTF / TT badges, reorder, delete, shuffle/loop)
 * Tab 1: Import Link (clipboard paste, live platform detect, warnings, create/merge)
 * Tab 2: Now Playing + Queue + Game Mode AudioFocus + OriginOS permission shortcuts
 */
class MainActivity : ComponentActivity() {
    private lateinit var binding: ActivityMainBinding
    private lateinit var preferences: PlaybackPreferences

    private var controllerFuture: ListenableFuture<MediaController>? = null
    private var mediaController: MediaController? = null

    private lateinit var playlistChipsAdapter: PlaylistChipsAdapter
    private lateinit var playlistTracksAdapter: TrackListAdapter
    private lateinit var queueAdapter: TrackListAdapter

    private var playlists: List<PlaylistSummary> = emptyList()
    private var selectedPlaylist: UnifiedPlaylist? = null
    private var pendingImport: ImportResult? = null
    private var detectJob: Job? = null
    private var userSeeking: Boolean = false
    private var suppressGameModeSwitch: Boolean = false

    private val notificationPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { /* no-op */ }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        binding = ActivityMainBinding.inflate(layoutInflater)
        setContentView(binding.root)

        preferences = PlaybackPreferences(applicationContext)
        requestNotificationPermissionIfNeeded()

        setupTabsAndMiniPlayer()
        setupPlaylistsScreen()
        setupImportScreen()
        setupNowPlayingScreen()
        connectMediaController()
        observePlaybackState()
        refreshPlaylists()
    }

    override fun onDestroy() {
        detectJob?.cancel()
        controllerFuture?.let { MediaController.releaseFuture(it) }
        controllerFuture = null
        mediaController = null
        super.onDestroy()
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val granted = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.POST_NOTIFICATIONS
        ) == PackageManager.PERMISSION_GRANTED
        if (!granted) {
            notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    private fun connectMediaController() {
        val token = SessionToken(this, ComponentName(this, PlaybackService::class.java))
        val future = MediaController.Builder(this, token).buildAsync()
        controllerFuture = future
        future.addListener(
            {
                runCatching { future.get() }
                    .onSuccess { controller ->
                        mediaController = controller
                        // Sync persisted Game Mode preference immediately on connect.
                        sendCustomCommand(
                            PlaybackCommands.CMD_SET_GAME_MODE,
                            Bundle().apply {
                                putBoolean(PlaybackCommands.EXTRA_ENABLED, preferences.gameModeAudioFocus)
                            }
                        )
                    }
            },
            ContextCompat.getMainExecutor(this)
        )
    }

    private fun sendCustomCommand(action: String, args: Bundle = Bundle.EMPTY) {
        mediaController?.sendCustomCommand(SessionCommand(action, Bundle.EMPTY), args)
    }

    // ---- Navigation & Mini-Player ----

    private fun setupTabsAndMiniPlayer() {
        binding.navPlaylists.setOnClickListener { switchTab(0) }
        binding.navImport.setOnClickListener { switchTab(1) }
        binding.navNowPlaying.setOnClickListener { switchTab(2) }
        binding.miniInfoArea.setOnClickListener { switchTab(2) }

        binding.miniPrevBtn.setOnClickListener { mediaController?.seekToPreviousMediaItem() }
        binding.miniPlayPauseBtn.setOnClickListener { togglePlayPause() }
        binding.miniNextBtn.setOnClickListener { mediaController?.seekToNextMediaItem() }
    }

    private fun switchTab(index: Int) {
        binding.screenPlaylists.root.visibility = if (index == 0) View.VISIBLE else View.GONE
        binding.screenImport.root.visibility = if (index == 1) View.VISIBLE else View.GONE
        binding.screenNowPlaying.root.visibility = if (index == 2) View.VISIBLE else View.GONE

        val activeColor = ContextCompat.getColor(this, R.color.accent_primary)
        val idleColor = ContextCompat.getColor(this, R.color.text_secondary)
        binding.navPlaylists.setTextColor(if (index == 0) activeColor else idleColor)
        binding.navImport.setTextColor(if (index == 1) activeColor else idleColor)
        binding.navNowPlaying.setTextColor(if (index == 2) activeColor else idleColor)

        if (index == 1) {
            updateImportPlaylistSpinner()
        } else if (index == 0) {
            refreshPlaylists(keepSelectedId = selectedPlaylist?.id)
        }
    }

    private fun togglePlayPause() {
        val controller = mediaController ?: return
        if (controller.isPlaying) {
            controller.pause()
        } else {
            controller.play()
        }
    }

    // ---- Tab 1: Playlists ----

    private fun setupPlaylistsScreen() {
        val p = binding.screenPlaylists

        playlistChipsAdapter = PlaylistChipsAdapter { summary ->
            loadPlaylistDetails(summary.id)
        }
        p.rvPlaylists.layoutManager =
            LinearLayoutManager(this, LinearLayoutManager.HORIZONTAL, false)
        p.rvPlaylists.adapter = playlistChipsAdapter

        playlistTracksAdapter = TrackListAdapter(
            editable = true,
            onClickTrack = { index, _ ->
                val plId = selectedPlaylist?.id ?: return@TrackListAdapter
                sendCustomCommand(
                    PlaybackCommands.CMD_PLAY_PLAYLIST,
                    Bundle().apply {
                        putString(PlaybackCommands.EXTRA_PLAYLIST_ID, plId)
                        putInt(PlaybackCommands.EXTRA_START_INDEX, index)
                    }
                )
            },
            onMoveUp = { index -> moveSelectedTrack(index, index - 1) },
            onMoveDown = { index -> moveSelectedTrack(index, index + 1) },
            onDelete = { _, track -> removeTrackFromSelected(track) },
        )
        p.rvTracks.layoutManager = LinearLayoutManager(this)
        p.rvTracks.adapter = playlistTracksAdapter

        p.btnCreatePlaylist.setOnClickListener { showCreatePlaylistDialog() }
        p.btnRenamePlaylist.setOnClickListener { showRenamePlaylistDialog() }
        p.btnDeletePlaylist.setOnClickListener { showDeletePlaylistDialog() }

        p.btnPlaylistShuffle.setOnClickListener {
            val next = !PlaybackStateHolder.state.value.shuffleEnabled
            preferences.shuffleEnabled = next
            PlaybackStateHolder.update { it.copy(shuffleEnabled = next) }
            sendCustomCommand(
                PlaybackCommands.CMD_SET_SHUFFLE,
                Bundle().apply { putBoolean(PlaybackCommands.EXTRA_ENABLED, next) }
            )
        }

        p.btnPlaylistRepeat.setOnClickListener {
            val next = PlaybackStateHolder.state.value.repeatMode.next()
            preferences.repeatMode = next
            PlaybackStateHolder.update { it.copy(repeatMode = next) }
            sendCustomCommand(PlaybackCommands.CMD_CYCLE_REPEAT)
        }
    }

    private fun refreshPlaylists(keepSelectedId: String? = null) {
        lifecycleScope.launch {
            runCatching { OmniCoreBridge.listPlaylists() }
                .onSuccess { list ->
                    playlists = list
                    val targetId = keepSelectedId?.takeIf { id -> list.any { it.id == id } }
                        ?: list.firstOrNull()?.id
                    playlistChipsAdapter.submit(list, targetId)
                    updateImportPlaylistSpinner()

                    if (targetId != null) {
                        loadPlaylistDetails(targetId)
                    } else {
                        selectedPlaylist = null
                        binding.screenPlaylists.activePlaylistBar.visibility = View.GONE
                        binding.screenPlaylists.emptyTracksText.visibility = View.VISIBLE
                        binding.screenPlaylists.emptyTracksText.setText(R.string.empty_playlists)
                        playlistTracksAdapter.submit(emptyList(), PlaybackStateHolder.state.value.currentTrack?.id)
                    }
                }
                .onFailure { err ->
                    toast("Lỗi đọc playlist: ${err.message}")
                }
        }
    }

    private fun loadPlaylistDetails(playlistId: String) {
        lifecycleScope.launch {
            runCatching { OmniCoreBridge.getPlaylist(playlistId) }
                .onSuccess { playlist ->
                    selectedPlaylist = playlist
                    playlistChipsAdapter.submit(playlists, playlist.id)
                    val p = binding.screenPlaylists
                    p.activePlaylistBar.visibility = View.VISIBLE
                    p.activePlaylistTitle.text = "${playlist.name} (${playlist.tracks.size})"
                    p.emptyTracksText.visibility = if (playlist.tracks.isEmpty()) View.VISIBLE else View.GONE
                    if (playlist.tracks.isEmpty()) {
                        p.emptyTracksText.setText(R.string.empty_tracks)
                    }
                    playlistTracksAdapter.submit(
                        playlist.tracks,
                        PlaybackStateHolder.state.value.currentTrack?.id
                    )
                }
                .onFailure { err ->
                    toast("Không mở được playlist: ${err.message}")
                }
        }
    }

    private fun moveSelectedTrack(fromIdx: Int, toIdx: Int) {
        val pl = selectedPlaylist ?: return
        val mutable = pl.tracks.toMutableList()
        if (fromIdx !in mutable.indices || toIdx !in mutable.indices) return
        val moved = mutable.removeAt(fromIdx)
        mutable.add(toIdx, moved)
        val orderedIds = mutable.map { it.id }

        lifecycleScope.launch {
            runCatching { OmniCoreBridge.reorderPlaylistTracks(pl.id, orderedIds) }
                .onSuccess {
                    selectedPlaylist = pl.copy(tracks = mutable)
                    playlistTracksAdapter.submit(mutable, PlaybackStateHolder.state.value.currentTrack?.id)
                }
                .onFailure { err -> toast("Lỗi đổi thứ tự: ${err.message}") }
        }
    }

    private fun removeTrackFromSelected(track: Track) {
        val pl = selectedPlaylist ?: return
        lifecycleScope.launch {
            runCatching { OmniCoreBridge.removeTrackFromPlaylist(pl.id, track.id) }
                .onSuccess { refreshPlaylists(keepSelectedId = pl.id) }
                .onFailure { err -> toast("Lỗi xóa bài: ${err.message}") }
        }
    }

    private fun showCreatePlaylistDialog() {
        val input = EditText(this).apply {
            hint = getString(R.string.hint_playlist_name)
            setSingleLine(true)
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.btn_create_playlist)
            .setView(input)
            .setPositiveButton(R.string.btn_save) { _, _ ->
                val name = input.text.toString().trim()
                if (name.isEmpty()) return@setPositiveButton
                lifecycleScope.launch {
                    runCatching { OmniCoreBridge.createPlaylist(name) }
                        .onSuccess { created -> refreshPlaylists(keepSelectedId = created.id) }
                        .onFailure { err -> toast("Lỗi tạo playlist: ${err.message}") }
                }
            }
            .setNegativeButton(R.string.btn_cancel, null)
            .show()
    }

    private fun showRenamePlaylistDialog() {
        val pl = selectedPlaylist ?: return
        val input = EditText(this).apply {
            setText(pl.name)
            setSingleLine(true)
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.btn_rename)
            .setView(input)
            .setPositiveButton(R.string.btn_save) { _, _ ->
                val newName = input.text.toString().trim()
                if (newName.isEmpty()) return@setPositiveButton
                lifecycleScope.launch {
                    runCatching { OmniCoreBridge.renamePlaylist(pl.id, newName) }
                        .onSuccess { refreshPlaylists(keepSelectedId = pl.id) }
                        .onFailure { err -> toast("Lỗi đổi tên: ${err.message}") }
                }
            }
            .setNegativeButton(R.string.btn_cancel, null)
            .show()
    }

    private fun showDeletePlaylistDialog() {
        val pl = selectedPlaylist ?: return
        AlertDialog.Builder(this)
            .setTitle("Xóa '${pl.name}'?")
            .setPositiveButton(R.string.btn_delete) { _, _ ->
                lifecycleScope.launch {
                    runCatching { OmniCoreBridge.deletePlaylist(pl.id) }
                        .onSuccess { refreshPlaylists() }
                        .onFailure { err -> toast("Lỗi xóa playlist: ${err.message}") }
                }
            }
            .setNegativeButton(R.string.btn_cancel, null)
            .show()
    }

    // ---- Tab 2: Import Link ----

    private fun setupImportScreen() {
        val i = binding.screenImport

        i.btnPasteClipboard.setOnClickListener {
            val cb = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            val text = cb?.primaryClip?.getItemAt(0)?.coerceToText(this)?.toString()?.trim()
            if (!text.isNullOrEmpty()) {
                i.etImportUrl.setText(text)
            } else {
                toast("Clipboard trống")
            }
        }

        i.etImportUrl.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) = Unit
            override fun afterTextChanged(s: Editable?) {
                val url = s?.toString()?.trim().orEmpty()
                detectJob?.cancel()
                if (url.length < 10) {
                    i.detectedPlatformBadge.visibility = View.GONE
                    i.detectedPlatformLabel.text = ""
                    return
                }
                detectJob = lifecycleScope.launch {
                    delay(200L)
                    runCatching {
                        val plat = OmniCoreBridge.detectPlatform(url)
                        val isPl = OmniCoreBridge.isPlaylistUrl(url)
                        plat to isPl
                    }.onSuccess { (plat, isPl) ->
                        i.detectedPlatformBadge.visibility = View.VISIBLE
                        FormatUtils.bindPlatformBadge(i.detectedPlatformBadge, plat)
                        val kind = if (isPl) "Playlist / Album" else "Bài lẻ / Video"
                        i.detectedPlatformLabel.text =
                            "${FormatUtils.platformDisplayName(plat)} · $kind"
                    }.onFailure {
                        i.detectedPlatformBadge.visibility = View.GONE
                        i.detectedPlatformLabel.text = "Chưa hỗ trợ liên kết này"
                    }
                }
            }
        })

        i.rgImportTarget.setOnCheckedChangeListener { _, checkedId ->
            val createNew = checkedId == R.id.rbCreateNew
            i.etNewPlaylistName.visibility = if (createNew) View.VISIBLE else View.GONE
            i.spTargetPlaylists.visibility = if (createNew) View.GONE else View.VISIBLE
            if (!createNew) updateImportPlaylistSpinner()
        }

        i.btnAnalyzeUrl.setOnClickListener { analyzeImportUrl() }
        i.btnConfirmImport.setOnClickListener { confirmImportMerge() }
    }

    private fun updateImportPlaylistSpinner() {
        val names = playlists.map { "${it.name} (${it.trackCount})" }
        val adapter = ArrayAdapter(this, android.R.layout.simple_spinner_dropdown_item, names)
        binding.screenImport.spTargetPlaylists.adapter = adapter
    }

    private fun analyzeImportUrl() {
        val i = binding.screenImport
        val url = i.etImportUrl.text.toString().trim()
        if (url.isEmpty()) {
            toast(getString(R.string.import_no_url))
            return
        }

        pendingImport = null
        i.importPreviewCard.visibility = View.GONE
        i.importWarningText.visibility = View.GONE
        i.importProgress.visibility = View.VISIBLE
        i.importStatusText.visibility = View.VISIBLE
        i.importStatusText.setText(R.string.import_analyzing)

        lifecycleScope.launch {
            runCatching { OmniCoreBridge.importUrl(url) }
                .onSuccess { result ->
                    pendingImport = result
                    i.importProgress.visibility = View.GONE
                    i.importStatusText.visibility = View.GONE

                    if (result.warnings.isNotEmpty()) {
                        i.importWarningText.visibility = View.VISIBLE
                        i.importWarningText.text = result.warnings.joinToString("\n")
                    }

                    i.importPreviewCard.visibility = View.VISIBLE
                    val badge = FormatUtils.platformBadge(result.sourcePlatform)
                    i.previewSummaryText.text =
                        "[$badge] ${result.suggestedPlaylistName} · ${result.tracks.size} bài"
                    val previewLines = result.tracks.take(6).joinToString("\n") { t ->
                        val tag = if (t.isPreview) " [30s]" else ""
                        "• ${t.title} — ${t.artist} (${FormatUtils.formatDurationMs(t.durationMs)})$tag"
                    }
                    val extra = if (result.tracks.size > 6) {
                        "\n… và ${result.tracks.size - 6} bài khác"
                    } else ""
                    i.previewTracksText.text = previewLines + extra
                    i.etNewPlaylistName.setText(result.suggestedPlaylistName)
                    updateImportPlaylistSpinner()
                }
                .onFailure { err ->
                    i.importProgress.visibility = View.GONE
                    i.importStatusText.visibility = View.VISIBLE
                    i.importStatusText.text = "Lỗi: ${err.message}"
                }
        }
    }

    private fun confirmImportMerge() {
        val result = pendingImport ?: return
        val i = binding.screenImport
        val createNew = i.rbCreateNew.isChecked

        lifecycleScope.launch {
            runCatching {
                val targetId = if (createNew) {
                    val name = i.etNewPlaylistName.text.toString().trim()
                        .ifEmpty { result.suggestedPlaylistName }
                    OmniCoreBridge.createPlaylist(name).id
                } else {
                    val pos = i.spTargetPlaylists.selectedItemPosition
                    playlists.getOrNull(pos)?.id
                        ?: throw IllegalStateException("Chưa có playlist để gộp. Hãy tạo playlist mới.")
                }
                val added = OmniCoreBridge.addTracksToPlaylist(targetId, result.tracks)
                targetId to added
            }.onSuccess { (targetId, added) ->
                pendingImport = null
                i.importPreviewCard.visibility = View.GONE
                i.etImportUrl.setText("")
                toast("Đã nhập $added bài vào playlist!")
                refreshPlaylists(keepSelectedId = targetId)
                switchTab(0)
            }.onFailure { err ->
                toast("Lỗi lưu playlist: ${err.message}")
            }
        }
    }

    // ---- Tab 3: Now Playing & OriginOS Quick Settings ----

    private fun setupNowPlayingScreen() {
        val np = binding.screenNowPlaying

        queueAdapter = TrackListAdapter(
            editable = false,
            onClickTrack = { index, _ ->
                sendCustomCommand(
                    PlaybackCommands.CMD_PLAY_INDEX,
                    Bundle().apply { putInt(PlaybackCommands.EXTRA_START_INDEX, index) }
                )
            }
        )
        np.rvQueue.layoutManager = LinearLayoutManager(this)
        np.rvQueue.adapter = queueAdapter

        np.npBtnPlayPause.setOnClickListener { togglePlayPause() }
        np.npBtnPrev.setOnClickListener { mediaController?.seekToPreviousMediaItem() }
        np.npBtnNext.setOnClickListener { mediaController?.seekToNextMediaItem() }

        np.npBtnShuffle.setOnClickListener {
            val next = !PlaybackStateHolder.state.value.shuffleEnabled
            preferences.shuffleEnabled = next
            PlaybackStateHolder.update { it.copy(shuffleEnabled = next) }
            sendCustomCommand(
                PlaybackCommands.CMD_SET_SHUFFLE,
                Bundle().apply { putBoolean(PlaybackCommands.EXTRA_ENABLED, next) }
            )
        }

        np.npBtnRepeat.setOnClickListener {
            val next = PlaybackStateHolder.state.value.repeatMode.next()
            preferences.repeatMode = next
            PlaybackStateHolder.update { it.copy(repeatMode = next) }
            sendCustomCommand(PlaybackCommands.CMD_CYCLE_REPEAT)
        }

        np.npSeekBar.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(seekBar: SeekBar?, progress: Int, fromUser: Boolean) {
                if (fromUser) {
                    val dur = PlaybackStateHolder.state.value.durationMs
                    if (dur > 0L) {
                        np.npCurrentTime.text = FormatUtils.formatDurationMs((dur * progress) / 1000L)
                    }
                }
            }

            override fun onStartTrackingTouch(seekBar: SeekBar?) {
                userSeeking = true
            }

            override fun onStopTrackingTouch(seekBar: SeekBar?) {
                userSeeking = false
                val dur = PlaybackStateHolder.state.value.durationMs
                val pct = seekBar?.progress ?: 0
                if (dur > 0L) {
                    mediaController?.seekTo((dur * pct) / 1000L)
                }
            }
        })

        suppressGameModeSwitch = true
        np.switchGameMode.isChecked = preferences.gameModeAudioFocus
        suppressGameModeSwitch = false

        np.switchGameMode.setOnCheckedChangeListener { _, isChecked ->
            if (suppressGameModeSwitch) return@setOnCheckedChangeListener
            preferences.gameModeAudioFocus = isChecked
            PlaybackStateHolder.update { it.copy(gameModeAudioFocus = isChecked) }
            sendCustomCommand(
                PlaybackCommands.CMD_SET_GAME_MODE,
                Bundle().apply { putBoolean(PlaybackCommands.EXTRA_ENABLED, isChecked) }
            )
        }

        np.btnBatterySettings.setOnClickListener {
            if (DevicePermissionsHelper.isIgnoringBatteryOptimizations(this)) {
                toast(getString(R.string.battery_already_ignored))
            }
            runCatching {
                startActivity(DevicePermissionsHelper.createBatteryOptimizationIntent(this))
            }.onFailure {
                toast("Không mở được cài đặt pin")
            }
        }

        np.btnAutostartSettings.setOnClickListener {
            runCatching {
                startActivity(DevicePermissionsHelper.createAutoStartIntent(this))
            }.onFailure {
                toast("Không mở được cài đặt tự khởi chạy")
            }
        }
    }

    // ---- Reactive UI Observer ----

    private fun observePlaybackState() {
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                PlaybackStateHolder.state.collect { state ->
                    renderPlaybackState(state)
                }
            }
        }
    }

    private fun renderPlaybackState(state: PlaybackUiState) {
        val track = state.currentTrack
        val activeColor = ContextCompat.getColor(this, R.color.accent_primary)
        val idleColor = ContextCompat.getColor(this, R.color.text_secondary)

        // Mini-Player
        if (track != null) {
            binding.miniPlayerBar.visibility = View.VISIBLE
            FormatUtils.bindPlatformBadge(binding.miniBadge, track.sourcePlatform)
            binding.miniTitle.text = track.title
            binding.miniArtist.text = track.artist
            binding.miniPlayPauseBtn.text = if (state.isPlaying) "⏸" else "▶"
        } else {
            binding.miniPlayerBar.visibility = View.GONE
        }

        // Playlists tab shuffle/repeat buttons
        val p = binding.screenPlaylists
        p.btnPlaylistShuffle.setText(if (state.shuffleEnabled) R.string.shuffle_on else R.string.shuffle_off)
        p.btnPlaylistShuffle.setTextColor(if (state.shuffleEnabled) activeColor else idleColor)
        p.btnPlaylistRepeat.setText(
            when (state.repeatMode) {
                RepeatMode.OFF -> R.string.repeat_off
                RepeatMode.ALL -> R.string.repeat_all
                RepeatMode.ONE -> R.string.repeat_one
            }
        )
        p.btnPlaylistRepeat.setTextColor(if (state.repeatMode != RepeatMode.OFF) activeColor else idleColor)

        selectedPlaylist?.let { pl ->
            playlistTracksAdapter.submit(pl.tracks, track?.id)
        }

        // Now Playing tab
        val np = binding.screenNowPlaying
        if (track != null) {
            np.npBadge.visibility = View.VISIBLE
            FormatUtils.bindPlatformBadge(np.npBadge, track.sourcePlatform)
            np.npPreviewChip.visibility = if (state.activeIsPreview || track.isPreview) View.VISIBLE else View.GONE
            val fmt = state.activeStreamFormat?.let(FormatUtils::streamFormatLabel).orEmpty()
            val bridge = state.activeResolvedPlatform?.takeIf { it != track.sourcePlatform }
                ?.let { " → ${FormatUtils.platformBadge(it)}" }.orEmpty()
            np.npStreamMeta.text = if (fmt.isNotEmpty()) "$fmt$bridge" else bridge.trim()
            np.npTitle.text = track.title
            np.npArtist.text = track.artist
        } else {
            np.npBadge.visibility = View.GONE
            np.npPreviewChip.visibility = View.GONE
            np.npStreamMeta.text = ""
            np.npTitle.setText(R.string.nothing_playing)
            np.npArtist.text = ""
        }

        val bannerText = when {
            state.isRefreshingStream -> getString(R.string.refreshing_stream)
            !state.errorMessage.isNullOrBlank() -> state.errorMessage
            !state.warningMessage.isNullOrBlank() -> state.warningMessage
            else -> null
        }
        if (bannerText != null) {
            np.npWarningBanner.visibility = View.VISIBLE
            np.npWarningBanner.text = bannerText
        } else {
            np.npWarningBanner.visibility = View.GONE
        }

        if (!userSeeking) {
            np.npCurrentTime.text = FormatUtils.formatDurationMs(state.positionMs)
            np.npTotalTime.text = FormatUtils.formatDurationMs(state.durationMs)
            np.npSeekBar.progress = if (state.durationMs > 0L) {
                ((state.positionMs * 1000L) / state.durationMs).toInt().coerceIn(0, 1000)
            } else 0
        }

        np.npBtnPlayPause.text = if (state.isPlaying) "⏸" else "▶"
        np.npBtnShuffle.setTextColor(if (state.shuffleEnabled) activeColor else idleColor)
        np.npBtnRepeat.text = if (state.repeatMode == RepeatMode.ONE) "↻1" else "↻"
        np.npBtnRepeat.setTextColor(if (state.repeatMode != RepeatMode.OFF) activeColor else idleColor)

        if (np.switchGameMode.isChecked != state.gameModeAudioFocus) {
            suppressGameModeSwitch = true
            np.switchGameMode.isChecked = state.gameModeAudioFocus
            suppressGameModeSwitch = false
        }

        np.emptyQueueText.visibility = if (state.queue.isEmpty()) View.VISIBLE else View.GONE
        queueAdapter.submit(state.queue, track?.id)
    }

    private fun toast(message: String) {
        Toast.makeText(this, message, Toast.LENGTH_SHORT).show()
    }
}
