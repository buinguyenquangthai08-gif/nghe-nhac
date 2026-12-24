package com.omniaudio.app

import android.app.Application
import com.omniaudio.app.bridge.OmniCoreBridge

class OmniAudioApp : Application() {
    override fun onCreate() {
        super.onCreate()
        OmniCoreBridge.initialize(this)
    }
}
