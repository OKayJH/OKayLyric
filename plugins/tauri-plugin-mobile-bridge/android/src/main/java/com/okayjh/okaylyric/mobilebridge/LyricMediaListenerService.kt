package com.okayjh.okaylyric.mobilebridge

import android.content.ComponentName
import android.content.Context
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.Build
import android.os.Handler
import android.os.Looper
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

        fun publishCurrentIfConnected() {
            activeInstance?.publishActiveSession()
        }

        fun requestRebindIfPermitted(context: Context) {
            if (!isPermissionGranted(context)) return
            val existing = activeInstance
            if (existing != null) {
                existing.refreshFromManager()
                return
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                try {
                    val cn = ComponentName(context, LyricMediaListenerService::class.java)
                    requestRebind(cn)
                } catch (ex: Exception) {
                    // 忽略系统尚未完成服务注册的短暂窗口
                }
            }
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

    private val sessionLock = Any()
    private val mainHandler = Handler(Looper.getMainLooper())

    @Volatile
    private var sessionManager: MediaSessionManager? = null
    private val observedControllers = mutableListOf<Pair<MediaController, MediaController.Callback>>()
    private var lastReportedController: MediaController? = null

    private fun createControllerCallback(controller: MediaController): MediaController.Callback {
        return object : MediaController.Callback() {
            override fun onMetadataChanged(metadata: MediaMetadata?) {
                publishActiveSession()
            }

            override fun onPlaybackStateChanged(state: PlaybackState?) {
                publishActiveSession()
            }

            override fun onSessionDestroyed() {
                synchronized(sessionLock) {
                    observedControllers.removeAll { it.first == controller }
                    if (lastReportedController == controller) {
                        lastReportedController = null
                    }
                }
                publishActiveSession()
            }
        }
    }

    private val sessionsChangedListener =
        MediaSessionManager.OnActiveSessionsChangedListener { controllers ->
            attachControllers(controllers)
        }

    override fun onListenerConnected() {
        super.onListenerConnected()
        activeInstance = this
        try {
            val mgr = getSystemService(Context.MEDIA_SESSION_SERVICE) as MediaSessionManager
            sessionManager = mgr
            val cn = ComponentName(this, LyricMediaListenerService::class.java)
            mgr.addOnActiveSessionsChangedListener(sessionsChangedListener, cn)
            attachControllers(mgr.getActiveSessions(cn))
        } catch (ex: SecurityException) {
            // 尚未授予通知使用权时静默等待用户开启
        }
    }

    override fun onListenerDisconnected() {
        detachControllers()
        try {
            sessionManager?.removeOnActiveSessionsChangedListener(sessionsChangedListener)
        } catch (ex: Exception) {
            // 忽略注销异常
        }
        activeInstance = null
        super.onListenerDisconnected()
    }

    private fun refreshFromManager() {
        mainHandler.post {
            try {
                val mgr = sessionManager
                    ?: (getSystemService(Context.MEDIA_SESSION_SERVICE) as? MediaSessionManager)
                    ?: return@post
                sessionManager = mgr
                val cn = ComponentName(this, LyricMediaListenerService::class.java)
                attachControllers(mgr.getActiveSessions(cn))
            } catch (ex: SecurityException) {
                // 权限撤销时静默忽略
            }
        }
    }

    private fun detachControllers() {
        synchronized(sessionLock) {
            for ((ctrl, callback) in observedControllers) {
                try {
                    ctrl.unregisterCallback(callback)
                } catch (ex: Exception) {
                    // 忽略回调注销异常
                }
            }
            observedControllers.clear()
            lastReportedController = null
        }
    }

    private fun attachControllers(controllers: List<MediaController>?) {
        detachControllers()
        synchronized(sessionLock) {
            if (!controllers.isNullOrEmpty()) {
                for (ctrl in controllers) {
                    val callback = createControllerCallback(ctrl)
                    try {
                        ctrl.registerCallback(callback, mainHandler)
                        observedControllers.add(ctrl to callback)
                    } catch (ex: Exception) {
                        // 忽略单个失效会话
                    }
                }
            }
        }
        publishActiveSession()
    }

    private fun selectActiveController(): MediaController? {
        synchronized(sessionLock) {
            val controllers = observedControllers.map { it.first }
            // 优先选择正在播放的媒体会话，避免多播放器并存时停留在旧的已暂停会话
            val playing = controllers.firstOrNull { ctrl ->
                ctrl.playbackState?.state == PlaybackState.STATE_PLAYING &&
                    !ctrl.metadata?.getString(MediaMetadata.METADATA_KEY_TITLE).isNullOrBlank()
            }
            if (playing != null) {
                lastReportedController = playing
                return playing
            }
            val prev = lastReportedController
            if (prev != null && controllers.contains(prev)) {
                return prev
            }
            val fallback = controllers.firstOrNull { ctrl ->
                !ctrl.metadata?.getString(MediaMetadata.METADATA_KEY_TITLE).isNullOrBlank()
            } ?: controllers.firstOrNull()
            lastReportedController = fallback
            return fallback
        }
    }

    fun publishActiveSession() {
        val cb = sessionCallback ?: return
        val ctrl = selectActiveController()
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
        val stateCode = state?.state
        val isPlaying = stateCode == PlaybackState.STATE_PLAYING
        val isPaused = stateCode == PlaybackState.STATE_PAUSED ||
            stateCode == PlaybackState.STATE_STOPPED ||
            stateCode == PlaybackState.STATE_NONE ||
            stateCode == PlaybackState.STATE_ERROR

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
