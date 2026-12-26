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
      onDiagnostic?("liveActivity", "disabled_in_ios_settings")
      return (false, "请在 iPhone 系统设置中为 OKayLyric 开启「实时活动」权限")
    }

    if let existing = currentActivity, existing.activityState == .active {
      enabled = true
      return (true, nil)
    }

    // 应用退出后用户也可以移除活动。重新启动时只恢复系统仍在显示的那一个。
    if currentActivity == nil, let savedID = UserDefaults.standard.string(forKey: savedActivityKey) {
      guard let restored = Activity<LyricLiveActivityAttributes>.activities.first(where: { $0.id == savedID }),
        restored.activityState == .active || restored.activityState == .stale else {
        UserDefaults.standard.removeObject(forKey: savedActivityKey)
        enabled = false
        onDiagnostic?("liveActivity", "removed_while_inactive")
        return (false, nil)
      }
      currentActivity = restored
      enabled = true
      observe(restored)
      return (true, nil)
    }

    // 清理上次未正常结束的残留活动，避免灵动岛同时挂多个卡片
    endAllActivities()

    let initialState = lastContent ?? LyricLiveActivityAttributes.ContentState(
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
    let content = ActivityContent(state: fitWithinActivityPayloadBudget(initialState), staleDate: nil)
    do {
      let activity = try Activity.request(
        attributes: attrs,
        content: content,
        pushType: nil
      )
      currentActivity = activity
      enabled = true
      observe(activity)
      UserDefaults.standard.set(activity.id, forKey: savedActivityKey)
      onDiagnostic?("liveActivity", "started id=\(activity.id)")
      if !lastCoverUrl.isEmpty && coverCache[lastCoverUrl] == nil {
        fetchCoverThumbnail(for: lastCoverUrl)
      }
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
    if state == lastContent {
      return
    }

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

    let now = Date().timeIntervalSince1970
    if !coreChanged {
      // 句内只按时间控制更新间隔，长句不再等待累计多个百分点。
      guard playing, now - lastProgressPushAt >= 0.30 else { return }
    }
    lastProgressPushAt = now
    lastContent = state
    pushStateToActivity(state)
  }

  private func pushStateToActivity(_ state: LyricLiveActivityAttributes.ContentState) {
    reconcileState()
    guard enabled, let activity = currentActivity else { return }
    let safeState = fitWithinActivityPayloadBudget(state)
    let content = ActivityContent(state: safeState, staleDate: nil)
    Task {
      await activity.update(content)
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
    return trimmed
  }

  private func fetchCoverThumbnail(for urlString: String) {
    guard enabled else { return }
    guard !inFlightCoverUrls.contains(urlString) else { return }
    let now = Date().timeIntervalSince1970
    if let failedAt = failedCoverAt[urlString], now - failedAt < 180.0 {
      return
    }
    guard let url = URL(string: urlString),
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
