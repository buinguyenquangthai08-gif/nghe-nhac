# JNA (required by UniFFI Kotlin bindings)
-keep class com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.** { *; }
-dontwarn com.sun.jna.**

# UniFFI generated bindings
-keep class uniffi.** { *; }
-keepclassmembers class uniffi.** { *; }

# Keep Media3 service and HLS reflective factories (used by DefaultMediaSourceFactory)
-keep class androidx.media3.session.MediaSessionService { *; }
-keep class androidx.media3.exoplayer.hls.HlsMediaSource$Factory { *; }
-keep class androidx.media3.exoplayer.hls.** { *; }
-keep class com.omniaudio.app.service.PlaybackService { *; }
-dontwarn org.checkerframework.**
