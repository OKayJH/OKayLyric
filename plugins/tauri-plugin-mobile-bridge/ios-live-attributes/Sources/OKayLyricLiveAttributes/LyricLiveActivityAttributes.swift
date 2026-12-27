import Foundation

#if canImport(ActivityKit)
import ActivityKit

/// 跨主应用与灵动岛/锁屏 Widget 扩展共享的实时歌词活动数据结构。
@available(iOS 16.1, *)
public struct LyricLiveActivityAttributes: ActivityAttributes {
  public struct ContentState: Codable, Hashable {
    public var trackTitle: String
    public var trackArtist: String
    public var currentLine: String
    public var translation: String
    public var nextLine: String
    public var playing: Bool
    /// 当前歌词行唯一递增/哈希标识，切换时驱动灵动岛右进左出无缝衔接动效。
    public var lineId: Int
    /// 当前句已唱进度（0.0 ~ 1.0），驱动长句从右向左平滑跑马灯滚动。
    public var lineProgress: Double
    /// 轻量压缩后的专辑封面缩略图（<= 2.2 KB），供灵动岛左侧与锁屏展示。
    public var coverData: Data?

    public init(
      trackTitle: String,
      trackArtist: String,
      currentLine: String,
      translation: String,
      nextLine: String,
      playing: Bool,
      lineId: Int = 0,
      lineProgress: Double = 0.0,
      coverData: Data? = nil
    ) {
      self.trackTitle = trackTitle
      self.trackArtist = trackArtist
      self.currentLine = currentLine
      self.translation = translation
      self.nextLine = nextLine
      self.playing = playing
      self.lineId = lineId
      self.lineProgress = lineProgress
      self.coverData = coverData
    }
  }

  public var sessionId: String

  public init(sessionId: String) {
    self.sessionId = sessionId
  }
}

#if canImport(AppIntents)
import AppIntents

@available(iOS 17.0, *)
public struct CloseLyricsIntent: LiveActivityIntent {
  public static var title: LocalizedStringResource { "关闭实时歌词" }
  public static var isDiscoverable: Bool { false }

  @Parameter(title: "实时活动")
  public var activityID: String

  public init() {}

  public init(id: String) {
    activityID = id
  }

  public func perform() async throws -> some IntentResult {
    for activity in Activity<LyricLiveActivityAttributes>.activities where activity.id == activityID {
      await activity.end(nil, dismissalPolicy: .immediate)
    }
    return .result()
  }
}
#endif
#endif
