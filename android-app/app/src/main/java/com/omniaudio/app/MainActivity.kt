package com.omniaudio.app

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import com.omniaudio.app.bridge.OmniCoreBridge
import com.omniaudio.app.databinding.ActivityMainBinding
import kotlinx.coroutines.launch

/**
 * Minimal host activity verifying the Rust UniFFI bridge and requesting notification
 * permission on Android 13+. Full 3-screen dark UI will be implemented in Milestone 4.
 */
class MainActivity : ComponentActivity() {
    private lateinit var binding: ActivityMainBinding

    private val notificationPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { /* no-op */ }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        binding = ActivityMainBinding.inflate(layoutInflater)
        setContentView(binding.root)

        requestNotificationPermissionIfNeeded()

        lifecycleScope.launch {
            runCatching { OmniCoreBridge.engineInfo() }
                .onSuccess { info ->
                    binding.statusText.text = getString(
                        R.string.engine_ready_format,
                        info.version,
                        info.tlsBackend,
                        info.sqliteVersion,
                        info.supportedPlatforms.joinToString(", ") { it.name }
                    )
                }
                .onFailure { err ->
                    binding.statusText.text = getString(
                        R.string.engine_error_format,
                        err.message ?: err.javaClass.simpleName
                    )
                }
        }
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
}
