import AVFoundation
import AVKit
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import UIKit

/// iOS 画中画跨应用悬浮歌词控制器（基于 AVSampleBufferDisplayLayer 实时渲染歌词帧）。
@available(iOS 15.0, *)
final class PipLyricsController: NSObject,
  AVPictureInPictureControllerDelegate,
  AVPictureInPictureSampleBufferPlaybackDelegate
{
  private let width = 640
  private let height = 220

  private var hostView: UIView?
  private var displayLayer: AVSampleBufferDisplayLayer?
  private var pipController: AVPictureInPictureController?
  private var pendingStartWork: DispatchWorkItem?
  private var isActive = false

  private var lastTitle = "OKayLyric"
  private var lastMainLine = "等待播放音乐"
  private var lastSubLine = ""

  deinit {
    pendingStartWork?.cancel()
  }

  func isSupported() -> Bool {
    return AVPictureInPictureController.isPictureInPictureSupported()
  }

  func setEnabled(_ enabled: Bool, rootView: UIView?) -> Bool {
    guard isSupported() else { return false }
    pendingStartWork?.cancel()
    pendingStartWork = nil
    if enabled {
      ensureSetup(rootView: rootView)
      renderCurrentFrame()
      isActive = true
      attemptStartPictureInPicture(retriesLeft: 5)
      return true
    } else {
      if let controller = pipController, controller.isPictureInPictureActive {
        controller.stopPictureInPicture()
      }
      isActive = false
      return true
    }
  }

  private func attemptStartPictureInPicture(retriesLeft: Int) {
    guard isActive, let controller = pipController else { return }
    if controller.isPictureInPictureActive {
      return
    }
    renderCurrentFrame()
    if controller.isPictureInPicturePossible || retriesLeft <= 0 {
      controller.startPictureInPicture()
      return
    }
    let work = DispatchWorkItem { [weak self] in
      self?.attemptStartPictureInPicture(retriesLeft: retriesLeft - 1)
    }
    pendingStartWork = work
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.12, execute: work)
  }

  func updateLyric(
    title: String,
    artist: String,
    currentLine: String,
    nextLine: String,
    translation: String
  ) {
    if !title.isEmpty && !artist.isEmpty {
      lastTitle = "\(title) - \(artist)"
    } else if !title.isEmpty {
      lastTitle = title
    } else {
      lastTitle = "OKayLyric"
    }
    lastMainLine = currentLine.isEmpty ? "等待播放音乐" : currentLine
    lastSubLine = translation.isEmpty ? nextLine : translation

    if isActive || (pipController?.isPictureInPictureActive ?? false) {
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

    let rect = CGRect(x: 0, y: 0, width: width, height: height)
    let gradientColors = [
      UIColor(red: 0.14, green: 0.08, blue: 0.18, alpha: 1.0).cgColor,
      UIColor(red: 0.08, green: 0.06, blue: 0.13, alpha: 1.0).cgColor,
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

    let centerStyle = NSMutableParagraphStyle()
    centerStyle.alignment = .center
    centerStyle.lineBreakMode = .byTruncatingTail

    let headerAttrs: [NSAttributedString.Key: Any] = [
      .font: UIFont.systemFont(ofSize: 20, weight: .medium),
      .foregroundColor: UIColor(white: 1.0, alpha: 0.62),
      .paragraphStyle: centerStyle,
    ]
    (lastTitle as NSString).draw(
      in: CGRect(x: 28, y: 20, width: width - 56, height: 28),
      withAttributes: headerAttrs
    )

    let mainStyle = NSMutableParagraphStyle()
    mainStyle.alignment = .center
    mainStyle.lineBreakMode = .byTruncatingTail
    let mainAttrs: [NSAttributedString.Key: Any] = [
      .font: UIFont.systemFont(ofSize: 34, weight: .bold),
      .foregroundColor: UIColor.white,
      .paragraphStyle: mainStyle,
    ]
    (lastMainLine as NSString).draw(
      in: CGRect(x: 24, y: 66, width: width - 48, height: 84),
      withAttributes: mainAttrs
    )

    if !lastSubLine.isEmpty {
      let subAttrs: [NSAttributedString.Key: Any] = [
        .font: UIFont.systemFont(ofSize: 22, weight: .regular),
        .foregroundColor: UIColor(white: 1.0, alpha: 0.72),
        .paragraphStyle: centerStyle,
      ]
      (lastSubLine as NSString).draw(
        in: CGRect(x: 28, y: 158, width: width - 56, height: 34),
        withAttributes: subAttrs
      )
    }

    let _ = rect
    return buffer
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
    failedToStartPictureInPictureWithError error: Error
  ) {
    pendingStartWork?.cancel()
    pendingStartWork = nil
    isActive = false
  }

  func pictureInPictureControllerDidStopPictureInPicture(
    _ pictureInPictureController: AVPictureInPictureController
  ) {
    pendingStartWork?.cancel()
    pendingStartWork = nil
    isActive = false
  }
}
