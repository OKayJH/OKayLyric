import AVFoundation
import AVKit
import Foundation
import MediaPlayer
import Tauri
import UIKit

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
  let currentLine: String
  let nextLine: String
  let translation: String
  let playing: Bool
  let state: String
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
  private var eventChannel: Channel?
  private var audioEngine: AVAudioEngine?
  private var audioConverter: AVAudioConverter?
  private var mediaTimer: Timer?
  private var lastMediaKey: String = ""
  private var currentMode: String = "auto"

  private var pipControllerBox: AnyObject?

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
    self.eventChannel = args.handler
    invoke.resolve(["ok": true] as JsonObject)
  }

  @objc public func startCapture(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(StartCaptureArgs.self)
    currentMode = args.mode ?? "auto"
    stopCaptureInternal()

    let session = AVAudioSession.sharedInstance()
    if session.recordPermission != .granted {
      emitStatus(
        running: false,
        mode: currentMode,
        deviceName: "iPhone 麦克风",
        error: "请先授予麦克风权限以开启听歌识曲"
      )
      invoke.resolve(["started": false] as JsonObject)
      return
    }

    do {
      try session.setCategory(
        .playAndRecord,
        mode: .measurement,
        options: [.mixWithOthers, .defaultToSpeaker, .allowBluetooth]
      )
      try session.setActive(true)
    } catch {
      emitStatus(
        running: false,
        mode: currentMode,
        deviceName: "iPhone 麦克风",
        error: "初始化音频会话失败: \(error.localizedDescription)"
      )
      invoke.resolve(["started": false] as JsonObject)
      return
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
      invoke.resolve(["started": false] as JsonObject)
      return
    }

    let targetFormat = AVAudioFormat(
      commonFormat: .pcmFormatInt16,
      sampleRate: 16000,
      channels: 1,
      interleaved: true
    )
    if let target = targetFormat {
      audioConverter = AVAudioConverter(from: inputFormat, to: target)
    }

    inputNode.installTap(onBus: 0, bufferSize: 4096, format: inputFormat) { [weak self] buffer, _ in
      self?.handleAudioBuffer(buffer: buffer, inputFormat: inputFormat, targetFormat: targetFormat)
    }

    do {
      engine.prepare()
      try engine.start()
      audioEngine = engine
      emitStatus(running: true, mode: currentMode, deviceName: "iPhone 麦克风", error: nil)
      startAppleMusicPolling()
      invoke.resolve(["started": true] as JsonObject)
    } catch {
      inputNode.removeTap(onBus: 0)
      emitStatus(
        running: false,
        mode: currentMode,
        deviceName: "iPhone 麦克风",
        error: "启动音频采集失败: \(error.localizedDescription)"
      )
      invoke.resolve(["started": false] as JsonObject)
    }
  }

  @objc public func stopCapture(_ invoke: Invoke) {
    stopCaptureInternal()
    emitStatus(running: false, mode: currentMode, deviceName: "iPhone 麦克风", error: nil)
    invoke.resolve(["stopped": true] as JsonObject)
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
      if #available(iOS 15.0, *) {
        self.getPipController().updateLyric(
          title: args.title,
          artist: args.artist,
          currentLine: args.currentLine,
          nextLine: args.nextLine,
          translation: args.translation
        )
      }
      invoke.resolve(["ok": true] as JsonObject)
    }
  }

  @objc public func getPermissions(_ invoke: Invoke) {
    invoke.resolve(currentPermissions())
  }

  @objc public func requestPermission(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(RequestPermissionArgs.self)
    switch args.kind {
    case "microphone":
      AVAudioSession.sharedInstance().requestRecordPermission { _ in
        DispatchQueue.main.async {
          invoke.resolve(self.currentPermissions())
        }
      }
    case "appleMusic":
      MPMediaLibrary.requestAuthorization { _ in
        DispatchQueue.main.async {
          invoke.resolve(self.currentPermissions())
        }
      }
    default:
      invoke.resolve(currentPermissions())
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

  private func handleAudioBuffer(
    buffer: AVAudioPCMBuffer,
    inputFormat: AVAudioFormat,
    targetFormat: AVAudioFormat?
  ) {
    guard let channel = eventChannel else { return }
    if let converter = audioConverter, let target = targetFormat {
      let ratio = target.sampleRate / max(1.0, inputFormat.sampleRate)
      let capacity = AVAudioFrameCount(max(1, Int(Double(buffer.frameLength) * ratio) + 64))
      guard let outBuffer = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: capacity) else {
        return
      }
      var provided = false
      var convErr: NSError?
      let status = converter.convert(to: outBuffer, error: &convErr) { _, outStatus in
        if provided {
          outStatus.pointee = .noDataNow
          return nil
        }
        provided = true
        outStatus.pointee = .haveData
        return buffer
      }
      if status != .error, outBuffer.frameLength > 0, let int16Ptr = outBuffer.int16ChannelData {
        let byteLen = Int(outBuffer.frameLength) * MemoryLayout<Int16>.size
        let data = Data(bytes: int16Ptr[0], count: byteLen)
        let event = AudioChunkEvent(
          encoding: "pcm16",
          data: data.base64EncodedString(),
          sampleRate: 16000,
          channels: 1,
          isMicrophone: true
        )
        try? channel.send(event)
        return
      }
    }

    // 转换器不可用时直接发送单声道 Float32，由 Rust 端重采样
    if let floatPtr = buffer.floatChannelData, buffer.frameLength > 0 {
      let byteLen = Int(buffer.frameLength) * MemoryLayout<Float>.size
      let data = Data(bytes: floatPtr[0], count: byteLen)
      let event = AudioChunkEvent(
        encoding: "f32",
        data: data.base64EncodedString(),
        sampleRate: Int(inputFormat.sampleRate),
        channels: 1,
        isMicrophone: true
      )
      try? channel.send(event)
    }
  }

  private func startAppleMusicPolling() {
    DispatchQueue.main.async {
      self.mediaTimer?.invalidate()
      self.mediaTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
        self?.pollAppleMusicSession()
      }
    }
  }

  private func pollAppleMusicSession() {
    guard let channel = eventChannel else { return }
    guard MPMediaLibrary.authorizationStatus() == .authorized else { return }
    let player = MPMusicPlayerController.systemMusicPlayer
    guard let item = player.nowPlayingItem,
      let title = item.title,
      !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    else {
      if !lastMediaKey.isEmpty {
        lastMediaKey = ""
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
    let isPlaying = player.playbackState == .playing
    let pos = player.currentPlaybackTime
    let validPos = pos.isFinite && pos >= 0 ? pos : nil
    let dur = item.playbackDuration
    let validDur = dur.isFinite && dur > 1.0 ? dur : nil

    let key = "\(title)|\(artist)|\(isPlaying)|\(Int((validPos ?? 0) / 2))"
    if key == lastMediaKey {
      return
    }
    lastMediaKey = key

    let ev = MediaSessionEvent(
      active: true,
      title: title,
      artist: artist,
      album: item.albumTitle,
      appId: "com.apple.Music",
      durationSecs: validDur,
      positionSecs: validPos,
      playing: isPlaying
    )
    try? channel.send(ev)
  }

  private func stopCaptureInternal() {
    DispatchQueue.main.async {
      self.mediaTimer?.invalidate()
      self.mediaTimer = nil
    }
    if let engine = audioEngine {
      engine.inputNode.removeTap(onBus: 0)
      engine.stop()
      audioEngine = nil
    }
    audioConverter = nil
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
