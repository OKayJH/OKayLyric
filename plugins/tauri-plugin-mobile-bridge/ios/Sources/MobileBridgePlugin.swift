import AVFoundation
import AVKit
import Foundation
import MediaPlayer
import Tauri
import UIKit
import WebKit

private struct RegisterChannelArgs: Decodable {
  let handler: Channel
}

private struct StartCaptureArgs: Decodable {
  let mode: String?
}

private struct OverlayToggleArgs: Decodable {
  let enabled: Bool
  let clickThrough: Bool?
}

private struct DiagnosticsArgs: Decodable {
  let text: String
  let share: Bool
}

private struct LiveActivityToggleArgs: Decodable {
  let enabled: Bool
}

private struct OverlayLyricArgs: Decodable {
  let title: String
  let artist: String
  let coverUrl: String?
  let prevLine: String?
  let currentLine: String
  let nextLine: String
  let translation: String
  let lineId: Int?
  let lineProgressPct: Int?
  let playing: Bool
  let state: String
  let layout: String?
  let opacityPct: Int?
  let theme: String?
  let clickThrough: Bool?
}

private struct RequestPermissionArgs: Decodable {
  let kind: String
}

private struct PermissionsResponse: Encodable {
  let microphone: String
  let overlay: String
  let mediaListener: String
  let appleMusic: String
  let playbackCaptureSupported: Bool
  let playbackCaptureGranted: Bool
  let pipSupported: Bool
  let liveActivity: String
}

private struct AudioChunkEvent: Encodable {
  let type: String = "audioChunk"
  let encoding: String
  let data: String
  let sampleRate: Int
  let channels: Int
  let isMicrophone: Bool
}

private struct MediaSessionEvent: Encodable {
  let type: String = "mediaSession"
  let active: Bool
  let title: String
  let artist: String
  let album: String?
  let appId: String
  let durationSecs: Double?
  let positionSecs: Double?
  let playing: Bool?
}

private struct CaptureStatusEvent: Encodable {
  let type: String = "captureStatus"
  let running: Bool
  let mode: String
  let deviceName: String
  let error: String?
}

private struct OverlayStateEvent: Encodable {
  let type: String = "overlayState"
  let active: Bool
  let reason: String
}

private struct LiveActivityEndedEvent: Encodable {
  let type = "overlayAction"
  let action = "liveActivityEnded"
  let deltaMs = 0
}

private struct DiagnosticEvent: Encodable {
  let type: String = "diagnostic"
  let category: String
  let message: String
}

private struct NativeDiagnosticsResponse: Encodable {
  let platform: String
  let iosVersion: String
  let screenBounds: String
  let windowBounds: String
  let rootViewFrame: String
  let rootSafeArea: String
  let webviewFrame: String
  let webviewBounds: String
  let scrollViewFrame: String
  let scrollContentInset: String
  let scrollAdjustedInset: String
  let insetBehavior: Int
  let scrollContentSize: String
  let audioCategory: String
  let audioMode: String
  let audioSampleRate: Double
  let audioInputGain: Float
  let audioInputs: String
  let audioOutputs: String
  let engineRunning: Bool
  let pipActive: Bool
  let liveActivityActive: Bool
}

/// 48 kHz -> 16 kHz 线性相位 15 阶低通 3:1 抽取器（零分配平滑跨帧，降低 iOS 跨桥负载至 1/3 且无断层）。
private final class Decimator3to1 {
  // 15 阶对称汉明窗 Sinc 低通（48 kHz 下截止 ~6.8 kHz，归一化直流增益 = 1.0000，抑制 8 kHz 奈奎斯特混叠）
  private let taps: [Float] = [
    -0.00493, -0.01175, -0.00863, 0.02066, 0.07545, 0.13858, 0.18749,
    0.20626,
    0.18749, 0.13858, 0.07545, 0.02066, -0.00863, -0.01175, -0.00493,
  ]
  private var history: [Float] = Array(repeating: 0.0, count: 14)
  private var phase: Int = 0

  func process(_ input: [Float]) -> [Int16] {
    guard !input.isEmpty else { return [] }
    let histLen = history.count
    var combined = [Float]()
    combined.reserveCapacity(histLen + input.count)
    combined.append(contentsOf: history)
    combined.append(contentsOf: input)

    var out = [Int16]()
    out.reserveCapacity(input.count / 3 + 2)

    var idx = phase
    let n = input.count
    while idx < n {
      var acc: Float = 0.0
      for k in 0..<15 {
        acc += combined[idx + k] * taps[k]
      }
      let clamped = max(-1.0, min(1.0, acc))
      out.append(Int16(clamped * 32767.0))
      idx += 3
    }
    phase = idx - n

    if combined.count >= histLen {
      let start = combined.count - histLen
      for i in 0..<histLen {
        history[i] = combined[start + i]
      }
    }
    return out
  }
}

class MobileBridgePlugin: Plugin {
  private let audioSendQueue = DispatchQueue(
    label: "com.okayjh.okaylyric.audio-send",
    qos: .userInitiated
  )

  private var eventChannel: Channel?
  private var audioEngine: AVAudioEngine?
  private var mediaTimer: Timer?
  private var lastMediaTitle: String = ""
  private var lastMediaArtist: String = ""
  private var lastMediaPlaying: Bool? = nil
  private var lastMediaPos: Double? = nil
  private var lastMediaSampledAt: Date? = nil
  private var lastMediaActive: Bool = false
  private var currentMode: String = "auto"
  private var shouldBeCapturing: Bool = false
  private var hasEnteredForeground = false
  private var audioObserversRegistered: Bool = false
  private var appleMusicObserversRegistered: Bool = false
  private var pendingRestartWork: DispatchWorkItem?

  private var pipControllerBox: AnyObject?
  private var liveActivityBox: AnyObject?
  private weak var attachedWebView: WKWebView?
  private var lastRootTheme: String = "frost-light"
  private var layoutObserversRegistered: Bool = false

  private var lastPowerLogAt: TimeInterval = 0
  private var lastAudioLogAt: TimeInterval = 0
  private var chunksSentSinceLog: Int = 0
  private var lastHardwareRate: Int = 0

  @objc public override func load(webview: WKWebView) {
    super.load(webview: webview)
    DispatchQueue.main.async { [weak self] in
      guard let self = self else { return }
      if UIApplication.shared.applicationState == .active { self.hasEnteredForeground = true }
      self.attachedWebView = webview
      self.configureWebViewEdgeToEdge(webview)
      // 延迟二次校准，防止 UIKit / wry 在首帧布局后回写 frame 或 contentInset
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [weak self] in
        guard let self = self, let wv = self.attachedWebView else { return }
        self.configureWebViewEdgeToEdge(wv)
        self.emitLayoutDiagnostic("load_after_250ms")
      }
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in
        guard let self = self, let wv = self.attachedWebView else { return }
        self.configureWebViewEdgeToEdge(wv)
        self.emitLayoutDiagnostic("load_after_800ms")
      }
      if !self.layoutObserversRegistered {
        self.layoutObserversRegistered = true
        NotificationCenter.default.addObserver(
          self,
          selector: #selector(self.handleLayoutRefresh),
          name: UIDevice.orientationDidChangeNotification,
          object: nil
        )
        NotificationCenter.default.addObserver(
          self,
          selector: #selector(self.handleAppBecomeActive),
          name: UIApplication.didBecomeActiveNotification,
          object: nil
        )
        NotificationCenter.default.addObserver(
          self,
          selector: #selector(self.handleAppWillResignActive),
          name: UIApplication.willResignActiveNotification,
          object: nil
        )
        NotificationCenter.default.addObserver(
          self,
          selector: #selector(self.handleAppEnterBackground),
          name: UIApplication.didEnterBackgroundNotification,
          object: nil
        )
        NotificationCenter.default.addObserver(
          self,
          selector: #selector(self.handleTermination),
          name: UIApplication.willTerminateNotification,
          object: nil
        )
      }
    }
  }

  @objc private func handleTermination() {
    #if canImport(ActivityKit)
    if #available(iOS 16.2, *) {
      (liveActivityBox as? LiveActivityController)?.terminate()
    }
    #endif
  }

  @objc private func handleLayoutRefresh() {
    DispatchQueue.main.async { [weak self] in
      guard let self = self, let webview = self.attachedWebView else { return }
      self.configureWebViewEdgeToEdge(webview)
      self.emitLayoutDiagnostic("orientation_change")
      // 屏幕旋转动画结束后再次校准，确保 scrollView.contentSize 恢复当前方向宽度
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
        guard let self = self, let wv = self.attachedWebView else { return }
        self.configureWebViewEdgeToEdge(wv)
      }
    }
  }

  @objc private func handleAppBecomeActive() {
    DispatchQueue.main.async { [weak self] in
      guard let self = self else { return }
      self.hasEnteredForeground = true
      if self.shouldBeCapturing { self.startAppleMusicMonitoringOnMain() }
      if let webview = self.attachedWebView {
        self.configureWebViewEdgeToEdge(webview)
      }
      if #available(iOS 15.0, *), let pip = self.pipControllerBox as? PipLyricsController {
        pip.onAppDidBecomeActive(rootView: self.manager.viewController?.view)
      }
      #if canImport(ActivityKit)
      if #available(iOS 16.2, *) {
        (self.liveActivityBox as? LiveActivityController)?.refreshIfNeeded()
      }
      #endif
      self.emitDiagnostic(category: "lifecycle", message: "ios_did_become_active capturing=\(self.shouldBeCapturing) engineRunning=\(self.audioEngine?.isRunning ?? false)")
      self.emitLayoutDiagnostic("did_become_active")
      // 回到前台时若引擎被系统静默挂起，则平滑拉起（不影响已识别曲目）
      if self.shouldBeCapturing && !(self.audioEngine?.isRunning ?? false) {
        self.scheduleEngineRestart()
      }
    }
  }

  @objc private func handleAppWillResignActive() {
    DispatchQueue.main.async { [weak self] in
      guard let self = self else { return }
      if #available(iOS 15.0, *), let pip = self.pipControllerBox as? PipLyricsController {
        pip.onAppWillResignActive(rootView: self.manager.viewController?.view)
      }
    }
  }

  @objc private func handleAppEnterBackground() {
    DispatchQueue.main.async { [weak self] in
      guard let self = self else { return }
      self.emitDiagnostic(category: "lifecycle", message: "ios_did_enter_background capturing=\(self.shouldBeCapturing) engineRunning=\(self.audioEngine?.isRunning ?? false)")
    }
  }

  /// 消除 iOS WKWebView 安全区自动内边距与窗口收缩造成的底部色块，强制铺满屏幕边缘。
  private func configureWebViewEdgeToEdge(_ webview: WKWebView) {
    webview.scrollView.contentInsetAdjustmentBehavior = .never
    webview.scrollView.automaticallyAdjustsScrollIndicatorInsets = false
    webview.scrollView.contentInset = .zero
    webview.scrollView.scrollIndicatorInsets = .zero
    webview.scrollView.contentOffset = .zero
    webview.scrollView.bounces = false
    webview.scrollView.isScrollEnabled = false
    webview.isOpaque = false
    webview.backgroundColor = .clear
    webview.scrollView.backgroundColor = .clear
    if #available(iOS 15.5, *) {
      webview.setMinimumViewportInset(.zero, maximumViewportInset: .zero)
    }

    let themeBg = rootColorForTheme(lastRootTheme)
    if #available(iOS 15.0, *) {
      webview.underPageBackgroundColor = themeBg
    }
    if let vc = self.manager.viewController {
      vc.edgesForExtendedLayout = .all
      vc.extendedLayoutIncludesOpaqueBars = true
    }
    if let rootView = self.manager.viewController?.view ?? webview.superview {
      let screenBounds = rootView.window?.windowScene?.screen.bounds ?? UIScreen.main.bounds
      if UIDevice.current.userInterfaceIdiom == .phone,
        let win = rootView.window,
        win.bounds.size.height < screenBounds.size.height
      {
        win.frame = screenBounds
      }
      let targetBounds = rootView.window?.bounds ?? screenBounds
      if targetBounds.size.height > rootView.bounds.size.height
        || targetBounds.size.width != rootView.bounds.size.width
      {
        rootView.frame = CGRect(origin: .zero, size: targetBounds.size)
      }
      rootView.backgroundColor = themeBg
      rootView.window?.backgroundColor = themeBg
      webview.translatesAutoresizingMaskIntoConstraints = true
      webview.frame = rootView.bounds
      webview.scrollView.contentSize = rootView.bounds.size
      webview.autoresizingMask = [.flexibleWidth, .flexibleHeight]
    }
  }

  private func rootColorForTheme(_ theme: String) -> UIColor {
    if theme == "frost-light" {
      return UIColor(red: 0.957, green: 0.953, blue: 0.973, alpha: 1.0)
    }
    return UIColor(red: 0.11, green: 0.063, blue: 0.125, alpha: 1.0)
  }

  deinit {
    pendingRestartWork?.cancel()
    NotificationCenter.default.removeObserver(self)
    if let engine = audioEngine {
      engine.inputNode.removeTap(onBus: 0)
      engine.stop()
    }
    let timerToStop = mediaTimer
    let shouldEndMusicNotifications = appleMusicObserversRegistered
    DispatchQueue.main.async {
      timerToStop?.invalidate()
      if shouldEndMusicNotifications {
        MPMusicPlayerController.systemMusicPlayer.endGeneratingPlaybackNotifications()
      }
    }
  }

  @available(iOS 15.0, *)
  private func getPipController() -> PipLyricsController {
    if let existing = pipControllerBox as? PipLyricsController {
      return existing
    }
    let created = PipLyricsController()
    created.onStateChanged = { [weak self] active, reason in
      self?.emitOverlayState(active: active, reason: reason)
    }
    created.onDiagnostic = { [weak self] category, msg in
      self?.emitDiagnostic(category: category, message: msg)
    }
    pipControllerBox = created
    return created
  }

  #if canImport(ActivityKit)
  @available(iOS 16.2, *)
  private func getLiveActivityController() -> LiveActivityController {
    if let existing = liveActivityBox as? LiveActivityController {
      return existing
    }
    let created = LiveActivityController()
    created.onDiagnostic = { [weak self] category, msg in
      self?.emitDiagnostic(category: category, message: msg)
    }
    created.onExternalEnd = { [weak self] in
      guard let channel = self?.eventChannel else { return }
      try? channel.send(LiveActivityEndedEvent())
    }
    liveActivityBox = created
    return created
  }
  #endif

  @objc public func registerEventChannel(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(RegisterChannelArgs.self)
    DispatchQueue.main.async {
      self.eventChannel = args.handler
      self.ensureAudioObservers()
      self.startAppleMusicMonitoringOnMain()
      self.emitLayoutDiagnostic("channel_registered")
      invoke.resolve(["ok": true] as JsonObject)
    }
  }

  @objc public func startCapture(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(StartCaptureArgs.self)
    let mode = args.mode ?? "auto"
    DispatchQueue.main.async {
      self.currentMode = mode
      self.shouldBeCapturing = true
      // 锁屏关闭按钮可在后台启动进程，第一次进入前台才开始采音。
      if UIApplication.shared.applicationState == .active { self.hasEnteredForeground = true }
      guard self.hasEnteredForeground else {
        invoke.resolve(["started": false] as JsonObject)
        return
      }
      self.ensureAudioObservers()
      self.startAppleMusicMonitoringOnMain()
      // 若引擎已在健康采集，避免重复 stop/start 造成瞬断丢帧
      if let engine = self.audioEngine, engine.isRunning {
        self.emitStatus(running: true, mode: self.currentMode, deviceName: "iPhone 麦克风", error: nil)
        invoke.resolve(["started": true] as JsonObject)
        return
      }
      let started = self.startAudioEngineOnMain()
      invoke.resolve(["started": started] as JsonObject)
    }
  }

  private func startAudioEngineOnMain() -> Bool {
    guard hasEnteredForeground && shouldBeCapturing else { return false }
    pendingRestartWork?.cancel()
    pendingRestartWork = nil
    stopAudioEngineOnMain()

    let session = AVAudioSession.sharedInstance()
    if session.recordPermission != .granted {
      emitStatus(
        running: false,
        mode: currentMode,
        deviceName: "iPhone 麦克风",
        error: "请先授予麦克风权限以开启听歌识曲"
      )
      return false
    }

    do {
      // 测量模式尽量减少系统处理，录音启动后另行记录实际生效的配置。
      // 搭配 .playAndRecord + .mixWithOthers + .defaultToSpeaker + .allowBluetoothA2DP 避免压低外放音量与画中画冲突
      try session.setCategory(
        .playAndRecord,
        mode: .measurement,
        options: [.mixWithOthers, .defaultToSpeaker, .allowBluetoothA2DP]
      )
      try session.setPreferredSampleRate(48000)
      try session.setActive(true)
    } catch {
      emitDiagnostic(category: "audio", message: "session_init_failed error=\(error.localizedDescription)")
      emitStatus(
        running: false,
        mode: currentMode,
        deviceName: "iPhone 麦克风",
        error: "初始化音频会话失败，请稍后重试"
      )
      return false
    }

    let engine = AVAudioEngine()
    let inputNode = engine.inputNode
    let inputFormat = inputNode.outputFormat(forBus: 0)
    guard inputFormat.sampleRate > 0, inputFormat.channelCount > 0 else {
      emitStatus(
        running: false,
        mode: currentMode,
        deviceName: "iPhone 麦克风",
        error: "未检测到可用麦克风输入流"
      )
      return false
    }

    lastHardwareRate = Int(inputFormat.sampleRate.rounded())
    let inputsDesc = session.currentRoute.inputs.map { "\($0.portType.rawValue):\($0.portName)" }.joined(separator: ",")
    let outputsDesc = session.currentRoute.outputs.map { "\($0.portType.rawValue):\($0.portName)" }.joined(separator: ",")
    emitDiagnostic(
      category: "audio",
      message: "ios_engine_start mode=\(session.mode.rawValue) voiceProcessing=\(inputNode.isVoiceProcessingEnabled) hwRate=\(lastHardwareRate) ch=\(inputFormat.channelCount) gain=\(session.inputGain) in=[\(inputsDesc)] out=[\(outputsDesc)]"
    )

    let channelRef = eventChannel
    // 每次启停采集独立持有抽取器，由 CoreAudio 回调线程独占访问，避免跨线程数据竞争
    let tapDecimator = Decimator3to1()
    inputNode.installTap(onBus: 0, bufferSize: 4096, format: inputFormat) { [weak self] buffer, _ in
      self?.handleAudioBuffer(buffer: buffer, channel: channelRef, decimator: tapDecimator)
    }

    do {
      engine.prepare()
      try engine.start()
      audioEngine = engine
      emitStatus(running: true, mode: currentMode, deviceName: "iPhone 麦克风", error: nil)
      return true
    } catch {
      inputNode.removeTap(onBus: 0)
      emitDiagnostic(category: "audio", message: "engine_start_failed error=\(error.localizedDescription)")
      emitStatus(
        running: false,
        mode: currentMode,
        deviceName: "iPhone 麦克风",
        error: "启动音频采集失败，请检查麦克风是否被其他应用占用"
      )
      return false
    }
  }

  @objc public func stopCapture(_ invoke: Invoke) {
    DispatchQueue.main.async {
      if self.shouldBeCapturing { self.reportPower(at: ProcessInfo.processInfo.systemUptime, ending: true) }
      self.shouldBeCapturing = false
      self.pendingRestartWork?.cancel()
      self.pendingRestartWork = nil
      self.stopAudioEngineOnMain()
      self.emitStatus(running: false, mode: self.currentMode, deviceName: "iPhone 麦克风", error: nil)
      invoke.resolve(["stopped": true] as JsonObject)
    }
  }

  @objc public func setOverlayEnabled(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(OverlayToggleArgs.self)
    DispatchQueue.main.async {
      if #available(iOS 15.0, *) {
        let ok = self.getPipController().setEnabled(
          args.enabled,
          rootView: self.manager.viewController?.view
        )
        if ok {
          invoke.resolve(["enabled": args.enabled] as JsonObject)
        } else {
          invoke.reject("当前设备暂不支持画中画悬浮歌词")
        }
      } else {
        invoke.reject("画中画悬浮歌词需要 iOS 15 及以上系统")
      }
    }
  }

  @objc public func sendDiagnostics(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(DiagnosticsArgs.self)
    DispatchQueue.main.async {
      if !args.share {
        let board = UIPasteboard.general
        let before = board.changeCount
        board.setItems([["public.utf8-plain-text": args.text]], options: [.localOnly: true])
        if board.changeCount == before {
          invoke.reject("复制未完成，请使用导出日志")
        } else {
          invoke.resolve(["sent": true] as JsonObject)
        }
        return
      }
      guard let presenter = self.manager.viewController, presenter.view.window != nil,
        presenter.presentedViewController == nil else {
        invoke.reject("请关闭其他窗口后再导出日志")
        return
      }
      let file = FileManager.default.temporaryDirectory
        .appendingPathComponent("OKayLyric-\(UUID().uuidString).json")
      do {
        try Data(args.text.utf8).write(to: file, options: [.atomic, .completeFileProtection])
      } catch {
        invoke.reject("保存日志失败，请检查可用空间")
        return
      }
      let sheet = UIActivityViewController(activityItems: [file], applicationActivities: nil)
      if let popover = sheet.popoverPresentationController {
        popover.sourceView = presenter.view
        popover.sourceRect = CGRect(x: presenter.view.bounds.midX, y: presenter.view.bounds.midY, width: 1, height: 1)
        popover.permittedArrowDirections = []
      }
      sheet.completionWithItemsHandler = { _, completed, _, error in
        try? FileManager.default.removeItem(at: file)
        if error != nil {
          invoke.reject("导出日志失败，请重试")
        } else {
          invoke.resolve(["sent": completed] as JsonObject)
        }
      }
      presenter.present(sheet, animated: true)
    }
  }

  @objc public func setLiveActivityEnabled(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(LiveActivityToggleArgs.self)
    DispatchQueue.main.async {
      #if canImport(ActivityKit)
      if #available(iOS 16.2, *) {
        let (actual, errMsg) = self.getLiveActivityController().setEnabled(args.enabled)
        if let err = errMsg {
          invoke.reject(err)
        } else {
          invoke.resolve(["enabled": actual] as JsonObject)
        }
        return
      }
      #endif
      invoke.reject("灵动岛实时歌词需要 iOS 16.2 及以上系统")
    }
  }

  @objc public func updateOverlayLyric(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(OverlayLyricArgs.self)
    DispatchQueue.main.async {
      if let nextTheme = args.theme, nextTheme != self.lastRootTheme {
        self.lastRootTheme = nextTheme
        if let webview = self.attachedWebView {
          self.configureWebViewEdgeToEdge(webview)
        }
      }
      if #available(iOS 15.0, *) {
        self.getPipController().updateLyric(
          title: args.title,
          artist: args.artist,
          prevLine: args.prevLine ?? "",
          currentLine: args.currentLine,
          nextLine: args.nextLine,
          translation: args.translation,
          layout: args.layout ?? "multi",
          theme: args.theme ?? "frost-light"
        )
      }
      #if canImport(ActivityKit)
      if #available(iOS 16.2, *) {
        self.getLiveActivityController().updateLyric(
          title: args.title,
          artist: args.artist,
          coverUrl: args.coverUrl ?? "",
          currentLine: args.currentLine,
          translation: args.translation,
          nextLine: args.nextLine,
          lineId: args.lineId ?? 0,
          lineProgressPct: args.lineProgressPct ?? 0,
          playing: args.playing
        )
      }
      #endif
      invoke.resolve(["ok": true] as JsonObject)
    }
  }

  @objc public func collectDiagnostics(_ invoke: Invoke) {
    DispatchQueue.main.async {
      invoke.resolve(self.buildDiagnosticsSnapshot())
    }
  }

  private func fmtRect(_ r: CGRect?) -> String {
    guard let r = r else { return "nil" }
    return String(format: "(%.1f,%.1f,%.1fx%.1f)", r.origin.x, r.origin.y, r.size.width, r.size.height)
  }

  private func fmtInsets(_ i: UIEdgeInsets?) -> String {
    guard let i = i else { return "nil" }
    return String(format: "t=%.1f,b=%.1f,l=%.1f,r=%.1f", i.top, i.bottom, i.left, i.right)
  }

  private func buildDiagnosticsSnapshot() -> NativeDiagnosticsResponse {
    let session = AVAudioSession.sharedInstance()
    let webview = attachedWebView
    let rootView = self.manager.viewController?.view ?? webview?.superview
    let window = rootView?.window
    let screen = UIScreen.main.bounds

    let inputs = session.currentRoute.inputs.map { "\($0.portType.rawValue):\($0.portName)" }.joined(separator: ",")
    let outputs = session.currentRoute.outputs.map { "\($0.portType.rawValue):\($0.portName)" }.joined(separator: ",")

    var pipRunning = false
    if #available(iOS 15.0, *) {
      pipRunning = (pipControllerBox as? PipLyricsController)?.isPipRunning() ?? false
    }
    var liveRunning = false
    #if canImport(ActivityKit)
    if #available(iOS 16.2, *) {
      liveRunning = (liveActivityBox as? LiveActivityController)?.isActive() ?? false
    }
    #endif

    let contentSize = webview.map { String(format: "%.1fx%.1f", $0.scrollView.contentSize.width, $0.scrollView.contentSize.height) } ?? "nil"

    return NativeDiagnosticsResponse(
      platform: "ios",
      iosVersion: UIDevice.current.systemVersion,
      screenBounds: fmtRect(screen),
      windowBounds: fmtRect(window?.bounds),
      rootViewFrame: fmtRect(rootView?.frame),
      rootSafeArea: fmtInsets(rootView?.safeAreaInsets),
      webviewFrame: fmtRect(webview?.frame),
      webviewBounds: fmtRect(webview?.bounds),
      scrollViewFrame: fmtRect(webview?.scrollView.frame),
      scrollContentInset: fmtInsets(webview?.scrollView.contentInset),
      scrollAdjustedInset: fmtInsets(webview?.scrollView.adjustedContentInset),
      insetBehavior: webview?.scrollView.contentInsetAdjustmentBehavior.rawValue ?? -1,
      scrollContentSize: contentSize,
      audioCategory: session.category.rawValue,
      audioMode: session.mode.rawValue,
      audioSampleRate: session.sampleRate,
      audioInputGain: session.inputGain,
      audioInputs: inputs,
      audioOutputs: outputs,
      engineRunning: audioEngine?.isRunning ?? false,
      pipActive: pipRunning,
      liveActivityActive: liveRunning
    )
  }

  private func emitLayoutDiagnostic(_ tag: String) {
    let d = buildDiagnosticsSnapshot()
    let msg = "tag=\(tag) screen=\(d.screenBounds) win=\(d.windowBounds) root=\(d.rootViewFrame) safe=\(d.rootSafeArea) wv=\(d.webviewFrame) sv=\(d.scrollViewFrame) adj=\(d.scrollAdjustedInset) beh=\(d.insetBehavior) cs=\(d.scrollContentSize)"
    emitDiagnostic(category: "layout", message: msg)
  }

  @objc public func getPermissions(_ invoke: Invoke) {
    DispatchQueue.main.async {
      invoke.resolve(self.currentPermissions())
    }
  }

  @objc public func requestPermission(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(RequestPermissionArgs.self)
    switch args.kind {
    case "microphone":
      AVAudioSession.sharedInstance().requestRecordPermission { [weak self] _ in
        DispatchQueue.main.async {
          guard let self = self else { return }
          invoke.resolve(self.currentPermissions())
        }
      }
    case "appleMusic":
      MPMediaLibrary.requestAuthorization { [weak self] _ in
        DispatchQueue.main.async {
          guard let self = self else { return }
          self.startAppleMusicMonitoringOnMain()
          self.pollAppleMusicSessionOnMain(force: true)
          invoke.resolve(self.currentPermissions())
        }
      }
    default:
      DispatchQueue.main.async {
        invoke.resolve(self.currentPermissions())
      }
    }
  }

  private func currentPermissions() -> PermissionsResponse {
    let micState: String
    switch AVAudioSession.sharedInstance().recordPermission {
    case .granted:
      micState = "granted"
    case .denied:
      micState = "denied"
    default:
      micState = "prompt"
    }

    let musicState: String
    switch MPMediaLibrary.authorizationStatus() {
    case .authorized:
      musicState = "granted"
    case .denied, .restricted:
      musicState = "denied"
    default:
      musicState = "prompt"
    }

    var pipSupported = false
    if #available(iOS 15.0, *) {
      pipSupported = getPipController().isSupported()
    }

    var liveStatus = "unsupported"
    #if canImport(ActivityKit)
    if #available(iOS 16.2, *) {
      liveStatus = getLiveActivityController().authorizationStatus()
    }
    #endif

    return PermissionsResponse(
      microphone: micState,
      overlay: pipSupported ? "granted" : "unsupported",
      mediaListener: "unsupported",
      appleMusic: musicState,
      playbackCaptureSupported: false,
      playbackCaptureGranted: false,
      pipSupported: pipSupported,
      liveActivity: liveStatus
    )
  }

  private func handleAudioBuffer(
    buffer: AVAudioPCMBuffer,
    channel: Channel?,
    decimator: Decimator3to1
  ) {
    guard let channel = channel, buffer.frameLength > 0 else { return }
    let format = buffer.format
    let frames = Int(buffer.frameLength)
    let channels = max(1, Int(format.channelCount))
    let rate = Int(format.sampleRate.rounded())
    guard rate > 0 else { return }

    var monoFloat = [Float](repeating: 0.0, count: frames)
    var sumSq: Float = 0.0

    if let floatChannels = buffer.floatChannelData {
      if channels == 1 {
        let ptr = floatChannels[0]
        for i in 0..<frames {
          let raw = ptr[i]
          let safe: Float = raw.isFinite ? max(-1.0, min(1.0, raw)) : 0.0
          monoFloat[i] = safe
          sumSq += safe * safe
        }
      } else if format.isInterleaved {
        let src = floatChannels[0]
        let inv = 1.0 / Float(channels)
        for i in 0..<frames {
          var sum: Float = 0
          let base = i * channels
          for ch in 0..<channels {
            let v = src[base + ch]
            if v.isFinite { sum += v }
          }
          let safe = max(-1.0, min(1.0, sum * inv))
          monoFloat[i] = safe
          sumSq += safe * safe
        }
      } else {
        let inv = 1.0 / Float(channels)
        for i in 0..<frames {
          var sum: Float = 0
          for ch in 0..<channels {
            let v = floatChannels[ch][i]
            if v.isFinite { sum += v }
          }
          let safe = max(-1.0, min(1.0, sum * inv))
          monoFloat[i] = safe
          sumSq += safe * safe
        }
      }
    } else if let int16Channels = buffer.int16ChannelData {
      let inv = 1.0 / Float(channels * 32768)
      if format.isInterleaved {
        let src = int16Channels[0]
        for i in 0..<frames {
          var sum: Float = 0
          let base = i * channels
          for ch in 0..<channels {
            sum += Float(src[base + ch])
          }
          let safe = max(-1.0, min(1.0, sum * inv))
          monoFloat[i] = safe
          sumSq += safe * safe
        }
      } else {
        for i in 0..<frames {
          var sum: Float = 0
          for ch in 0..<channels {
            sum += Float(int16Channels[ch][i])
          }
          let safe = max(-1.0, min(1.0, sum * inv))
          monoFloat[i] = safe
          sumSq += safe * safe
        }
      }
    } else {
      return
    }

    let rawRms = sqrt(sumSq / Float(max(1, frames)))

    // 48 kHz 原生输入直接走 15 阶低通 3:1 抽取至 16 kHz，跨桥体积减至 1/3；其余采样率透传给 Rust 63 阶重采样
    let outRate: Int
    let pcmData: Data
    if rate == 48000 {
      let decimated = decimator.process(monoFloat)
      guard !decimated.isEmpty else { return }
      pcmData = decimated.withUnsafeBufferPointer { Data(buffer: $0) }
      outRate = 16000
    } else {
      var mono16 = [Int16](repeating: 0, count: frames)
      for i in 0..<frames {
        mono16[i] = Int16(monoFloat[i] * 32767.0)
      }
      pcmData = mono16.withUnsafeBufferPointer { Data(buffer: $0) }
      outRate = rate
    }

    audioSendQueue.async { [weak self] in
      let event = AudioChunkEvent(
        encoding: "pcm16",
        data: pcmData.base64EncodedString(),
        sampleRate: outRate,
        channels: 1,
        isMicrophone: true
      )
      try? channel.send(event)

      guard let self = self else { return }
      self.chunksSentSinceLog += 1
      let now = Date().timeIntervalSince1970
      if now - self.lastAudioLogAt >= 6.0 {
        let cnt = self.chunksSentSinceLog
        self.chunksSentSinceLog = 0
        self.lastAudioLogAt = now
        let msg = String(format: "ios_pcm_heartbeat chunks=%d hwRate=%d outRate=%d rawRms=%.5f", cnt, rate, outRate, rawRms)
        let diag = DiagnosticEvent(category: "audio", message: msg)
        try? channel.send(diag)
        DispatchQueue.main.async { [weak self] in
          self?.reportPower(at: ProcessInfo.processInfo.systemUptime, ending: false)
        }
      }
    }
  }

  // 复用采音心跳，区分充电、退到后台和系统热状态变化。采样后恢复原有电量监测设置。
  private func reportPower(at now: TimeInterval, ending: Bool) {
    guard shouldBeCapturing, ending || lastPowerLogAt == 0 || now - lastPowerLogAt >= 120 else { return }
    lastPowerLogAt = ending ? 0 : now
    let device = UIDevice.current
    let monitoring = device.isBatteryMonitoringEnabled
    if !monitoring { device.isBatteryMonitoringEnabled = true }
    defer { if !monitoring { device.isBatteryMonitoringEnabled = false } }
    let level = device.batteryLevel
    let percent = level < 0 ? -1 : Int((level * 100).rounded())
    let process = ProcessInfo.processInfo
    let background = UIApplication.shared.applicationState == .background
    let msg = "ios_power battery=\(percent) state=\(device.batteryState.rawValue) thermal=\(process.thermalState.rawValue) lowPower=\(process.isLowPowerModeEnabled) background=\(background) ending=\(ending)"
    emitDiagnostic(category: "audio", message: msg)
  }

  private func ensureAudioObservers() {
    guard !audioObserversRegistered else { return }
    audioObserversRegistered = true
    let nc = NotificationCenter.default
    nc.addObserver(
      self,
      selector: #selector(handleAudioInterruption(_:)),
      name: AVAudioSession.interruptionNotification,
      object: nil
    )
    nc.addObserver(
      self,
      selector: #selector(handleAudioRouteChange(_:)),
      name: AVAudioSession.routeChangeNotification,
      object: nil
    )
  }

  @objc private func handleAudioInterruption(_ notification: Notification) {
    guard
      let info = notification.userInfo,
      let rawType = info[AVAudioSessionInterruptionTypeKey] as? UInt,
      let type = AVAudioSession.InterruptionType(rawValue: rawType)
    else { return }
    if type == .began {
      emitDiagnostic(category: "audio", message: "ios_interruption_began")
      return
    }
    let opts = (info[AVAudioSessionInterruptionOptionKey] as? UInt) ?? 0
    emitDiagnostic(category: "audio", message: "ios_interruption_ended opts=\(opts)")
    scheduleEngineRestart()
  }

  @objc private func handleAudioRouteChange(_ notification: Notification) {
    guard
      let info = notification.userInfo,
      let rawReason = info[AVAudioSessionRouteChangeReasonKey] as? UInt,
      let reason = AVAudioSession.RouteChangeReason(rawValue: rawReason)
    else { return }
    emitDiagnostic(category: "audio", message: "ios_route_change reason=\(rawReason)")
    switch reason {
    case .newDeviceAvailable, .oldDeviceUnavailable, .routeConfigurationChange:
      scheduleEngineRestart()
    default:
      break
    }
  }

  private func scheduleEngineRestart() {
    DispatchQueue.main.async { [weak self] in
      guard let self = self, self.shouldBeCapturing else { return }
      self.pendingRestartWork?.cancel()
      let work = DispatchWorkItem { [weak self] in
        guard let self = self, self.shouldBeCapturing else { return }
        _ = self.startAudioEngineOnMain()
      }
      self.pendingRestartWork = work
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.35, execute: work)
    }
  }

  private func startAppleMusicMonitoringOnMain() {
    guard hasEnteredForeground else { return }
    guard MPMediaLibrary.authorizationStatus() == .authorized else { return }
    if !appleMusicObserversRegistered {
      appleMusicObserversRegistered = true
      let player = MPMusicPlayerController.systemMusicPlayer
      player.beginGeneratingPlaybackNotifications()
      let nc = NotificationCenter.default
      nc.addObserver(
        self,
        selector: #selector(handleAppleMusicChanged),
        name: .MPMusicPlayerControllerNowPlayingItemDidChange,
        object: player
      )
      nc.addObserver(
        self,
        selector: #selector(handleAppleMusicChanged),
        name: .MPMusicPlayerControllerPlaybackStateDidChange,
        object: player
      )
    }
    if mediaTimer == nil {
      let timer = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in
        self?.pollAppleMusicSessionOnMain(force: false)
      }
      RunLoop.main.add(timer, forMode: .common)
      mediaTimer = timer
    }
    pollAppleMusicSessionOnMain(force: false)
  }

  @objc private func handleAppleMusicChanged() {
    DispatchQueue.main.async { [weak self] in
      self?.pollAppleMusicSessionOnMain(force: true)
    }
  }

  private func pollAppleMusicSessionOnMain(force: Bool) {
    guard let channel = eventChannel else { return }
    guard MPMediaLibrary.authorizationStatus() == .authorized else { return }
    let player = MPMusicPlayerController.systemMusicPlayer
    guard let item = player.nowPlayingItem,
      let title = item.title,
      !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    else {
      if lastMediaActive || force {
        lastMediaActive = false
        lastMediaTitle = ""
        lastMediaArtist = ""
        lastMediaPlaying = nil
        lastMediaPos = nil
        lastMediaSampledAt = nil
        let ev = MediaSessionEvent(
          active: false,
          title: "",
          artist: "",
          album: nil,
          appId: "com.apple.Music",
          durationSecs: nil,
          positionSecs: nil,
          playing: nil
        )
        try? channel.send(ev)
      }
      return
    }

    let artist = item.artist ?? ""
    let pbState = player.playbackState
    let playingOpt: Bool?
    switch pbState {
    case .playing:
      playingOpt = true
    case .paused, .stopped, .interrupted:
      playingOpt = false
    default:
      playingOpt = nil
    }
    let pos = player.currentPlaybackTime
    let validPos = pos.isFinite && pos >= 0 ? pos : nil
    let dur = item.playbackDuration
    let validDur = dur.isFinite && dur > 1.0 ? dur : nil
    let now = Date()

    var significantChange = force
      || !lastMediaActive
      || title != lastMediaTitle
      || artist != lastMediaArtist
      || playingOpt != lastMediaPlaying

    if !significantChange, let curPos = validPos, let prevPos = lastMediaPos {
      let elapsed = lastMediaSampledAt.map { max(0.0, now.timeIntervalSince($0)) } ?? 0.0
      let expected = (lastMediaPlaying == true) ? (prevPos + elapsed) : prevPos
      if abs(curPos - expected) > 1.2 {
        significantChange = true
      }
    } else if !significantChange, (validPos == nil) != (lastMediaPos == nil) {
      significantChange = true
    }

    if !significantChange {
      return
    }

    lastMediaActive = true
    lastMediaTitle = title
    lastMediaArtist = artist
    lastMediaPlaying = playingOpt
    lastMediaPos = validPos
    lastMediaSampledAt = now

    let ev = MediaSessionEvent(
      active: true,
      title: title,
      artist: artist,
      album: item.albumTitle,
      appId: "com.apple.Music",
      durationSecs: validDur,
      positionSecs: validPos,
      playing: playingOpt
    )
    try? channel.send(ev)
  }

  private func stopAudioEngineOnMain() {
    if let engine = audioEngine {
      engine.inputNode.removeTap(onBus: 0)
      engine.stop()
      audioEngine = nil
    }
  }

  private func emitStatus(running: Bool, mode: String, deviceName: String, error: String?) {
    guard let channel = eventChannel else { return }
    let ev = CaptureStatusEvent(
      running: running,
      mode: mode,
      deviceName: deviceName,
      error: error
    )
    try? channel.send(ev)
  }

  private func emitOverlayState(active: Bool, reason: String) {
    guard let channel = eventChannel else { return }
    let ev = OverlayStateEvent(active: active, reason: reason)
    try? channel.send(ev)
  }

  private func emitDiagnostic(category: String, message: String) {
    guard let channel = eventChannel else { return }
    let ev = DiagnosticEvent(category: category, message: message)
    try? channel.send(ev)
  }
}

@_cdecl("init_plugin_mobile_bridge")
public func initPlugin() -> Plugin {
  return MobileBridgePlugin()
}
