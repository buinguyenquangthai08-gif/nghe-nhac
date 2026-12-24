package com.omniaudio.app.playback

import android.net.Uri
import androidx.annotation.OptIn
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.HttpDataSource
import androidx.media3.datasource.TransferListener
import uniffi.omniaudio_core.HttpHeader
import java.util.concurrent.ConcurrentHashMap

/**
 * Isolated per-stream HTTP header registry.
 * Prevents leaking platform-specific headers (e.g., TikTok Cookie/Referer) across tracks
 * in a unified multi-platform playlist, while still allowing HLS child segment requests
 * on the active stream's CDN host to receive their owning track's headers.
 */
class StreamHeaderRegistry {
    private data class ActiveStreamScope(
        val url: String,
        val host: String?,
        val domainSuffix: String?,
        val headers: Map<String, String>,
    )

    private val exactUrlHeaders = ConcurrentHashMap<String, Map<String, String>>()

    @Volatile
    private var activeScope: ActiveStreamScope? = null

    fun setActiveStream(streamUrl: String, headerList: List<HttpHeader>) {
        val headerMap = LinkedHashMap<String, String>(headerList.size)
        for (h in headerList) {
            if (h.name.isNotBlank() && h.value.isNotEmpty()) {
                headerMap[h.name.trim()] = h.value
            }
        }

        // Bound map strictly to active stream to prevent unbounded retention or cross-track bleed.
        exactUrlHeaders.clear()
        exactUrlHeaders[streamUrl] = headerMap

        val host = runCatching { Uri.parse(streamUrl).host?.lowercase() }.getOrNull()
        activeScope = ActiveStreamScope(
            url = streamUrl,
            host = host,
            domainSuffix = host?.let(::extractRegistrableSuffix),
            headers = headerMap,
        )
    }

    fun clear() {
        exactUrlHeaders.clear()
        activeScope = null
    }

    fun headersFor(uri: Uri): Map<String, String> {
        val raw = uri.toString()
        exactUrlHeaders[raw]?.let { return it }

        val scope = activeScope ?: return emptyMap()
        val reqHost = uri.host?.lowercase() ?: return emptyMap()
        if (scope.host != null && reqHost == scope.host) {
            return scope.headers
        }
        val suffix = scope.domainSuffix
        if (suffix != null && (reqHost == suffix || reqHost.endsWith(".$suffix"))) {
            return scope.headers
        }
        // Unrelated host: explicitly return empty headers so nothing leaks.
        return emptyMap()
    }

    private fun extractRegistrableSuffix(host: String): String? {
        val parts = host.split('.')
        if (parts.size < 2) return null
        return "${parts[parts.size - 2]}.${parts[parts.size - 1]}"
    }
}

/**
 * [DataSource.Factory] creating [PerTrackHttpDataSource] instances that isolate
 * User-Agent, Referer, Origin, and Cookie strictly per [DataSpec] URI.
 */
@OptIn(UnstableApi::class)
class PerTrackHttpDataSourceFactory(
    private val headerRegistry: StreamHeaderRegistry,
) : DataSource.Factory {
    override fun createDataSource(): DataSource = PerTrackHttpDataSource(headerRegistry)
}

@OptIn(UnstableApi::class)
private class PerTrackHttpDataSource(
    private val headerRegistry: StreamHeaderRegistry,
) : DataSource {
    private val listeners = ArrayList<TransferListener>(2)
    private var delegate: HttpDataSource? = null

    override fun addTransferListener(transferListener: TransferListener) {
        listeners.add(transferListener)
        delegate?.addTransferListener(transferListener)
    }

    override fun open(dataSpec: DataSpec): Long {
        close()

        val resolved = headerRegistry.headersFor(dataSpec.uri)
        var userAgent = DEFAULT_USER_AGENT
        val extraProps = HashMap<String, String>(resolved.size)

        for ((k, v) in resolved) {
            if (k.equals("User-Agent", ignoreCase = true)) {
                userAgent = v
            } else {
                extraProps[k] = v
            }
        }

        val http = DefaultHttpDataSource.Factory()
            .setUserAgent(userAgent)
            .setDefaultRequestProperties(extraProps)
            .setAllowCrossProtocolRedirects(true)
            .setConnectTimeoutMs(10_000)
            .setReadTimeoutMs(15_000)
            .createDataSource()

        for (listener in listeners) {
            http.addTransferListener(listener)
        }
        delegate = http
        return http.open(dataSpec)
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        return delegate?.read(buffer, offset, length) ?: -1
    }

    override fun getUri(): Uri? = delegate?.uri

    override fun getResponseHeaders(): Map<String, List<String>> {
        return delegate?.responseHeaders ?: emptyMap()
    }

    override fun close() {
        val current = delegate ?: return
        delegate = null
        current.close()
    }

    companion object {
        private const val DEFAULT_USER_AGENT = "OmniAudio/0.1 (Android)"
    }
}
