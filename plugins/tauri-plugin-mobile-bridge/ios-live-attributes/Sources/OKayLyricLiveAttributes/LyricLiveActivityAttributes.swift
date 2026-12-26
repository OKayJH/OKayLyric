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

    public init(
      trackTitle: String,
      trackArtist: String,
      currentLine: String,
      translation: String,
      nextLine: String,
      playing: Bool
    ) {
      self.trackTitle = trackTitle
      self.trackArtist = trackArtist
      self.currentLine = currentLine
      self.translation = translation
      self.nextLine = nextLine
      self.playing = playing
    }
  }

  public var sessionId: String

  public init(sessionId: String) {
    self.sessionId = sessionId
  }
}
#endif
