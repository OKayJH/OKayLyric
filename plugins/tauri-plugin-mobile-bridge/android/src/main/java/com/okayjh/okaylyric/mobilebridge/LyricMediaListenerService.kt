package com.okayjh.okaylyric.mobilebridge

import android.content.ComponentName
import android.content.Context
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.SystemClock
import android.provider.Settings
import android.service.notification.NotificationListenerService
import app.tauri.plugin.JSObject

/**
 * 监听 Android 系统媒体会话（Spotify、网易云、QQ 音乐、B 站等），
 * 向共享引擎上报曲目名称、歌手与精准进度，实现低延迟直连同步。
 */
class LyricMediaListenerService : NotificationListenerService() {
    companion object {
        @Volatile
        private var sessionCallback: ((JSObject) -> Unit)? = null

        @Volatile
        private var activeInstance: LyricMediaListenerService? = null

        fun setCallback(cb: ((JSObject) -> Unit)?) {
            sessionCallback = cb
            activeInstance?.publishActiveSession()
        }

        fun isPermissionGranted(context: Context): Boolean {
            val flat = Settings.Secure.getString(
                context.contentResolver,
                "enabled_notification_listeners"
            ) ?: return false
            val target = ComponentName(context, LyricMediaListenerService::class.java)
            return flat.contains(target.flattenToString()) ||
                flat.contains(context.packageName)
        }
    }

    private var sessionManager: MediaSessionManager? = null
    private var observedController: MediaController? = null

    private val controllerCallback = object : MediaController.Callback() {
        override fun onMetadataChanged(metadata: MediaMetadata?) {
            publishActiveSession()
        }

        override fun onPlaybackStateChanged(state: PlaybackState?) {
            publishActiveSession()
        }
    }

    private val sessionsChangedListener =
        MediaSessionManager.OnActiveSessionsChangedListener { controllers ->
            attachPrimaryController(controllers)
        }

    override fun onListenerConnected() {
        super.onListenerConnected()
        activeInstance = this
        try {
            val mgr = getSystemService(Context.MEDIA_SESSION_SERVICE) as MediaSessionManager
            sessionManager = mgr
            val cn = ComponentName(this, LyricMediaListenerService::class.java)
            mgr.addOnActiveSessionsChangedListener(sessionsChangedListener, cn)
            attachPrimaryController(mgr.getActiveSessions(cn))
        } catch (ex: SecurityException) {
            // 尚未授予通知使用权时静默等待用户开启
        }
    }

    override fun onListenerDisconnected() {
        detachController()
        try {
            sessionManager?.removeOnActiveSessionsChangedListener(sessionsChangedListener)
        } catch (ex: Exception) {
            // 忽略注销异常
        }
        activeInstance = null
        super.onListenerDisconnected()
    }

    private fun detachController() {
        try {
            observedController?.unregisterCallback(controllerCallback)
        } catch (ex: Exception) {
            // 忽略回调注销异常
        }
        observedController = null
    }

    private fun attachPrimaryController(controllers: List<MediaController>?) {
        detachController()
        val chosen = controllers?.firstOrNull { ctrl ->
            ctrl.playbackState?.state == PlaybackState.STATE_PLAYING
        } ?: controllers?.firstOrNull()
        observedController = chosen
        chosen?.registerCallback(controllerCallback)
        publishActiveSession()
    }

    fun publishActiveSession() {
        val cb = sessionCallback ?: return
        val ctrl = observedController
        val meta = ctrl?.metadata
        val title = meta?.getString(MediaMetadata.METADATA_KEY_TITLE)?.trim().orEmpty()
        if (ctrl == null || title.isEmpty()) {
            val empty = JSObject().apply {
                put("type", "mediaSession")
                put("active", false)
            }
            cb(empty)
            return
        }

        val artist = meta?.getString(MediaMetadata.METADATA_KEY_ARTIST)?.trim()
            ?: meta?.getString(MediaMetadata.METADATA_KEY_ALBUM_ARTIST)?.trim()
            ?: ""
        val album = meta?.getString(MediaMetadata.METADATA_KEY_ALBUM)?.trim().orEmpty()
        val durationMs = meta?.getLong(MediaMetadata.METADATA_KEY_DURATION) ?: 0L
        val state = ctrl.playbackState
        val isPlaying = state?.state == PlaybackState.STATE_PLAYING
        val isPaused = state?.state == PlaybackState.STATE_PAUSED ||
            state?.state == PlaybackState.STATE_STOPPED

        var positionSecs: Double? = null
        if (state != null && state.position >= 0L) {
            var posMs = state.position.toDouble()
            if (isPlaying && state.lastPositionUpdateTime > 0L) {
                val elapsed = (SystemClock.elapsedRealtime() - state.lastPositionUpdateTime)
                    .coerceAtLeast(0L)
                val speed = if (state.playbackSpeed > 0f) state.playbackSpeed else 1.0f
                posMs += elapsed * speed.toDouble()
            }
            positionSecs = (posMs / 1000.0).coerceAtLeast(0.0)
        }

        val payload = JSObject().apply {
            put("type", "mediaSession")
            put("active", true)
            put("title", title)
            put("artist", artist)
            if (album.isNotEmpty()) put("album", album)
            put("appId", ctrl.packageName ?: "")
            if (durationMs > 1000L) put("durationSecs", durationMs / 1000.0)
            if (positionSecs != null) put("positionSecs", positionSecs)
            if (isPlaying || isPaused) put("playing", isPlaying)
        }
        cb(payload)
    }
}
