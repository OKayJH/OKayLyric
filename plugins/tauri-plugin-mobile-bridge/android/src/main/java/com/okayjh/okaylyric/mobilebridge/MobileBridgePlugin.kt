package com.okayjh.okaylyric.mobilebridge

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.Application
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.audiofx.AudioEffect
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Base64
import androidx.activity.result.ActivityResult
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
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
import java.io.File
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
    var coverUrl: String = ""
    var prevLine: String = ""
    var currentLine: String = ""
    var nextLine: String = ""
    var translation: String = ""
    var lineId: Long = 0L
    var lineProgressPct: Int = 0
    var playing: Boolean = false
    var state: String = "idle"
    var layout: String = "multi"
    var opacityPct: Int = 88
    var theme: String = "frost-light"
    var clickThrough: Boolean = false
}

@InvokeArg
class RequestPermissionArgs {
    var kind: String = "microphone"
}

@InvokeArg
class InstallApkArgs {
    var path: String = ""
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
    private val audioLock = Any()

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

    @Volatile
    private var captureDesired: Boolean = false

    @Volatile
    private var activeSampleRateHz: Int = 0

    @Volatile
    private var lastClickThrough: Boolean = false

    @Volatile
    private var lastOverlayVisualKey: String = ""

    private val lifecycleRegistered = AtomicBoolean(false)

    private val lifecycleCallbacks = object : Application.ActivityLifecycleCallbacks {
        override fun onActivityResumed(resumed: Activity) {
            if (resumed !== activity) return
            LyricMediaListenerService.requestRebindIfPermitted(activity)
            if (captureDesired && !capturing.get() && (hasMicPermission() || shouldUsePlaybackProjection())) {
                beginCaptureInternal()
            }
        }

        override fun onActivityCreated(a: Activity, savedInstanceState: Bundle?) {}
        override fun onActivityStarted(a: Activity) {}
        override fun onActivityPaused(a: Activity) {}
        override fun onActivityStopped(a: Activity) {}
        override fun onActivitySaveInstanceState(a: Activity, outState: Bundle) {}
        override fun onActivityDestroyed(a: Activity) {
            if (a === activity && lifecycleRegistered.compareAndSet(true, false)) {
                activity.application.unregisterActivityLifecycleCallbacks(this)
            }
        }
    }

    @Command
    fun registerEventChannel(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(RegisterChannelArgs::class.java)
            eventChannel = args.handler
            if (lifecycleRegistered.compareAndSet(false, true)) {
                activity.application.registerActivityLifecycleCallbacks(lifecycleCallbacks)
            }
            LyricMediaListenerService.setCallback { mediaPayload ->
                eventChannel?.send(mediaPayload)
            }
            overlay.onStateChanged = { active, reason ->
                emitOverlayState(active, reason)
            }
            overlay.onAction = { action, deltaMs ->
                emitOverlayAction(action, deltaMs)
            }
            LyricCaptureService.onUnlockClickThrough = {
                emitOverlayAction("setClickThrough", 0L)
            }
            LyricMediaListenerService.requestRebindIfPermitted(activity)
            invoke.resolve(JSObject().apply { put("ok", true) })
        } catch (ex: Exception) {
            invoke.reject("注册音频事件通道失败")
        }
    }

    @Command
    fun startCapture(invoke: Invoke) {
        val args = invoke.parseArgs(StartCaptureArgs::class.java)
        currentMode = args.mode
        captureDesired = true
        LyricMediaListenerService.requestRebindIfPermitted(activity)
        val started = beginCaptureInternal()
        invoke.resolve(JSObject().apply { put("started", started) })
    }

    private fun beginCaptureInternal(): Boolean {
        LyricCaptureService.onProjectionReady = null
        stopAudioLoop()

        val wantPlayback = shouldUsePlaybackProjection()
        if (!wantPlayback && !hasMicPermission()) {
            emitStatus(false, currentMode, "手机麦克风", "请先授予麦克风权限以开启听歌识曲")
            return false
        }

        val projCode = projectionResultCode
        val projData = projectionResultData
        val serviceIntent = Intent(activity, LyricCaptureService::class.java).apply {
            action = LyricCaptureService.ACTION_START
            putExtra(LyricCaptureService.EXTRA_USE_PROJECTION, wantPlayback)
            putExtra(LyricCaptureService.EXTRA_CLICK_THROUGH, lastClickThrough)
            if (wantPlayback && projData != null) {
                putExtra(LyricCaptureService.EXTRA_RESULT_CODE, projCode)
                putExtra(LyricCaptureService.EXTRA_RESULT_DATA, projData)
            }
        }

        if (wantPlayback) {
            // Android 14+ MediaProjection 授权仅可单次消费，发起消费前清空缓存避免失效令牌残留
            projectionResultCode = 0
            projectionResultData = null
            LyricCaptureService.onProjectionReady = { projection ->
                LyricCaptureService.onProjectionReady = null
                if (captureDesired) {
                    startAudioLoop(usePlaybackProjection = projection != null)
                }
            }
        }

        var fgsStarted = true
        try {
            ContextCompat.startForegroundService(activity, serviceIntent)
        } catch (ex: Exception) {
            fgsStarted = false
        }

        if (wantPlayback && !fgsStarted) {
            LyricCaptureService.onProjectionReady = null
            if (hasMicPermission()) {
                startAudioLoop(usePlaybackProjection = false)
                return true
            }
            emitStatus(false, currentMode, "Android 系统内录", "启动系统内录服务失败，请重新授权或开启麦克风权限")
            return false
        }

        if (!wantPlayback) {
            startAudioLoop(usePlaybackProjection = false)
        }
        return true
    }

    @Command
    fun stopCapture(invoke: Invoke) {
        captureDesired = false
        LyricCaptureService.onProjectionReady = null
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
        lastClickThrough = args.enabled && args.clickThrough
        updateServiceLockNotification(lastClickThrough)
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
        val wantLocked = overlay.isShowing() && args.clickThrough
        if (lastClickThrough != wantLocked) {
            lastClickThrough = wantLocked
            updateServiceLockNotification(lastClickThrough)
        }
        val visualKey =
            "${args.title}|${args.artist}|${args.prevLine}|${args.currentLine}|${args.nextLine}|${args.translation}|${args.playing}|${args.layout}|${args.opacityPct}|${args.theme}|${args.clickThrough}"
        if (visualKey == lastOverlayVisualKey) {
            invoke.resolve(JSObject().apply { put("ok", true) })
            return
        }
        lastOverlayVisualKey = visualKey
        mainHandler.post {
            overlay.updateLyric(
                args.title,
                args.artist,
                args.prevLine,
                args.currentLine,
                args.nextLine,
                args.translation,
                args.playing,
                args.layout,
                args.opacityPct,
                args.theme,
                args.clickThrough
            )
            invoke.resolve(JSObject().apply { put("ok", true) })
        }
    }

    @Command
    fun collectDiagnostics(invoke: Invoke) {
        mainHandler.post {
            val dm = activity.resources.displayMetrics
            val diag = JSObject().apply {
                put("platform", "android")
                put("sdkInt", Build.VERSION.SDK_INT)
                put("screenPx", "${dm.widthPixels}x${dm.heightPixels}")
                put("density", dm.density.toDouble())
                put("capturing", capturing.get())
                put("sampleRateHz", activeSampleRateHz)
                put("mode", currentMode)
                put("overlay", overlay.diagnosticsSummary())
            }
            invoke.resolve(diag)
        }
    }

    @Command
    fun getPermissions(invoke: Invoke) {
        invoke.resolve(buildPermissionsObject())
    }

    @Command
    fun installApk(invoke: Invoke) {
        val args = invoke.parseArgs(InstallApkArgs::class.java)
        val rawPath = args.path.trim()
        if (rawPath.isEmpty()) {
            invoke.reject("安装包路径无效")
            return
        }
        val apkFile = try {
            File(rawPath).canonicalFile
        } catch (ex: Exception) {
            invoke.reject("无法解析安装包路径")
            return
        }
        if (!apkFile.isFile || !apkFile.name.endsWith(".apk", ignoreCase = true)) {
            invoke.reject("找不到有效的 Android 更新安装包")
            return
        }
        val allowedRoots = listOfNotNull(
            try { File(activity.cacheDir, "updates").canonicalFile } catch (ex: Exception) { null },
            try { File(activity.filesDir, "updates").canonicalFile } catch (ex: Exception) { null }
        )
        val inAllowedDir = allowedRoots.any { root ->
            val prefix = root.path.trimEnd(File.separatorChar) + File.separator
            apkFile.path.startsWith(prefix)
        }
        if (!inAllowedDir) {
            invoke.reject("安装包不在应用安全目录内，已拒绝安装")
            return
        }

        mainHandler.post {
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    !activity.packageManager.canRequestPackageInstalls()
                ) {
                    val permIntent = Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:${activity.packageName}")
                    ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    activity.startActivity(permIntent)
                    invoke.resolve(
                        JSObject().apply {
                            put("started", false)
                            put("needsPermission", true)
                        }
                    )
                    return@post
                }

                val apkUri = FileProvider.getUriForFile(
                    activity,
                    "${activity.packageName}.okaylyric.fileprovider",
                    apkFile
                )
                val installIntent = Intent(Intent.ACTION_VIEW).apply {
                    setDataAndType(apkUri, "application/vnd.android.package-archive")
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                activity.startActivity(installIntent)
                invoke.resolve(
                    JSObject().apply {
                        put("started", true)
                        put("needsPermission", false)
                    }
                )
            } catch (ex: Exception) {
                invoke.reject("无法启动系统安装器，请检查系统安装权限")
            }
        }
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
        captureDesired = false
        LyricCaptureService.onProjectionReady = null
        LyricCaptureService.onUnlockClickThrough = null
        overlay.onStateChanged = null
        overlay.onAction = null
        stopAudioLoop()
        if (lifecycleRegistered.compareAndSet(true, false)) {
            activity.application.unregisterActivityLifecycleCallbacks(lifecycleCallbacks)
        }
        mainHandler.post { overlay.hide() }
        LyricMediaListenerService.setCallback(null)
        super.onDestroy()
    }

    private fun shouldUsePlaybackProjection(): Boolean {
        return (currentMode == "system-loopback" || currentMode == "auto") &&
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
            projectionResultCode == Activity.RESULT_OK &&
            projectionResultData != null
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
                playbackSupported && (
                    LyricCaptureService.activeProjection != null ||
                        (projectionResultCode == Activity.RESULT_OK && projectionResultData != null)
                )
            )
            put("pipSupported", false)
            put("liveActivity", "unsupported")
        }
    }

    @SuppressLint("MissingPermission")
    private fun startAudioLoop(usePlaybackProjection: Boolean) {
        synchronized(audioLock) {
            stopAudioLoopLocked()
            if (!captureDesired) return

            var usingPlayback = false
            var activeSampleRate = 16000
            var recorder: AudioRecord? = null

            if (usePlaybackProjection && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val proj = LyricCaptureService.activeProjection
                if (proj != null) {
                    val pbRate = 16000
                    val minBuf = AudioRecord.getMinBufferSize(
                        pbRate,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT
                    ).coerceAtLeast(3200)
                    try {
                        val config = AudioPlaybackCaptureConfiguration.Builder(proj)
                            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                            .addMatchingUsage(AudioAttributes.USAGE_GAME)
                            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                            .build()
                        val format = AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(pbRate)
                            .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                            .build()
                        val candidate = AudioRecord.Builder()
                            .setAudioFormat(format)
                            .setBufferSizeInBytes(minBuf * 2)
                            .setAudioPlaybackCaptureConfig(config)
                            .build()
                        if (candidate.state == AudioRecord.STATE_INITIALIZED) {
                            recorder = candidate
                            activeSampleRate = pbRate
                            usingPlayback = true
                        } else {
                            candidate.release()
                        }
                    } catch (ex: Exception) {
                        usingPlayback = false
                    }
                }
            }

            if (recorder == null && hasMicPermission()) {
                val created = createBestMicRecorder()
                if (created != null) {
                    recorder = created.first
                    activeSampleRate = created.second
                }
            }

            val activeRecorder = recorder
            if (activeRecorder == null || activeRecorder.state != AudioRecord.STATE_INITIALIZED) {
                activeRecorder?.release()
                emitStatus(false, currentMode, "手机麦克风", "音频采集初始化失败，请检查麦克风权限")
                return
            }

            audioRecord = activeRecorder
            activeSampleRateHz = activeSampleRate
            capturing.set(true)
            emitDiagnostic("audio", "android_capture_start rate=$activeSampleRateHz playback=$usingPlayback")
            val deviceName = if (usingPlayback) "Android 系统内录" else "手机麦克风"
            val isMicrophone = !usingPlayback
            emitStatus(true, if (usingPlayback) "system-loopback" else "microphone", deviceName, null)

            val chunkSamples = (activeSampleRate / 10).coerceAtLeast(1600)
            val sampleRateForThread = activeSampleRate
            val worker = Thread({
                val shortBuf = ShortArray(chunkSamples)
                val byteBuf = ByteArray(shortBuf.size * 2)
                try {
                    activeRecorder.startRecording()
                    if (isMicrophone) reportMicProcessing(activeRecorder)
                    while (capturing.get()) {
                        val readCount = activeRecorder.read(shortBuf, 0, shortBuf.size)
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
                                put("sampleRate", sampleRateForThread)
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
                        emitStatus(false, currentMode, deviceName, "音频采集意外中断，请检查麦克风是否被占用")
                    }
                } finally {
                    try {
                        activeRecorder.stop()
                    } catch (ex: Exception) {
                        // 忽略停止异常
                    }
                    try {
                        activeRecorder.release()
                    } catch (ex: Exception) {
                        // 忽略释放异常
                    }
                }
            }, "okaylyric-android-capture")
            captureThread = worker
            worker.start()
        }
    }

    /**
     * 优先选用标准 MIC 16 kHz 单声道采集（硬件级主麦增益与抗混叠抽取，灵敏度与抗噪均衡稳定），
     * 避免 UNPROCESSED 原始弱电平和 VOICE_RECOGNITION 窄带人声波束压低背景音乐。
     */
    @SuppressLint("MissingPermission")
    private fun createBestMicRecorder(): Pair<AudioRecord, Int>? {
        val sources = intArrayOf(
            MediaRecorder.AudioSource.MIC,
            MediaRecorder.AudioSource.DEFAULT
        )
        val rates = intArrayOf(16000, 44100, 48000)
        for (source in sources) {
            for (rate in rates) {
                val minBuf = AudioRecord.getMinBufferSize(
                    rate,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT
                )
                if (minBuf <= 0) continue
                val bufSize = (minBuf * 2).coerceAtLeast((rate / 5) * 2)
                try {
                    val rec = AudioRecord(
                        source,
                        rate,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        bufSize
                    )
                    if (rec.state == AudioRecord.STATE_INITIALIZED) {
                        return rec to rate
                    }
                    rec.release()
                } catch (ex: Exception) {
                    // 当前音频源与采样率组合不受该机型支持，继续尝试回退组合
                }
            }
        }
        return null
    }

    // 只读取当前会话的效果列表，创建新的效果实例可能改变采音。
    private fun reportMicProcessing(recorder: AudioRecord) {
        val status = runCatching {
            val manager = activity.getSystemService(Context.AUDIO_SERVICE) as AudioManager
            val raw = if (Build.VERSION.SDK_INT >= 24) {
                manager.getProperty(AudioManager.PROPERTY_SUPPORT_AUDIO_SOURCE_UNPROCESSED)
            } else null
            val effects = if (Build.VERSION.SDK_INT >= 29) {
                recorder.activeRecordingConfiguration?.effects?.map { it.type }
            } else null
            val summary = effects?.let {
                "aec=${AudioEffect.EFFECT_TYPE_AEC in it} ns=${AudioEffect.EFFECT_TYPE_NS in it} agc=${AudioEffect.EFFECT_TYPE_AGC in it}"
            } ?: "effects=unknown"
            "source=${recorder.audioSource} rate=${recorder.sampleRate} rawSupported=${raw ?: "unknown"} $summary"
        }.getOrDefault("effects=unknown")
        emitDiagnostic("audio", "android_mic $status")
    }

    private fun stopAudioLoop() {
        synchronized(audioLock) {
            stopAudioLoopLocked()
        }
    }

    private fun stopAudioLoopLocked() {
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

    private fun emitOverlayState(active: Boolean, reason: String) {
        val payload = JSObject().apply {
            put("type", "overlayState")
            put("active", active)
            put("reason", reason)
        }
        eventChannel?.send(payload)
    }

    private fun emitOverlayAction(action: String, deltaMs: Long) {
        val payload = JSObject().apply {
            put("type", "overlayAction")
            put("action", action)
            put("deltaMs", deltaMs)
        }
        eventChannel?.send(payload)
    }

    private fun emitDiagnostic(category: String, message: String) {
        val payload = JSObject().apply {
            put("type", "diagnostic")
            put("category", category)
            put("message", message)
        }
        eventChannel?.send(payload)
    }

    private fun updateServiceLockNotification(locked: Boolean) {
        if (!capturing.get()) return
        try {
            val intent = Intent(activity, LyricCaptureService::class.java).apply {
                action = LyricCaptureService.ACTION_UPDATE_LOCK
                putExtra(LyricCaptureService.EXTRA_CLICK_THROUGH, locked)
            }
            activity.startService(intent)
        } catch (ex: Exception) {
            // 忽略后台启动受限异常
        }
    }
}
