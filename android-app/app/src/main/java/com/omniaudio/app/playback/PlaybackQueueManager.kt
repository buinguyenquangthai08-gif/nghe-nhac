package com.omniaudio.app.playback

import uniffi.omniaudio_core.Track
import kotlin.random.Random

/**
 * Pure Kotlin queue manager handling unified multi-platform playlists,
 * deterministic Shuffle order, and Repeat (OFF / ALL / ONE).
 */
class PlaybackQueueManager(
    private val random: Random = Random.Default,
) {
    private val tracks = ArrayList<Track>()
    private val order = ArrayList<Int>()
    private var orderCursor: Int = -1

    var shuffleEnabled: Boolean = false
        private set

    var repeatMode: RepeatMode = RepeatMode.OFF
        private set

    fun isEmpty(): Boolean = tracks.isEmpty()

    fun size(): Int = tracks.size

    fun snapshot(): List<Track> = tracks.toList()

    fun currentTrackIndex(): Int {
        if (orderCursor !in order.indices) return -1
        return order[orderCursor]
    }

    fun currentTrack(): Track? {
        val idx = currentTrackIndex()
        return tracks.getOrNull(idx)
    }

    fun loadQueue(
        newTracks: List<Track>,
        startIndex: Int = 0,
        shuffle: Boolean = shuffleEnabled,
        repeat: RepeatMode = repeatMode,
    ): Track? {
        tracks.clear()
        tracks.addAll(newTracks)
        shuffleEnabled = shuffle
        repeatMode = repeat

        if (tracks.isEmpty()) {
            order.clear()
            orderCursor = -1
            return null
        }

        val clampedStart = startIndex.coerceIn(0, tracks.lastIndex)
        rebuildOrder(anchorTrackIndex = clampedStart)
        return currentTrack()
    }

    fun jumpToTrackIndex(trackIndex: Int): Track? {
        if (trackIndex !in tracks.indices) return null
        val posInOrder = order.indexOf(trackIndex)
        if (posInOrder >= 0) {
            orderCursor = posInOrder
        } else {
            rebuildOrder(anchorTrackIndex = trackIndex)
        }
        return currentTrack()
    }

    fun setShuffle(enabled: Boolean) {
        if (shuffleEnabled == enabled) return
        val currentIdx = currentTrackIndex()
        shuffleEnabled = enabled
        if (tracks.isNotEmpty()) {
            rebuildOrder(anchorTrackIndex = currentIdx.takeIf { it in tracks.indices } ?: 0)
        }
    }

    fun setRepeat(mode: RepeatMode) {
        repeatMode = mode
    }

    fun cycleRepeat(): RepeatMode {
        repeatMode = repeatMode.next()
        return repeatMode
    }

    fun hasNext(): Boolean = peekNext() != null

    fun hasPrevious(): Boolean = tracks.isNotEmpty()

    fun peekNext(): Track? {
        if (tracks.isEmpty() || order.isEmpty()) return null
        return when (repeatMode) {
            RepeatMode.ONE -> currentTrack()
            RepeatMode.ALL -> {
                val nextCursor = (orderCursor + 1) % order.size
                tracks.getOrNull(order[nextCursor])
            }
            RepeatMode.OFF -> {
                val nextCursor = orderCursor + 1
                if (nextCursor in order.indices) tracks.getOrNull(order[nextCursor]) else null
            }
        }
    }

    fun moveNext(ignoreRepeatOne: Boolean = false): Track? {
        if (tracks.isEmpty() || order.isEmpty()) return null
        if (!ignoreRepeatOne && repeatMode == RepeatMode.ONE) {
            return currentTrack()
        }
        val nextCursor = orderCursor + 1
        return if (nextCursor in order.indices) {
            orderCursor = nextCursor
            currentTrack()
        } else if (repeatMode == RepeatMode.ALL) {
            orderCursor = 0
            currentTrack()
        } else {
            null
        }
    }

    fun movePrevious(): Track? {
        if (tracks.isEmpty() || order.isEmpty()) return null
        val prevCursor = orderCursor - 1
        orderCursor = when {
            prevCursor in order.indices -> prevCursor
            repeatMode == RepeatMode.ALL -> order.lastIndex
            else -> 0
        }
        return currentTrack()
    }

    private fun rebuildOrder(anchorTrackIndex: Int) {
        order.clear()
        if (shuffleEnabled) {
            val rest = tracks.indices.filter { it != anchorTrackIndex }.toMutableList()
            rest.shuffle(random)
            order.add(anchorTrackIndex)
            order.addAll(rest)
            orderCursor = 0
        } else {
            order.addAll(tracks.indices)
            orderCursor = anchorTrackIndex.coerceIn(0, tracks.lastIndex)
        }
    }
}
