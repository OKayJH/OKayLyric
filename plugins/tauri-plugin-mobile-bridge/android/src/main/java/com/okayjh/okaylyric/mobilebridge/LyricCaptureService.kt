package com.okayjh.okaylyric.mobilebridge

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat

/**
 * 保持移动端实时音频采集在后台与悬浮窗状态下稳定运行的前台通知服务。
 */
class LyricCaptureService : Service() {
    companion object {
        const val CHANNEL_ID = "okaylyric_capture_channel"
        const val NOTIFICATION_ID = 4108
        const val ACTION_START = "com.okayjh.okaylyric.action.START_CAPTURE"
        const val ACTION_STOP = "com.okayjh.okaylyric.action.STOP_CAPTURE"
        const val EXTRA_USE_PROJECTION = "use_projection"
        const val EXTRA_RESULT_CODE = "result_code"
        const val EXTRA_RESULT_DATA = "result_data"

        @Volatile
        var activeProjection: MediaProjection? = null

        @Volatile
        var onProjectionReady: ((MediaProjection?) -> Unit)? = null
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            releaseProjection()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        ensureChannel()
        val useProjection = intent?.getBooleanExtra(EXTRA_USE_PROJECTION, false) == true
        val notification = buildNotification(useProjection)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val hasMic = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.RECORD_AUDIO
            ) == PackageManager.PERMISSION_GRANTED
            val fgsType = if (useProjection && hasMic) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION or
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
            } else if (useProjection) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
            } else {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
            }
            startForeground(NOTIFICATION_ID, notification, fgsType)
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }

        if (useProjection && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resultCode = intent?.getIntExtra(EXTRA_RESULT_CODE, 0) ?: 0
            @Suppress("DEPRECATION")
            val data: Intent? = intent?.getParcelableExtra(EXTRA_RESULT_DATA)
            if (resultCode != 0 && data != null) {
                try {
                    releaseProjection()
                    val mgr =
                        getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                    activeProjection = mgr.getMediaProjection(resultCode, data)
                } catch (ex: Exception) {
                    activeProjection = null
                }
            }
            onProjectionReady?.invoke(activeProjection)
        }

        return START_STICKY
    }

    override fun onDestroy() {
        releaseProjection()
        super.onDestroy()
    }

    private fun releaseProjection() {
        try {
            activeProjection?.stop()
        } catch (ex: Exception) {
            // 忽略已停止的投影句柄
        }
        activeProjection = null
    }

    private fun ensureChannel() {
        val mgr = getSystemService(NotificationManager::class.java) ?: return
        if (mgr.getNotificationChannel(CHANNEL_ID) == null) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "实时识曲与歌词同步",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = "保持 OKayLyric 在后台持续监听音乐并更新悬浮歌词"
                setShowBadge(false)
            }
            mgr.createNotificationChannel(channel)
        }
    }

    private fun buildNotification(useProjection: Boolean): Notification {
        val text = if (useProjection) {
            "正在监听系统播放音频并同步歌词"
        } else {
            "正在监听环境音频并同步歌词"
        }
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("OKayLyric")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setOngoing(true)
            .setSilent(true)
            .build()
    }
}
