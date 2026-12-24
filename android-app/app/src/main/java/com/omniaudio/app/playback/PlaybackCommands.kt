package com.omniaudio.app.playback

/**
 * Shared command action strings between UI controllers and [com.omniaudio.app.service.PlaybackService].
 */
object PlaybackCommands {
    const val CMD_SET_GAME_MODE = "com.omniaudio.action.SET_GAME_MODE"
    const val CMD_PLAY_PLAYLIST = "com.omniaudio.action.PLAY_PLAYLIST"
    const val CMD_PLAY_INDEX = "com.omniaudio.action.PLAY_INDEX"
    const val CMD_SET_SHUFFLE = "com.omniaudio.action.SET_SHUFFLE"
    const val CMD_CYCLE_REPEAT = "com.omniaudio.action.CYCLE_REPEAT"

    const val EXTRA_ENABLED = "enabled"
    const val EXTRA_PLAYLIST_ID = "playlist_id"
    const val EXTRA_START_INDEX = "start_index"
}
