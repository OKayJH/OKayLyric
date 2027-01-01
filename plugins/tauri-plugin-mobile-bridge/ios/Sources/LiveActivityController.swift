import Foundation
import OKayLyricLiveAttributes
import UIKit

#if canImport(ActivityKit)
import ActivityKit

/// iOS 16.2+ 灵动岛与锁屏实时活动歌词控制器（依托本地 ActivityKit 更新，支持专辑封面缩略图与平滑右进左出跑马灯）。
@available(iOS 16.2, *)
final class LiveActivityController {
  private var currentActivity: Activity<LyricLiveActivityAttributes>?
  private var lastContent: LyricLiveActivityAttributes.ContentState?
  private var enabled: Bool = false
  private var observation: Task<Void, Never>?
  private var pendingContent: LyricLiveActivityAttributes.ContentState?
  private var updateWorker: Task<Void, Never>?
  private var lastSubmitAt: TimeInterval = 0
  private var lastDiagnosticAt: TimeInterval = 0
  private let validity: TimeInterval = 14
  private var lastSubmittedLine: Int?
  private var lineQueuedAt: TimeInterval = 0
  private var needsScroll = false
  private let savedActivityKey = "lyricsLiveActivityID"
  var onExternalEnd: (() -> Void)?

  private func observe(_ activity: Activity<LyricLiveActivityAttributes>) {
    observation?.cancel()
    observation = Task { @MainActor [weak self] in
      for await state in activity.activityStateUpdates {
        guard !Task.isCancelled, let self = self,
          self.currentActivity?.id == activity.id else { return }
        if state == .dismissed || state == .ended {
          self.finishExternally(activity, state: state)
          return
        }
      }
    }
  }

  private func finishExternally(_ activity: Activity<LyricLiveActivityAttributes>, state: ActivityState) {
    guard enabled, currentActivity?.id == activity.id else { return }
    observation?.cancel()
    observation = nil
    resetUpdates()
    currentActivity = nil
    enabled = false
    UserDefaults.standard.removeObject(forKey: savedActivityKey)
    onDiagnostic?("liveActivity", "ended_externally state=\(state)")
    onExternalEnd?()
  }

  func reconcileState() {
    guard let activity = currentActivity else { return }
    let state = activity.activityState
    if state == .dismissed || state == .ended {
      finishExternally(activity, state: state)
    }
  }

  private var lastCoverUrl: String = ""
  private var coverCache: [String: Data] = [:]
  private var coverFetchOrder: [String] = []
  private var failedCoverAt: [String: TimeInterval] = [:]
  private var inFlightCoverUrls: Set<String> = []
  private var lastProgressPushAt: TimeInterval = 0

  var onDiagnostic: ((String, String) -> Void)?

  func authorizationStatus() -> String {
    let info = ActivityAuthorizationInfo()
    return info.areActivitiesEnabled ? "granted" : "disabled"
  }

  func isActive() -> Bool {
    return enabled && currentActivity != nil
  }

  func setEnabled(_ wantEnabled: Bool) -> (Bool, String?) {
    if !wantEnabled {
      enabled = false
      endAllActivities()
      onDiagnostic?("liveActivity", "stopped_by_user")
      return (false, nil)
    }

    let info = ActivityAuthorizationInfo()
    guard info.areActivitiesEnabled else {
      enabled = false
      endAllActivities()
      onDiagnostic?("liveActivity", "disabled_in_ios_settings")
      return (false, "请在 iPhone 系统设置中为 OKayLyric 开启「实时活动」权限")
    }

    if let existing = currentActivity, existing.activityState == .active || existing.activityState == .stale {
      enabled = true
      refreshIfNeeded()
      return (true, nil)
    }

    // 应用退出后用户也可以移除活动。重新启动时只恢复系统仍在显示的那一个。
    if currentActivity == nil, let savedID = UserDefaults.standard.string(forKey: savedActivityKey) {
      guard let restored = Activity<LyricLiveActivityAttributes>.activities.first(where: { $0.id == savedID }),
        restored.activityState == .active,
        let deadline = restored.content.staleDate, deadline > Date() else {
        endAllActivities()
        enabled = false
        onDiagnostic?("liveActivity", "removed_while_inactive")
        return (false, nil)
      }
      currentActivity = restored
      enabled = true
      observe(restored)
      lastSubmitAt = 0
      onDiagnostic?("liveActivity", "restored")
      return (true, nil)
    }

    // 清理上次未正常结束的残留活动，避免灵动岛同时挂多个卡片
    endAllActivities()

    let initialState = LyricLiveActivityAttributes.ContentState(
      trackTitle: "OKayLyric",
      trackArtist: "",
      currentLine: "正在监听音乐…",
      translation: "",
      nextLine: "",
      playing: true,
      lineId: 0,
      lineProgress: 0.0,
      coverData: nil
    )
    let attrs = LyricLiveActivityAttributes(sessionId: UUID().uuidString)
    let content = ActivityContent(state: initialState, staleDate: Date().addingTimeInterval(validity))
    do {
      let activity = try Activity.request(
        attributes: attrs,
        content: content,
        pushType: nil
      )
      currentActivity = activity
      lastSubmitAt = ProcessInfo.processInfo.systemUptime
      enabled = true
      observe(activity)
      UserDefaults.standard.set(activity.id, forKey: savedActivityKey)
      onDiagnostic?("liveActivity", "started id=\(activity.id)")
      return (true, nil)
    } catch {
      enabled = false
      onDiagnostic?("liveActivity", "start_failed error=\(error.localizedDescription)")
      return (false, "启动灵动岛实时歌词失败：\(error.localizedDescription)")
    }
  }

  func updateLyric(
    title: String,
    artist: String,
    coverUrl: String,
    currentLine: String,
    translation: String,
    nextLine: String,
    lineId: Int,
    lineProgressPct: Int,
    playing: Bool
  ) {
    guard enabled else { return }
    let trimmedUrl = coverUrl.trimmingCharacters(in: .whitespacesAndNewlines)
    lastCoverUrl = trimmedUrl
    let coverData = trimmedUrl.isEmpty ? nil : coverCache[trimmedUrl]
    if enabled && !trimmedUrl.isEmpty && coverData == nil {
      fetchCoverThumbnail(for: trimmedUrl)
    }

    let progress = Double(max(0, min(100, lineProgressPct))) / 100.0
    let normalizedTitle = title.isEmpty ? "OKayLyric" : title
    let normalizedLine = currentLine.isEmpty ? "等待播放音乐" : currentLine

    let state = LyricLiveActivityAttributes.ContentState(
      trackTitle: normalizedTitle,
      trackArtist: artist,
      currentLine: normalizedLine,
      translation: translation,
      nextLine: nextLine,
      playing: playing,
      lineId: lineId,
      lineProgress: progress,
      coverData: coverData
    )
    let now = ProcessInfo.processInfo.systemUptime
    let refresh = now - lastSubmitAt >= 5
    if state == lastContent && !refresh { return }

    let prev = lastContent
    let coreChanged = prev == nil
      || prev?.trackTitle != state.trackTitle
      || prev?.trackArtist != state.trackArtist
      || prev?.currentLine != state.currentLine
      || prev?.translation != state.translation
      || prev?.nextLine != state.nextLine
      || prev?.playing != state.playing
      || prev?.lineId != state.lineId
      || prev?.coverData != state.coverData

    // 换句、切歌、暂停和恢复立即发送；短句不靠重复提交相同内容维持活动。
    if coreChanged {
      let font = UIFont.systemFont(ofSize: 12.5, weight: .semibold)
      let width = (normalizedLine as NSString).size(withAttributes: [.font: font]).width
      needsScroll = width > 45 || (translation as NSString).size(withAttributes: [.font: font]).width > 240
      if prev?.lineId != state.lineId { lineQueuedAt = now }
    } else if !refresh {
      guard playing, needsScroll, now - lastProgressPushAt >= 0.6 else { return }
    }
    lastProgressPushAt = now
    lastContent = state
    pushStateToActivity(state)
  }

  func refreshIfNeeded() {
    reconcileState()
    guard enabled else { return }
    if !ActivityAuthorizationInfo().areActivitiesEnabled {
      terminate()
      onExternalEnd?()
      return
    }
    // 下一次由同步引擎提交最新歌词，不重播后台积压的旧句。
    lastSubmitAt = 0
    lastProgressPushAt = 0
  }

  func terminate() {
    enabled = false
    endAllActivities()
  }

  private func resetUpdates() {
    updateWorker?.cancel()
    updateWorker = nil
    pendingContent = nil
    lastContent = nil
    lastSubmittedLine = nil
    lineQueuedAt = 0
    lastCoverUrl = ""
    lastSubmitAt = 0
    lastProgressPushAt = 0
  }

  private func pushStateToActivity(_ state: LyricLiveActivityAttributes.ContentState) {
    reconcileState()
    guard enabled, let activity = currentActivity else { return }
    pendingContent = state
    guard updateWorker == nil else { return }
    // 后台更新串行提交，系统忙时只保留最新位置，防止老句晚到覆盖新句。
    updateWorker = Task { @MainActor [weak self] in
      guard let self = self else { return }
      defer {
        if self.currentActivity?.id == activity.id { self.updateWorker = nil }
      }
      while !Task.isCancelled, self.enabled, self.currentActivity?.id == activity.id,
        let next = self.pendingContent {
        self.pendingContent = nil
        let safe = self.fitWithinActivityPayloadBudget(next)
        let started = ProcessInfo.processInfo.systemUptime
        let changed = self.lastSubmittedLine != safe.lineId
        let wait = self.lineQueuedAt > 0 ? started - self.lineQueuedAt : 0
        self.lastSubmitAt = started
        await activity.update(ActivityContent(
          state: safe, staleDate: Date().addingTimeInterval(self.validity)
        ))
        guard !Task.isCancelled, self.currentActivity?.id == activity.id else { return }
        let elapsed = ProcessInfo.processInfo.systemUptime - started
        self.lastSubmittedLine = safe.lineId
        if changed || started - self.lastDiagnosticAt >= 12 || elapsed > 1 {
          self.lastDiagnosticAt = started
          self.onDiagnostic?("liveActivity",
            "submitted line=\(safe.lineId) pct=\(Int(safe.lineProgress * 100)) waitMs=\(changed ? Int(wait * 1000) : 0) playing=\(safe.playing) cover=\(safe.coverData != nil) ms=\(Int(elapsed * 1000))")
        }
      }
    }
  }

  /// 确保整个 ContentState JSON 序列化体积严控在 3800 字节内（ActivityKit 硬上限 4096 字节），防止超长歌词加封面时更新静默失败。
  private func fitWithinActivityPayloadBudget(
    _ state: LyricLiveActivityAttributes.ContentState
  ) -> LyricLiveActivityAttributes.ContentState {
    let encoder = JSONEncoder()
    if let encoded = try? encoder.encode(state), encoded.count <= 3800 {
      return state
    }
    var trimmed = state
    trimmed.nextLine = ""
    if let encoded = try? encoder.encode(trimmed), encoded.count <= 3800 {
      return trimmed
    }
    trimmed.coverData = nil
    if let encoded = try? encoder.encode(trimmed), encoded.count <= 3800 { return trimmed }
    trimmed.translation = ""
    trimmed.trackTitle = String(trimmed.trackTitle.unicodeScalars.prefix(50))
    trimmed.trackArtist = String(trimmed.trackArtist.unicodeScalars.prefix(40))
    trimmed.currentLine = String(trimmed.currentLine.unicodeScalars.prefix(400))
    return trimmed
  }

  private func fetchCoverThumbnail(for urlString: String) {
    guard enabled else { return }
    guard !inFlightCoverUrls.contains(urlString) else { return }
    let now = Date().timeIntervalSince1970
    if let failedAt = failedCoverAt[urlString], now - failedAt < 180.0 {
      return
    }
    guard var parts = URLComponents(string: urlString) else { return }
    if let host = parts.host?.lowercased(), host.hasSuffix(".music.126.net") {
      parts.scheme = "https"
      if parts.query == nil { parts.query = "param=88y88" }
    }
    guard let url = parts.url,
      let scheme = url.scheme?.lowercased(),
      scheme == "https" || scheme == "http"
    else { return }

    inFlightCoverUrls.insert(urlString)
    var req = URLRequest(url: url, cachePolicy: .returnCacheDataElseLoad, timeoutInterval: 8)
    req.setValue("image/*", forHTTPHeaderField: "Accept")
    URLSession.shared.dataTask(with: req) { [weak self] data, _, _ in
      let thumb = data.flatMap { raw -> Data? in
        guard raw.count > 0 && raw.count <= 2_500_000 else { return nil }
        return Self.makeThumbnailJpeg(from: raw)
      }
      DispatchQueue.main.async { [weak self] in
        guard let self = self else { return }
        self.inFlightCoverUrls.remove(urlString)
        guard let thumb = thumb else {
          if self.failedCoverAt.count >= 32 {
            self.failedCoverAt.removeAll()
          }
          self.failedCoverAt[urlString] = Date().timeIntervalSince1970
          self.onDiagnostic?("liveActivity", "cover_unavailable")
          return
        }
        self.failedCoverAt.removeValue(forKey: urlString)
        self.storeCoverCache(url: urlString, data: thumb)
        if self.enabled, self.lastCoverUrl == urlString, var current = self.lastContent {
          current.coverData = thumb
          self.lastContent = current
          self.pushStateToActivity(current)
        }
      }
    }.resume()
  }

  private func storeCoverCache(url: String, data: Data) {
    if coverCache[url] == nil {
      coverFetchOrder.append(url)
      if coverFetchOrder.count > 16, let oldest = coverFetchOrder.first {
        coverFetchOrder.removeFirst()
        coverCache.removeValue(forKey: oldest)
      }
    }
    coverCache[url] = data
  }

  /// 生成居中裁剪 44×44 JPEG 缩略图并严格控制在 2.2 KB 内，满足 ActivityKit 4 KB 状态体积限制。
  private static func makeThumbnailJpeg(from data: Data) -> Data? {
    guard let image = UIImage(data: data) else { return nil }
    let attempts: [(CGFloat, CGFloat)] = [(44.0, 0.62), (36.0, 0.50), (28.0, 0.42)]
    for (side, quality) in attempts {
      let target = CGSize(width: side, height: side)
      let format = UIGraphicsImageRendererFormat()
      format.scale = 1.0
      format.opaque = true
      let renderer = UIGraphicsImageRenderer(size: target, format: format)
      let rendered = renderer.image { _ in
        let srcSize = image.size
        let scale = max(
          target.width / max(1.0, srcSize.width),
          target.height / max(1.0, srcSize.height)
        )
        let drawW = srcSize.width * scale
        let drawH = srcSize.height * scale
        let drawRect = CGRect(
          x: (target.width - drawW) / 2.0,
          y: (target.height - drawH) / 2.0,
          width: drawW,
          height: drawH
        )
        image.draw(in: drawRect)
      }
      if let jpg = rendered.jpegData(compressionQuality: quality), jpg.count <= 2200 {
        return jpg
      }
    }
    return nil
  }

  private func endAllActivities() {
    resetUpdates()
    UserDefaults.standard.removeObject(forKey: savedActivityKey)
    observation?.cancel()
    observation = nil
    currentActivity = nil
    for act in Activity<LyricLiveActivityAttributes>.activities {
      Task {
        await act.end(nil, dismissalPolicy: .immediate)
      }
    }
  }
}
#endif
