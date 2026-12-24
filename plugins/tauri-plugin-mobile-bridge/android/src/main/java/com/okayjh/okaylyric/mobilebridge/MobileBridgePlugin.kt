package com.okayjh.okaylyric.mobilebridge

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Base64
import androidx.activity.result.ActivityResult
import androidx.core.content.ContextCompat
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean

@InvokeArg
class RegisterChannelArgs {
    lateinit var handler: Channel
}

@InvokeArg
class StartCaptureArgs {
    var mode: String = "auto"
}

@InvokeArg
class OverlayToggleArgs {
    var enabled: Boolean = false
    var clickThrough: Boolean = false
}

@InvokeArg
class OverlayLyricArgs {
    var title: String = ""
    var artist: String = ""
    var currentLine: String = ""
    var nextLine: String = ""
    var translation: String = ""
    var playing: Boolean = false
    var state: String = "idle"
}

@InvokeArg
class RequestPermissionArgs {
    var kind: String = "microphone"
}

@TauriPlugin(
    permissions = [
        Permission(strings = [Manifest.permission.RECORD_AUDIO], alias = "microphone")
    ]
)
class MobileBridgePlugin(private val activity: Activity) : Plugin(activity) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val overlay = FloatingLyricOverlay(activity.applicationContext)
    private val capturing = AtomicBoolean(false)

    @Volatile
    private var eventChannel: Channel? = null
    private var captureThread: Thread? = null
    private var audioRecord: AudioRecord? = null

    @Volatile
    private var projectionResultCode: Int = 0

    @Volatile
    private var projectionResultData: Intent? = null

    @Volatile
    private var currentMode: String = "auto"

    @Command
    fun registerEventChannel(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(RegisterChannelArgs::class.java)
            eventChannel = args.handler
            LyricMediaListenerService.setCallback { mediaPayload ->
                eventChannel?.send(mediaPayload)
            }
            invoke.resolve(JSObject().apply { put("ok", true) })
        } catch (ex: Exception) {
            invoke.reject(ex.message ?: "注册事件通道失败")
        }
    }

    @Command
    fun startCapture(invoke: Invoke) {
        val args = invoke.parseArgs(StartCaptureArgs::class.java)
        currentMode = args.mode
        stopAudioLoop()

        if (!hasMicPermission()) {
            emitStatus(false, currentMode, "手机麦克风", "请先授予麦克风权限以开启听歌识曲")
            invoke.resolve(JSObject().apply { put("started", false) })
            return
        }

        val wantPlayback = currentMode == "system-loopback" &&
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
            projectionResultCode == Activity.RESULT_OK &&
            projectionResultData != null

        val serviceIntent = Intent(activity, LyricCaptureService::class.java).apply {
            action = LyricCaptureService.ACTION_START
            putExtra(LyricCaptureService.EXTRA_USE_PROJECTION, wantPlayback)
            if (wantPlayback) {
                putExtra(LyricCaptureService.EXTRA_RESULT_CODE, projectionResultCode)
                putExtra(LyricCaptureService.EXTRA_RESULT_DATA, projectionResultData)
            }
        }

        if (wantPlayback) {
            LyricCaptureService.onProjectionReady = { projection ->
                LyricCaptureService.onProjectionReady = null
                startAudioLoop(usePlaybackProjection = projection != null)
            }
        }

        try {
            ContextCompat.startForegroundService(activity, serviceIntent)
        } catch (ex: Exception) {
            // 部分厂商省电策略下仍允许前台进程直接录音
        }

        if (!wantPlayback) {
            startAudioLoop(usePlaybackProjection = false)
        }
        invoke.resolve(JSObject().apply { put("started", true) })
    }

    @Command
    fun stopCapture(invoke: Invoke) {
        stopAudioLoop()
        val stopIntent = Intent(activity, LyricCaptureService::class.java).apply {
            action = LyricCaptureService.ACTION_STOP
        }
        try {
            activity.startService(stopIntent)
        } catch (ex: Exception) {
            // 忽略服务未运行状态
        }
        emitStatus(false, currentMode, "手机麦克风", null)
        invoke.resolve(JSObject().apply { put("stopped", true) })
    }

    @Command
    fun setOverlayEnabled(invoke: Invoke) {
        val args = invoke.parseArgs(OverlayToggleArgs::class.java)
        mainHandler.post {
            if (args.enabled) {
                if (!overlay.canDraw()) {
                    invoke.reject("尚未授予悬浮窗权限")
                    return@post
                }
                val ok = overlay.show(args.clickThrough)
                if (ok) {
                    invoke.resolve(JSObject().apply { put("enabled", true) })
                } else {
                    invoke.reject("创建系统悬浮歌词窗口失败")
                }
            } else {
                overlay.hide()
                invoke.resolve(JSObject().apply { put("enabled", false) })
            }
        }
    }

    @Command
    fun updateOverlayLyric(invoke: Invoke) {
        val args = invoke.parseArgs(OverlayLyricArgs::class.java)
        mainHandler.post {
            overlay.updateLyric(
                args.title,
                args.artist,
                args.currentLine,
                args.nextLine,
                args.translation
            )
            invoke.resolve(JSObject().apply { put("ok", true) })
        }
    }

    @Command
    fun getPermissions(invoke: Invoke) {
        invoke.resolve(buildPermissionsObject())
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        val args = invoke.parseArgs(RequestPermissionArgs::class.java)
        when (args.kind) {
            "microphone" -> {
                if (hasMicPermission()) {
                    invoke.resolve(buildPermissionsObject())
                } else {
                    requestPermissionForAlias("microphone", invoke, "microphonePermCallback")
                }
            }
            "overlay" -> {
                if (!Settings.canDrawOverlays(activity)) {
                    val intent = Intent(
                        Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                        Uri.parse("package:${activity.packageName}")
                    ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    activity.startActivity(intent)
                }
                invoke.resolve(buildPermissionsObject())
            }
            "mediaListener" -> {
                val intent = Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                activity.startActivity(intent)
                invoke.resolve(buildPermissionsObject())
            }
            "playback" -> {
                if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                    invoke.resolve(buildPermissionsObject())
                    return
                }
                val mgr = activity.getSystemService(Context.MEDIA_PROJECTION_SERVICE)
                    as MediaProjectionManager
                startActivityForResult(
                    invoke,
                    mgr.createScreenCaptureIntent(),
                    "mediaProjectionCallback"
                )
            }
            else -> invoke.resolve(buildPermissionsObject())
        }
    }

    @PermissionCallback
    fun microphonePermCallback(invoke: Invoke) {
        invoke.resolve(buildPermissionsObject())
    }

    @ActivityCallback
    fun mediaProjectionCallback(invoke: Invoke, result: ActivityResult) {
        if (result.resultCode == Activity.RESULT_OK && result.data != null) {
            projectionResultCode = result.resultCode
            projectionResultData = result.data
        }
        invoke.resolve(buildPermissionsObject())
    }

    override fun onDestroy() {
        stopAudioLoop()
        mainHandler.post { overlay.hide() }
        LyricMediaListenerService.setCallback(null)
        super.onDestroy()
    }

    private fun hasMicPermission(): Boolean {
        return ContextCompat.checkSelfPermission(
            activity,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
    }

    private fun buildPermissionsObject(): JSObject {
        val playbackSupported = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
        return JSObject().apply {
            put("microphone", if (hasMicPermission()) "granted" else "prompt")
            put("overlay", if (Settings.canDrawOverlays(activity)) "granted" else "prompt")
            put(
                "mediaListener",
                if (LyricMediaListenerService.isPermissionGranted(activity)) "granted" else "prompt"
            )
            put("appleMusic", "unsupported")
            put("playbackCaptureSupported", playbackSupported)
            put(
                "playbackCaptureGranted",
                playbackSupported && projectionResultCode == Activity.RESULT_OK && projectionResultData != null
            )
            put("pipSupported", false)
        }
    }

    @SuppressLint("MissingPermission")
    private fun startAudioLoop(usePlaybackProjection: Boolean) {
        val sampleRate = 16000
        val minBuf = AudioRecord.getMinBufferSize(
            sampleRate,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT
        ).coerceAtLeast(3200)

        var usingPlayback = false
        val recorder = if (usePlaybackProjection && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val proj = LyricCaptureService.activeProjection
            if (proj != null) {
                try {
                    val config = AudioPlaybackCaptureConfiguration.Builder(proj)
                        .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                        .addMatchingUsage(AudioAttributes.USAGE_GAME)
                        .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                        .build()
                    val format = AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(sampleRate)
                        .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                        .build()
                    usingPlayback = true
                    AudioRecord.Builder()
                        .setAudioFormat(format)
                        .setBufferSizeInBytes(minBuf * 2)
                        .setAudioPlaybackCaptureConfig(config)
                        .build()
                } catch (ex: Exception) {
                    usingPlayback = false
                    createMicRecorder(sampleRate, minBuf)
                }
            } else {
                createMicRecorder(sampleRate, minBuf)
            }
        } else {
            createMicRecorder(sampleRate, minBuf)
        }

        if (recorder == null || recorder.state != AudioRecord.STATE_INITIALIZED) {
            recorder?.release()
            emitStatus(false, currentMode, "手机麦克风", "音频采集初始化失败，请检查麦克风权限")
            return
        }

        audioRecord = recorder
        capturing.set(true)
        val deviceName = if (usingPlayback) "Android 系统内录" else "手机麦克风"
        val isMicrophone = !usingPlayback
        emitStatus(true, if (usingPlayback) "system-loopback" else currentMode, deviceName, null)

        val worker = Thread({
            val shortBuf = ShortArray(1600)
            val byteBuf = ByteArray(shortBuf.size * 2)
            try {
                recorder.startRecording()
                while (capturing.get()) {
                    val readCount = recorder.read(shortBuf, 0, shortBuf.size)
                    if (readCount > 0) {
                        val bb = ByteBuffer.wrap(byteBuf, 0, readCount * 2)
                            .order(ByteOrder.LITTLE_ENDIAN)
                        for (idx in 0 until readCount) {
                            bb.putShort(shortBuf[idx])
                        }
                        val encoded = Base64.encodeToString(byteBuf, 0, readCount * 2, Base64.NO_WRAP)
                        val chunk = JSObject().apply {
                            put("type", "audioChunk")
                            put("encoding", "pcm16")
                            put("data", encoded)
                            put("sampleRate", sampleRate)
                            put("channels", 1)
                            put("isMicrophone", isMicrophone)
                        }
                        eventChannel?.send(chunk)
                    } else if (readCount < 0) {
                        break
                    }
                }
            } catch (ex: Exception) {
                if (capturing.get()) {
                    emitStatus(false, currentMode, deviceName, "音频采集异常: ${ex.message}")
                }
            } finally {
                try {
                    recorder.stop()
                } catch (ex: Exception) {
                    // 忽略停止异常
                }
                try {
                    recorder.release()
                } catch (ex: Exception) {
                    // 忽略释放异常
                }
            }
        }, "okaylyric-android-capture")
        captureThread = worker
        worker.start()
    }

    @SuppressLint("MissingPermission")
    private fun createMicRecorder(sampleRate: Int, minBuf: Int): AudioRecord? {
        return try {
            AudioRecord(
                MediaRecorder.AudioSource.MIC,
                sampleRate,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                minBuf * 2
            )
        } catch (ex: Exception) {
            null
        }
    }

    private fun stopAudioLoop() {
        capturing.set(false)
        try {
            audioRecord?.stop()
        } catch (ex: Exception) {
            // 忽略未启动状态
        }
        try {
            captureThread?.join(400)
        } catch (ex: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        captureThread = null
        audioRecord = null
    }

    private fun emitStatus(running: Boolean, mode: String, deviceName: String, error: String?) {
        val payload = JSObject().apply {
            put("type", "captureStatus")
            put("running", running)
            put("mode", mode)
            put("deviceName", deviceName)
            if (error != null) put("error", error)
        }
        eventChannel?.send(payload)
    }
}
