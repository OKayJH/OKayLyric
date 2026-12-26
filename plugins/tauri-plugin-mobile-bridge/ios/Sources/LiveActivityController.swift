import Foundation
import OKayLyricLiveAttributes

#if canImport(ActivityKit)
import ActivityKit

/// iOS 16.2+ 灵动岛与锁屏实时活动歌词控制器（依托本地 ActivityKit 更新，无需 APNs 推送证书）。
@available(iOS 16.2, *)
final class LiveActivityController {
  private var currentActivity: Activity<LyricLiveActivityAttributes>?
  private var lastContent: LyricLiveActivityAttributes.ContentState?
  private var enabled: Bool = false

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

    // 清理上次未正常结束的残留活动，避免灵动岛同时挂多个卡片
    endAllActivities()

    let initialState = lastContent ?? LyricLiveActivityAttributes.ContentState(
      trackTitle: "OKayLyric",
      trackArtist: "",
      currentLine: "正在监听音乐…",
      translation: "",
      nextLine: "",
      playing: true
    )
    let attrs = LyricLiveActivityAttributes(sessionId: UUID().uuidString)
    let content = ActivityContent(state: initialState, staleDate: nil)
    do {
      let activity = try Activity.request(
        attributes: attrs,
        content: content,
        pushType: nil
      )
      currentActivity = activity
      enabled = true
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
    currentLine: String,
    translation: String,
    nextLine: String,
    playing: Bool
  ) {
    let state = LyricLiveActivityAttributes.ContentState(
      trackTitle: title.isEmpty ? "OKayLyric" : title,
      trackArtist: artist,
      currentLine: currentLine.isEmpty ? "等待播放音乐" : currentLine,
      translation: translation,
      nextLine: nextLine,
      playing: playing
    )
    if state == lastContent {
      return
    }
    lastContent = state
    guard enabled, let activity = currentActivity else { return }
    if activity.activityState != .active {
      currentActivity = nil
      enabled = false
      onDiagnostic?("liveActivity", "ended_externally state=\(activity.activityState)")
      return
    }
    let content = ActivityContent(state: state, staleDate: nil)
    Task {
      await activity.update(content)
    }
  }

  private func endAllActivities() {
    currentActivity = nil
    for act in Activity<LyricLiveActivityAttributes>.activities {
      Task {
        await act.end(nil, dismissalPolicy: .immediate)
      }
    }
  }
}
#endif
