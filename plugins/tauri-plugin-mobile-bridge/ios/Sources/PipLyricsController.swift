import AVFoundation
import AVKit
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import UIKit

/// iOS 画中画跨应用悬浮歌词控制器（高清晰宽幅画布 + 自动换行防截断 + 轻点返回应用）。
@available(iOS 15.0, *)
final class PipLyricsController: NSObject,
  AVPictureInPictureControllerDelegate,
  AVPictureInPictureSampleBufferPlaybackDelegate
{
  // 更宽高清画布比例，配合自动换行与动态字号缩放，避免长句英文和译文出现省略号截断
  private let width = 960
  private let height = 310

  private var hostView: UIView?
  private var displayLayer: AVSampleBufferDisplayLayer?
  private var pipController: AVPictureInPictureController?
  /// 用户是否开启了画中画（对应主界面按钮黑色激活态）：开启后切至桌面自动浮现，回到应用自动收起但保持开启，关闭后彻底销毁绝不自动弹出。
  private var userArmed = false
  private var isPresenting = false
  private var isRestoringToApp = false
  private var suppressDisableOnStop = false

  var onStateChanged: ((Bool, String) -> Void)?
  var onDiagnostic: ((String, String) -> Void)?

  private var lastTitle = "OKayLyric"
  private var lastPrevLine = ""
  private var lastMainLine = "等待播放音乐"
  private var lastNextLine = ""
  private var lastTranslation = ""
  private var currentLayout = "multi"
  private var currentTheme = "frost-light"

  deinit {
    teardownPip()
  }

  func isSupported() -> Bool {
    return AVPictureInPictureController.isPictureInPictureSupported()
  }

  func isPipRunning() -> Bool {
    return isPresenting || (pipController?.isPictureInPictureActive ?? false)
  }

  func isArmed() -> Bool {
    return userArmed
  }

  func setEnabled(_ enabled: Bool, rootView: UIView?) -> Bool {
    guard isSupported() else { return false }
    if enabled {
      userArmed = true
      suppressDisableOnStop = false
      isRestoringToApp = false
      ensurePlaybackAudioSessionForPip()
      ensureSetup(rootView: rootView)
      pipController?.canStartPictureInPictureAutomaticallyFromInline = true
      renderCurrentFrame()
      pipController?.invalidatePlaybackState()
      onDiagnostic?("pip", "armed_for_background")
      onStateChanged?(true, "pip_armed")
      return true
    } else {
      userArmed = false
      teardownPip()
      onDiagnostic?("pip", "disarmed_and_torn_down")
      onStateChanged?(false, "stopped_by_user")
      return true
    }
  }

  /// 即将退入后台前刷新一帧并确认内联自动画中画开关状态，确保开启时必定浮现、关闭时绝不弹出。
  func onAppWillResignActive(rootView: UIView?) {
    if !userArmed {
      teardownPip()
      return
    }
    ensurePlaybackAudioSessionForPip()
    ensureSetup(rootView: rootView)
    pipController?.canStartPictureInPictureAutomaticallyFromInline = true
    renderCurrentFrame()
    pipController?.invalidatePlaybackState()
  }

  /// 回到应用前台时自动收起浮窗，但保持 `userArmed == true`（按钮维持黑色激活态），下次切出仍会自动浮现。
  func onAppDidBecomeActive(rootView: UIView?) {
    if !userArmed {
      teardownPip()
      return
    }
    if let controller = pipController, controller.isPictureInPictureActive {
      suppressDisableOnStop = true
      controller.stopPictureInPicture()
      onDiagnostic?("pip", "stopping_on_foreground_keep_armed")
      return
    }
    ensureSetup(rootView: rootView)
    pipController?.canStartPictureInPictureAutomaticallyFromInline = true
    renderCurrentFrame()
    pipController?.invalidatePlaybackState()
  }

  private func teardownPip() {
    if let controller = pipController {
      controller.canStartPictureInPictureAutomaticallyFromInline = false
      controller.delegate = nil
      if controller.isPictureInPictureActive {
        controller.stopPictureInPicture()
      }
    }
    displayLayer?.flushAndRemoveImage()
    displayLayer?.removeFromSuperlayer()
    hostView?.removeFromSuperview()
    pipController = nil
    displayLayer = nil
    hostView = nil
    isPresenting = false
    isRestoringToApp = false
    suppressDisableOnStop = false
  }

  /// 远程同步或未开麦克风时也需激活支持后台播放的音频会话，否则系统会拒绝启动画中画。
  private func ensurePlaybackAudioSessionForPip() {
    let session = AVAudioSession.sharedInstance()
    if session.category == .playAndRecord {
      return
    }
    do {
      try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
      try session.setActive(true)
    } catch {
      // 忽略音频会话配置受限异常，继续尝试启动画中画
    }
  }

  func updateLyric(
    title: String,
    artist: String,
    prevLine: String,
    currentLine: String,
    nextLine: String,
    translation: String,
    layout: String,
    theme: String
  ) {
    let nextTitle: String
    if !title.isEmpty && !artist.isEmpty {
      nextTitle = "\(title) - \(artist)"
    } else if !title.isEmpty {
      nextTitle = title
    } else {
      nextTitle = "OKayLyric"
    }
    let nextMain = currentLine.isEmpty ? "等待播放音乐" : currentLine

    let changed = nextTitle != lastTitle
      || prevLine != lastPrevLine
      || nextMain != lastMainLine
      || nextLine != lastNextLine
      || translation != lastTranslation
      || layout != currentLayout
      || theme != currentTheme

    lastTitle = nextTitle
    lastPrevLine = prevLine
    lastMainLine = nextMain
    lastNextLine = nextLine
    lastTranslation = translation
    currentLayout = layout
    currentTheme = theme

    if changed && (userArmed || isPresenting || (pipController?.isPictureInPictureActive ?? false)) {
      renderCurrentFrame()
    }
  }

  private func ensureSetup(rootView: UIView?) {
    if let existingHost = hostView, pipController != nil {
      if existingHost.superview == nil, let target = rootView ?? activeWindow() {
        target.addSubview(existingHost)
      }
      return
    }
    let layer = AVSampleBufferDisplayLayer()
    layer.videoGravity = .resizeAspect
    layer.frame = CGRect(x: 0, y: 0, width: 1, height: 1)

    let container = UIView(frame: CGRect(x: 0, y: 0, width: 1, height: 1))
    container.alpha = 0.01
    container.isUserInteractionEnabled = false
    container.layer.addSublayer(layer)

    if let target = rootView ?? activeWindow() {
      target.addSubview(container)
    }

    let source = AVPictureInPictureController.ContentSource(
      sampleBufferDisplayLayer: layer,
      playbackDelegate: self
    )
    let controller = AVPictureInPictureController(contentSource: source)
    controller.delegate = self
    controller.canStartPictureInPictureAutomaticallyFromInline = true
    // 隐藏无关的快进/快退按钮，轻点画中画时直接凸显系统返回应用（右上角展开）与关闭入口
    controller.requiresLinearPlayback = true

    self.hostView = container
    self.displayLayer = layer
    self.pipController = controller
  }

  private func activeWindow() -> UIWindow? {
    for scene in UIApplication.shared.connectedScenes {
      if let windowScene = scene as? UIWindowScene {
        if let keyWindow = windowScene.windows.first(where: { $0.isKeyWindow }) {
          return keyWindow
        }
        if let first = windowScene.windows.first {
          return first
        }
      }
    }
    return nil
  }

  private func renderCurrentFrame() {
    guard let layer = displayLayer else { return }
    if layer.status == .failed {
      layer.flush()
    }
    guard let pixelBuffer = createFramePixelBuffer() else { return }
    guard let sampleBuffer = wrapSampleBuffer(pixelBuffer: pixelBuffer) else { return }
    layer.enqueue(sampleBuffer)
  }

  private func createFramePixelBuffer() -> CVPixelBuffer? {
    var pixelBuffer: CVPixelBuffer?
    let attrs: [CFString: Any] = [
      kCVPixelBufferCGImageCompatibilityKey: true,
      kCVPixelBufferCGBitmapContextCompatibilityKey: true,
      kCVPixelBufferIOSurfacePropertiesKey: [:] as [String: Any],
    ]
    let status = CVPixelBufferCreate(
      kCFAllocatorDefault,
      width,
      height,
      kCVPixelFormatType_32BGRA,
      attrs as CFDictionary,
      &pixelBuffer
    )
    guard status == kCVReturnSuccess, let buffer = pixelBuffer else {
      return nil
    }

    CVPixelBufferLockBaseAddress(buffer, [])
    defer { CVPixelBufferUnlockBaseAddress(buffer, []) }

    guard let baseAddress = CVPixelBufferGetBaseAddress(buffer) else { return nil }
    let bytesPerRow = CVPixelBufferGetBytesPerRow(buffer)
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    let bitmapInfo =
      CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue

    guard
      let ctx = CGContext(
        data: baseAddress,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: bytesPerRow,
        space: colorSpace,
        bitmapInfo: bitmapInfo
      )
    else {
      return nil
    }

    // UIKit 坐标系翻转（原点位于左上角）
    ctx.translateBy(x: 0, y: CGFloat(height))
    ctx.scaleBy(x: 1, y: -1)

    UIGraphicsPushContext(ctx)
    defer { UIGraphicsPopContext() }

    let isLight = currentTheme == "frost-light"
    let gradientColors = isLight
      ? [
        UIColor(red: 0.975, green: 0.97, blue: 0.99, alpha: 1.0).cgColor,
        UIColor(red: 0.935, green: 0.925, blue: 0.965, alpha: 1.0).cgColor,
      ]
      : [
        UIColor(red: 0.16, green: 0.09, blue: 0.21, alpha: 1.0).cgColor,
        UIColor(red: 0.09, green: 0.06, blue: 0.14, alpha: 1.0).cgColor,
      ]
    if let gradient = CGGradient(
      colorsSpace: colorSpace,
      colors: gradientColors as CFArray,
      locations: [0.0, 1.0]
    ) {
      ctx.drawLinearGradient(
        gradient,
        start: CGPoint(x: 0, y: 0),
        end: CGPoint(x: CGFloat(width), y: CGFloat(height)),
        options: []
      )
    }

    let inkPrimary = isLight ? UIColor(red: 0.086, green: 0.078, blue: 0.114, alpha: 1.0) : UIColor.white
    let inkSecondary = isLight
      ? UIColor(red: 0.086, green: 0.078, blue: 0.114, alpha: 0.68)
      : UIColor(white: 1.0, alpha: 0.74)
    let inkMuted = isLight
      ? UIColor(red: 0.086, green: 0.078, blue: 0.114, alpha: 0.42)
      : UIColor(white: 1.0, alpha: 0.44)

    let singleLineStyle = NSMutableParagraphStyle()
    singleLineStyle.alignment = .center
    singleLineStyle.lineBreakMode = .byTruncatingTail

    let padX: CGFloat = 34
    let contentW = CGFloat(width) - padX * 2

    // 顶部曲目标题
    let headerAttrs: [NSAttributedString.Key: Any] = [
      .font: UIFont.systemFont(ofSize: 22, weight: .semibold),
      .foregroundColor: inkMuted,
      .paragraphStyle: singleLineStyle,
    ]
    (lastTitle as NSString).draw(
      in: CGRect(x: padX, y: 18, width: contentW, height: 30),
      withAttributes: headerAttrs
    )

    if currentLayout == "single" {
      drawAutoFitWrappedText(
        lastMainLine,
        in: CGRect(x: padX, y: 66, width: contentW, height: 220),
        maxFontSize: 46,
        minFontSize: 26,
        weight: .bold,
        color: inkPrimary
      )
    } else if currentLayout == "compact" {
      let secondary = lastTranslation.isEmpty ? lastNextLine : lastTranslation
      if secondary.isEmpty {
        drawAutoFitWrappedText(
          lastMainLine,
          in: CGRect(x: padX, y: 68, width: contentW, height: 210),
          maxFontSize: 44,
          minFontSize: 26,
          weight: .bold,
          color: inkPrimary
        )
      } else {
        drawAutoFitWrappedText(
          lastMainLine,
          in: CGRect(x: padX, y: 62, width: contentW, height: 132),
          maxFontSize: 40,
          minFontSize: 24,
          weight: .bold,
          color: inkPrimary
        )
        drawAutoFitWrappedText(
          secondary,
          in: CGRect(x: padX, y: 202, width: contentW, height: 88),
          maxFontSize: 28,
          minFontSize: 20,
          weight: .medium,
          color: inkSecondary
        )
      }
    } else {
      // 多行模式：上一句（弱化）+ 当前句（自动换行完整显示）+ 译文或下一句
      if !lastPrevLine.isEmpty {
        let prevAttrs: [NSAttributedString.Key: Any] = [
          .font: UIFont.systemFont(ofSize: 21, weight: .medium),
          .foregroundColor: inkMuted,
          .paragraphStyle: singleLineStyle,
        ]
        (lastPrevLine as NSString).draw(
          in: CGRect(x: padX, y: 54, width: contentW, height: 28),
          withAttributes: prevAttrs
        )
      }

      let mainTop: CGFloat = lastPrevLine.isEmpty ? 64 : 88
      let hasTrans = !lastTranslation.isEmpty
      let hasNext = !lastNextLine.isEmpty
      let mainHeight: CGFloat = (hasTrans && hasNext) ? 104 : 122

      drawAutoFitWrappedText(
        lastMainLine,
        in: CGRect(x: padX, y: mainTop, width: contentW, height: mainHeight),
        maxFontSize: 38,
        minFontSize: 23,
        weight: .bold,
        color: inkPrimary
      )

      if hasTrans {
        let transTop = mainTop + mainHeight + 4
        let transHeight: CGFloat = hasNext ? 54 : 84
        drawAutoFitWrappedText(
          lastTranslation,
          in: CGRect(x: padX, y: transTop, width: contentW, height: transHeight),
          maxFontSize: 25,
          minFontSize: 19,
          weight: .medium,
          color: inkSecondary
        )
      }

      if hasNext {
        let nextY: CGFloat = hasTrans ? 268 : (mainTop + mainHeight + 12)
        let nextAttrs: [NSAttributedString.Key: Any] = [
          .font: UIFont.systemFont(ofSize: 22, weight: .medium),
          .foregroundColor: hasTrans ? inkMuted : inkSecondary,
          .paragraphStyle: singleLineStyle,
        ]
        (lastNextLine as NSString).draw(
          in: CGRect(x: padX, y: nextY, width: contentW, height: 30),
          withAttributes: nextAttrs
        )
      }
    }

    return buffer
  }

  /// 根据矩形区域自动换行并自适应缩放字号，垂直居中绘制完整歌词，彻底消除长句被 `...` 截断的问题。
  private func drawAutoFitWrappedText(
    _ text: String,
    in box: CGRect,
    maxFontSize: CGFloat,
    minFontSize: CGFloat,
    weight: UIFont.Weight,
    color: UIColor
  ) {
    let style = NSMutableParagraphStyle()
    style.alignment = .center
    style.lineBreakMode = .byWordWrapping
    style.lineSpacing = 3

    var chosenSize = maxFontSize
    var chosenRect = CGRect.zero
    let nsText = text as NSString
    let options: NSStringDrawingOptions = [.usesLineFragmentOrigin, .usesFontLeading]

    while chosenSize >= minFontSize {
      let attrs: [NSAttributedString.Key: Any] = [
        .font: UIFont.systemFont(ofSize: chosenSize, weight: weight),
        .paragraphStyle: style,
      ]
      let measured = nsText.boundingRect(
        with: CGSize(width: box.width, height: .greatestFiniteMagnitude),
        options: options,
        attributes: attrs,
        context: nil
      )
      chosenRect = measured
      if measured.height <= box.height {
        break
      }
      chosenSize -= 2
    }

    let finalAttrs: [NSAttributedString.Key: Any] = [
      .font: UIFont.systemFont(ofSize: max(minFontSize, chosenSize), weight: weight),
      .foregroundColor: color,
      .paragraphStyle: style,
    ]
    let drawHeight = min(box.height, ceil(chosenRect.height))
    let yOffset = box.minY + max(0, (box.height - drawHeight) / 2)
    let drawRect = CGRect(x: box.minX, y: yOffset, width: box.width, height: drawHeight)
    nsText.draw(
      with: drawRect,
      options: [.usesLineFragmentOrigin, .usesFontLeading, .truncatesLastVisibleLine],
      attributes: finalAttrs,
      context: nil
    )
  }

  private func wrapSampleBuffer(pixelBuffer: CVPixelBuffer) -> CMSampleBuffer? {
    var formatDesc: CMVideoFormatDescription?
    let fmtStatus = CMVideoFormatDescriptionCreateForImageBuffer(
      allocator: kCFAllocatorDefault,
      imageBuffer: pixelBuffer,
      formatDescriptionOut: &formatDesc
    )
    guard fmtStatus == noErr, let desc = formatDesc else { return nil }

    var timing = CMSampleTimingInfo(
      duration: CMTime(value: 1, timescale: 30),
      presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()),
      decodeTimeStamp: .invalid
    )
    var sampleBuffer: CMSampleBuffer?
    let sbStatus = CMSampleBufferCreateReadyWithImageBuffer(
      allocator: kCFAllocatorDefault,
      imageBuffer: pixelBuffer,
      formatDescription: desc,
      sampleTiming: &timing,
      sampleBufferOut: &sampleBuffer
    )
    guard sbStatus == noErr, let created = sampleBuffer else { return nil }

    if let attachments = CMSampleBufferGetSampleAttachmentsArray(created, createIfNecessary: true) {
      let rawDict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
      CFDictionarySetValue(
        rawDict,
        Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
        Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
      )
    }
    return created
  }

  // MARK: - AVPictureInPictureSampleBufferPlaybackDelegate

  func pictureInPictureController(
    _ pictureInPictureController: AVPictureInPictureController,
    setPlaying playing: Bool
  ) {}

  func pictureInPictureControllerTimeRangeForPlayback(
    _ pictureInPictureController: AVPictureInPictureController
  ) -> CMTimeRange {
    return CMTimeRange(start: .zero, duration: .positiveInfinity)
  }

  func pictureInPictureControllerIsPlaybackPaused(
    _ pictureInPictureController: AVPictureInPictureController
  ) -> Bool {
    return false
  }

  func pictureInPictureController(
    _ pictureInPictureController: AVPictureInPictureController,
    didTransitionToRenderSize newRenderSize: CMVideoDimensions
  ) {
    renderCurrentFrame()
  }

  func pictureInPictureController(
    _ pictureInPictureController: AVPictureInPictureController,
    skipByInterval skipInterval: CMTime,
    completion completionHandler: @escaping () -> Void
  ) {
    completionHandler()
  }

  func pictureInPictureController(
    _ pictureInPictureController: AVPictureInPictureController,
    restoreUserInterfaceForPictureInPictureStopWithCompletionHandler completionHandler: @escaping (Bool) -> Void
  ) {
    // 轻点画中画返回应用入口时直接恢复 OKayLyric 主界面，并标记保留画中画激活状态
    isRestoringToApp = true
    completionHandler(true)
  }

  func pictureInPictureControllerDidStartPictureInPicture(
    _ pictureInPictureController: AVPictureInPictureController
  ) {
    isPresenting = true
    onDiagnostic?("pip", "presented_in_background armed=\(userArmed)")
    if !userArmed {
      // 防御性清理：若用户已关闭画中画但系统残留启动，立即中止并销毁
      teardownPip()
      onStateChanged?(false, "pip_stopped_unarmed")
    } else if UIApplication.shared.applicationState == .active {
      // 极端竞态保护：用户回前台瞬间画中画刚完成启动时自动收起浮窗并维持按钮激活态
      suppressDisableOnStop = true
      pictureInPictureController.stopPictureInPicture()
    }
  }

  func pictureInPictureController(
    _ pictureInPictureController: AVPictureInPictureController,
    failedToStartPictureInPictureWithError error: Error
  ) {
    isPresenting = false
    onDiagnostic?("pip", "start_failed error=\(error.localizedDescription)")
  }

  func pictureInPictureControllerDidStopPictureInPicture(
    _ pictureInPictureController: AVPictureInPictureController
  ) {
    isPresenting = false
    let returningToForeground =
      suppressDisableOnStop
      || isRestoringToApp
      || UIApplication.shared.applicationState != .background
    suppressDisableOnStop = false
    isRestoringToApp = false

    if userArmed && returningToForeground {
      // 回到应用前台导致浮窗收起：保持按钮黑色激活态，并刷新首帧以便下次切出自动再浮现
      pipController?.canStartPictureInPictureAutomaticallyFromInline = true
      renderCurrentFrame()
      pipController?.invalidatePlaybackState()
      onDiagnostic?("pip", "hidden_on_foreground_stay_armed")
      return
    }

    // 用户在桌面/其他应用中主动点击画中画关闭叉号：彻底关闭并同步按钮回未激活状态
    userArmed = false
    teardownPip()
    onDiagnostic?("pip", "closed_externally")
    onStateChanged?(false, "pip_closed_by_user")
  }
}
