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

private struct OverlayLyricArgs: Decodable {
  let title: String
  let artist: String
  let prevLine: String?
  let currentLine: String
  let nextLine: String
  let translation: String
  let playing: Bool
  let state: String
  let layout: String?
  let opacityPct: Int?
  let theme: String?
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
  private var audioObserversRegistered: Bool = false
  private var appleMusicObserversRegistered: Bool = false
  private var pendingRestartWork: DispatchWorkItem?

  private var pipControllerBox: AnyObject?
  private weak var attachedWebView: WKWebView?
  private var lastRootTheme: String = "frost-light"
  private var layoutObserversRegistered: Bool = false

  @objc public override func load(webview: WKWebView) {
    super.load(webview: webview)
    DispatchQueue.main.async { [weak self] in
      guard let self = self else { return }
      self.attachedWebView = webview
      self.configureWebViewEdgeToEdge(webview)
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
          selector: #selector(self.handleLayoutRefresh),
          name: UIApplication.didBecomeActiveNotification,
          object: nil
        )
      }
    }
  }

  @objc private func handleLayoutRefresh() {
    DispatchQueue.main.async { [weak self] in
      guard let self = self, let webview = self.attachedWebView else { return }
      self.configureWebViewEdgeToEdge(webview)
    }
  }

  /// 消除 iOS WKWebView 默认安全区自动内边距造成的底部黑条，令界面铺满刘海屏至底部指示条全屏边缘。
  private func configureWebViewEdgeToEdge(_ webview: WKWebView) {
    webview.scrollView.contentInsetAdjustmentBehavior = .never
    webview.scrollView.automaticallyAdjustsScrollIndicatorInsets = false
    webview.scrollView.bounces = false
    webview.scrollView.isScrollEnabled = false
    webview.isOpaque = false
    webview.backgroundColor = .clear
    webview.scrollView.backgroundColor = .clear

    let themeBg = rootColorForTheme(lastRootTheme)
    if #available(iOS 15.0, *) {
      webview.underPageBackgroundColor = themeBg
    }
    if let rootView = self.manager.viewController?.view ?? webview.superview {
      rootView.backgroundColor = themeBg
      rootView.window?.backgroundColor = themeBg
      webview.translatesAutoresizingMaskIntoConstraints = true
      webview.frame = rootView.bounds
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
    pipControllerBox = created
    return created
  }

  @objc public func registerEventChannel(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(RegisterChannelArgs.self)
    DispatchQueue.main.async {
      self.eventChannel = args.handler
      self.ensureAudioObservers()
      // 解耦 Apple Music 与麦克风权限：授权音乐媒体库后即可即时直连同步
      self.startAppleMusicMonitoringOnMain()
      invoke.resolve(["ok": true] as JsonObject)
    }
  }

  @objc public func startCapture(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(StartCaptureArgs.self)
    let mode = args.mode ?? "auto"
    DispatchQueue.main.async {
      self.currentMode = mode
      self.shouldBeCapturing = true
      self.ensureAudioObservers()
      self.startAppleMusicMonitoringOnMain()
      let started = self.startAudioEngineOnMain()
      invoke.resolve(["started": started] as JsonObject)
    }
  }

  private func startAudioEngineOnMain() -> Bool {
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
      // 使用 .default 保持 iPhone 主麦正常硬件增益与宽频灵敏度（避免 .measurement 关闭增益导致拾音偏弱），
      // 并保留 .mixWithOthers 与 .allowBluetoothA2DP 避免压低外放音量或降质为通话单声道
      try session.setCategory(
        .playAndRecord,
        mode: .default,
        options: [.mixWithOthers, .defaultToSpeaker, .allowBluetoothA2DP]
      )
      try session.setActive(true)
    } catch {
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

    let channelRef = eventChannel
    // 直接透传原生采样率单声道 PCM 给 Rust 63 阶 Sinc 重采样器，消除 AVAudioConverter 帧边界断层
    inputNode.installTap(onBus: 0, bufferSize: 4096, format: inputFormat) { [weak self] buffer, _ in
      self?.handleAudioBuffer(buffer: buffer, channel: channelRef)
    }

    do {
      engine.prepare()
      try engine.start()
      audioEngine = engine
      emitStatus(running: true, mode: currentMode, deviceName: "iPhone 麦克风", error: nil)
      return true
    } catch {
      inputNode.removeTap(onBus: 0)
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
      invoke.resolve(["ok": true] as JsonObject)
    }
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

    return PermissionsResponse(
      microphone: micState,
      overlay: pipSupported ? "granted" : "unsupported",
      mediaListener: "unsupported",
      appleMusic: musicState,
      playbackCaptureSupported: false,
      playbackCaptureGranted: false,
      pipSupported: pipSupported
    )
  }

  private func handleAudioBuffer(buffer: AVAudioPCMBuffer, channel: Channel?) {
    guard let channel = channel, buffer.frameLength > 0 else { return }
    let format = buffer.format
    let frames = Int(buffer.frameLength)
    let channels = max(1, Int(format.channelCount))
    let rate = Int(format.sampleRate.rounded())
    guard rate > 0 else { return }

    if let floatChannels = buffer.floatChannelData {
      // 转为 16-bit 单声道 PCM 降低跨桥 Base64 负载一半，同时保留完整声纹精度交由 Rust 63 阶重采样
      var mono = [Int16](repeating: 0, count: frames)
      if channels == 1 {
        let ptr = floatChannels[0]
        for i in 0..<frames {
          let raw = ptr[i]
          let safe: Float = raw.isFinite ? raw : 0.0
          let clamped = max(-1.0, min(1.0, safe))
          mono[i] = Int16(clamped * 32767.0)
        }
      } else if format.isInterleaved {
        let src = floatChannels[0]
        let inv = 1.0 / Float(channels)
        for i in 0..<frames {
          var sum: Float = 0
          let base = i * channels
          for ch in 0..<channels {
            let v = src[base + ch]
            if v.isFinite {
              sum += v
            }
          }
          let clamped = max(-1.0, min(1.0, sum * inv))
          mono[i] = Int16(clamped * 32767.0)
        }
      } else {
        let inv = 1.0 / Float(channels)
        for i in 0..<frames {
          var sum: Float = 0
          for ch in 0..<channels {
            let v = floatChannels[ch][i]
            if v.isFinite {
              sum += v
            }
          }
          let clamped = max(-1.0, min(1.0, sum * inv))
          mono[i] = Int16(clamped * 32767.0)
        }
      }
      let pcmData = mono.withUnsafeBufferPointer { Data(buffer: $0) }

      audioSendQueue.async {
        let event = AudioChunkEvent(
          encoding: "pcm16",
          data: pcmData.base64EncodedString(),
          sampleRate: rate,
          channels: 1,
          isMicrophone: true
        )
        try? channel.send(event)
      }
      return
    }

    if let int16Channels = buffer.int16ChannelData {
      let pcmData: Data
      if channels == 1 {
        pcmData = Data(bytes: int16Channels[0], count: frames * MemoryLayout<Int16>.size)
      } else if format.isInterleaved {
        let src = int16Channels[0]
        var mono = [Int16](repeating: 0, count: frames)
        for i in 0..<frames {
          var sum: Int32 = 0
          let base = i * channels
          for ch in 0..<channels {
            sum += Int32(src[base + ch])
          }
          mono[i] = Int16(clamping: sum / Int32(channels))
        }
        pcmData = mono.withUnsafeBufferPointer { Data(buffer: $0) }
      } else {
        var mono = [Int16](repeating: 0, count: frames)
        for i in 0..<frames {
          var sum: Int32 = 0
          for ch in 0..<channels {
            sum += Int32(int16Channels[ch][i])
          }
          mono[i] = Int16(clamping: sum / Int32(channels))
        }
        pcmData = mono.withUnsafeBufferPointer { Data(buffer: $0) }
      }

      audioSendQueue.async {
        let event = AudioChunkEvent(
          encoding: "pcm16",
          data: pcmData.base64EncodedString(),
          sampleRate: rate,
          channels: 1,
          isMicrophone: true
        )
        try? channel.send(event)
      }
    }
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
      let type = AVAudioSession.InterruptionType(rawValue: rawType),
      type == .ended
    else { return }
    scheduleEngineRestart()
  }

  @objc private func handleAudioRouteChange(_ notification: Notification) {
    guard
      let info = notification.userInfo,
      let rawReason = info[AVAudioSessionRouteChangeReasonKey] as? UInt,
      let reason = AVAudioSession.RouteChangeReason(rawValue: rawReason)
    else { return }
    // 忽略自身调用 setCategory / setActive 触发的 .categoryChange / .override，避免无限重启循环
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
}

@_cdecl("init_plugin_mobile_bridge")
public func initPlugin() -> Plugin {
  return MobileBridgePlugin()
}
