package com.omniaudio.app.playback

import android.content.Context
import android.content.SharedPreferences

enum class RepeatMode {
    OFF,
    ALL,
    ONE;

    fun next(): RepeatMode = when (this) {
        OFF -> ALL
        ALL -> ONE
        ONE -> OFF
    }
}

/**
 * Lightweight SharedPreferences store for playback behavior toggles.
 */
class PlaybackPreferences(context: Context) {
    private val prefs: SharedPreferences =
        context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    var gameModeAudioFocus: Boolean
        get() = prefs.getBoolean(KEY_GAME_MODE, false)
        set(value) {
            prefs.edit().putBoolean(KEY_GAME_MODE, value).apply()
        }

    var shuffleEnabled: Boolean
        get() = prefs.getBoolean(KEY_SHUFFLE, false)
        set(value) {
            prefs.edit().putBoolean(KEY_SHUFFLE, value).apply()
        }

    var repeatMode: RepeatMode
        get() {
            val raw = prefs.getString(KEY_REPEAT, RepeatMode.OFF.name) ?: RepeatMode.OFF.name
            return runCatching { RepeatMode.valueOf(raw) }.getOrDefault(RepeatMode.OFF)
        }
        set(value) {
            prefs.edit().putString(KEY_REPEAT, value.name).apply()
        }

    companion object {
        private const val PREFS_NAME = "omniaudio_prefs"
        private const val KEY_GAME_MODE = "game_mode_audio_focus"
        private const val KEY_SHUFFLE = "shuffle_enabled"
        private const val KEY_REPEAT = "repeat_mode"
    }
}
