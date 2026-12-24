package com.omniaudio.app.ui

import android.content.Context
import android.graphics.drawable.GradientDrawable
import android.widget.TextView
import androidx.core.content.ContextCompat
import com.omniaudio.app.R
import uniffi.omniaudio_core.Platform
import uniffi.omniaudio_core.StreamFormat

object FormatUtils {
    fun platformBadge(platform: Platform): String = when (platform) {
        Platform.YOU_TUBE -> "YTB"
        Platform.SOUND_CLOUD -> "SCL"
        Platform.SPOTIFY -> "SPTF"
        Platform.TIK_TOK -> "TT"
    }

    fun platformDisplayName(platform: Platform): String = when (platform) {
        Platform.YOU_TUBE -> "YouTube"
        Platform.SOUND_CLOUD -> "SoundCloud"
        Platform.SPOTIFY -> "Spotify (Bridge)"
        Platform.TIK_TOK -> "TikTok"
    }

    fun platformColor(context: Context, platform: Platform): Int {
        val colorRes = when (platform) {
            Platform.YOU_TUBE -> R.color.badge_youtube
            Platform.SOUND_CLOUD -> R.color.badge_soundcloud
            Platform.SPOTIFY -> R.color.badge_spotify
            Platform.TIK_TOK -> R.color.badge_tiktok
        }
        return ContextCompat.getColor(context, colorRes)
    }

    fun bindPlatformBadge(badgeView: TextView, platform: Platform) {
        badgeView.text = platformBadge(platform)
        val bg = badgeView.background?.mutate()
        if (bg is GradientDrawable) {
            bg.setColor(platformColor(badgeView.context, platform))
        } else {
            badgeView.setBackgroundColor(platformColor(badgeView.context, platform))
        }
    }

    fun streamFormatLabel(format: StreamFormat): String = when (format) {
        StreamFormat.OPUS -> "OPUS"
        StreamFormat.M4A -> "M4A"
        StreamFormat.MP3 -> "MP3"
        StreamFormat.HLS -> "HLS"
        StreamFormat.UNKNOWN -> "AUDIO"
    }

    fun formatDurationMs(durationMs: Long): String {
        if (durationMs <= 0L) return "--:--"
        val totalSecs = durationMs / 1000L
        val hours = totalSecs / 3600L
        val minutes = (totalSecs % 3600L) / 60L
        val seconds = totalSecs % 60L
        return if (hours > 0L) {
            "%d:%02d:%02d".format(hours, minutes, seconds)
        } else {
            "%d:%02d".format(minutes, seconds)
        }
    }
}
