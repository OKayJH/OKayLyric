import SwiftUI
import WidgetKit
import OKayLyricLiveAttributes

#if canImport(ActivityKit)
import ActivityKit

@main
struct OKayLyricLiveActivityBundle: WidgetBundle {
  var body: some Widget {
    OKayLyricLiveActivityWidget()
  }
}

struct OKayLyricLiveActivityWidget: Widget {
  var body: some WidgetConfiguration {
    ActivityConfiguration(for: LyricLiveActivityAttributes.self) { context in
      // 锁屏与通知栏实时歌词卡片
      VStack(alignment: .leading, spacing: 5) {
        HStack(spacing: 6) {
          Image(systemName: context.state.playing ? "waveform" : "pause.circle.fill")
            .font(.caption.weight(.semibold))
            .foregroundStyle(Color(red: 0.90, green: 0.39, blue: 0.49))
          Text(
            context.state.trackArtist.isEmpty
              ? context.state.trackTitle
              : "\(context.state.trackTitle) - \(context.state.trackArtist)"
          )
          .font(.caption.weight(.semibold))
          .foregroundStyle(.secondary)
          .lineLimit(1)
          Spacer(minLength: 0)
        }

        Text(context.state.currentLine)
          .font(.headline.weight(.bold))
          .foregroundStyle(.primary)
          .lineLimit(2)
          .fixedSize(horizontal: false, vertical: true)

        if !context.state.translation.isEmpty {
          Text(context.state.translation)
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .lineLimit(2)
            .fixedSize(horizontal: false, vertical: true)
        } else if !context.state.nextLine.isEmpty {
          Text(context.state.nextLine)
            .font(.caption)
            .foregroundStyle(.tertiary)
            .lineLimit(1)
        }
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 12)
      .activityBackgroundTint(Color(red: 0.11, green: 0.06, blue: 0.14).opacity(0.82))
      .activitySystemActionForegroundColor(.white)
    } dynamicIsland: { context in
      DynamicIsland {
        DynamicIslandExpandedRegion(.leading) {
          HStack(spacing: 4) {
            Image(systemName: context.state.playing ? "waveform" : "pause.fill")
              .font(.caption.weight(.bold))
              .foregroundStyle(Color(red: 0.90, green: 0.39, blue: 0.49))
            Text(context.state.trackTitle)
              .font(.caption2.weight(.semibold))
              .lineLimit(1)
          }
          .padding(.leading, 4)
        }
        DynamicIslandExpandedRegion(.trailing) {
          if !context.state.trackArtist.isEmpty {
            Text(context.state.trackArtist)
              .font(.caption2)
              .foregroundStyle(.secondary)
              .lineLimit(1)
              .padding(.trailing, 4)
          }
        }
        DynamicIslandExpandedRegion(.bottom) {
          VStack(spacing: 4) {
            Text(context.state.currentLine)
              .font(.callout.weight(.bold))
              .foregroundStyle(.white)
              .multilineTextAlignment(.center)
              .lineLimit(2)
            if !context.state.translation.isEmpty {
              Text(context.state.translation)
                .font(.caption)
                .foregroundStyle(.white.opacity(0.75))
                .multilineTextAlignment(.center)
                .lineLimit(2)
            }
          }
          .padding(.horizontal, 6)
          .padding(.bottom, 4)
        }
      } compactLeading: {
        Image(systemName: context.state.playing ? "waveform" : "music.note")
          .font(.caption2.weight(.bold))
          .foregroundStyle(Color(red: 0.90, green: 0.39, blue: 0.49))
      } compactTrailing: {
        Text(context.state.currentLine)
          .font(.caption2.weight(.semibold))
          .foregroundStyle(.white)
          .lineLimit(1)
          .frame(maxWidth: 136, alignment: .trailing)
      } minimal: {
        Image(systemName: "music.note")
          .font(.caption2.weight(.bold))
          .foregroundStyle(Color(red: 0.90, green: 0.39, blue: 0.49))
      }
      .keylineTint(Color(red: 0.90, green: 0.39, blue: 0.49))
    }
  }
}
#endif
