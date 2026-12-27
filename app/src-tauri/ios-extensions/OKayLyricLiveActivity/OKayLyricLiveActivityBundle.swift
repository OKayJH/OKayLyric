import SwiftUI
import UIKit
import WidgetKit
import AppIntents
import OKayLyricLiveAttributes

#if canImport(ActivityKit)
import ActivityKit

@main
struct OKayLyricLiveActivityBundle: WidgetBundle {
  var body: some Widget {
    OKayLyricLiveActivityWidget()
  }
}

/// 专辑封面微缩图（无封面时柔和回退至品牌声波图标）。
private struct CoverArtBadge: View {
  let data: Data?
  let playing: Bool
  let size: CGFloat

  var body: some View {
    if let data = data, let uiImage = UIImage(data: data) {
      Image(uiImage: uiImage)
        .resizable()
        .scaledToFill()
        .frame(width: size, height: size)
        .clipShape(RoundedRectangle(cornerRadius: size * 0.25, style: .continuous))
        .overlay(
          RoundedRectangle(cornerRadius: size * 0.25, style: .continuous)
            .stroke(Color.white.opacity(0.18), lineWidth: 0.5)
        )
    } else {
      ZStack {
        RoundedRectangle(cornerRadius: size * 0.25, style: .continuous)
          .fill(Color(red: 0.90, green: 0.39, blue: 0.49).opacity(0.22))
        Image(systemName: playing ? "waveform" : "music.note")
          .font(.system(size: size * 0.52, weight: .bold))
          .foregroundStyle(Color(red: 0.94, green: 0.44, blue: 0.54))
      }
      .frame(width: size, height: size)
    }
  }
}

/// 右进左出跑马灯歌词轨道：
/// - 同一句按演唱进度 `progress` 从右向左连续滚动完整呈现，不截断省略号；
/// - 唱到下一句（`lineId` 变更）立即让旧句向左滑出、新句同步从右侧滑入，不等待旧句完全离开。
private struct ScrollingLyricRail: View {
  let text: String
  let lineId: Int
  let progress: Double
  let font: Font
  let fontSize: CGFloat
  let viewportWidth: CGFloat
  let color: Color

  private var estimatedWidth: CGFloat {
    let weight: UIFont.Weight = fontSize == 12.5 ? .semibold : .bold
    let metrics = UIFont.systemFont(ofSize: fontSize, weight: weight)
    return ceil((text as NSString).size(withAttributes: [.font: metrics]).width)
  }

  private var offsetX: CGFloat {
    let clamped = max(0.0, min(1.0, progress))
    let width = estimatedWidth
    let overflow = max(0, width - viewportWidth + 3)
    if overflow > 0 {
      let norm = min(1.0, max(0.0, (clamped - 0.04) / 0.86))
      return -CGFloat(norm) * overflow
    } else {
      // 短句完整可见时停在原位，避免在两个相隔较远的区域之间来回移动。
      return 0
    }
  }

  var body: some View {
    ZStack(alignment: .leading) {
      // 将定宽轨道容器包裹在 Text 外层后再绑定 id 与转场，使超长句切句时立即按视口宽度从右边缘滑入而非长时间停留在裁切区外
      Text(text)
        .font(font)
        .foregroundStyle(color)
        .lineLimit(1)
        .fixedSize(horizontal: true, vertical: false)
        .offset(x: offsetX)
        .animation(.linear(duration: 0.62), value: progress)
        .frame(width: viewportWidth, alignment: .leading)
        .id(lineId)
        .transition(
          .asymmetric(
            insertion: .move(edge: .trailing).combined(with: .opacity),
            removal: .move(edge: .leading).combined(with: .opacity)
          )
        )
    }
    .frame(width: viewportWidth, alignment: .leading)
    .clipped()
    .animation(.easeOut(duration: 0.16), value: lineId)
  }
}

struct OKayLyricLiveActivityWidget: Widget {
  // 相机两侧是独立的可见区域。完整的一行仅在右边的可用宽度内移动。
  private func compactLyrics(_ state: LyricLiveActivityAttributes.ContentState) -> some View {
    GeometryReader { geo in
      ScrollingLyricRail(
        text: state.currentLine, lineId: state.lineId, progress: state.lineProgress,
        font: .system(size: 12.5, weight: .semibold), fontSize: 12.5,
        viewportWidth: max(1, geo.size.width), color: .white
      )
      .frame(height: 18)
    }
    .frame(minWidth: 48, idealWidth: 78, maxWidth: 80, minHeight: 18, maxHeight: 18)
  }

  @ViewBuilder
  private func closeButton(_ id: String) -> some View {
    if #available(iOSApplicationExtension 17.0, *) {
      Button(intent: CloseLyricsIntent(id: id)) {
        Image(systemName: "xmark.circle.fill")
          .font(.title3)
          .foregroundStyle(.white.opacity(0.85))
          .frame(width: 36, height: 36)
          .contentShape(Rectangle())
      }
      .buttonStyle(.plain)
      .accessibilityLabel("关闭实时歌词")
    }
  }

  var body: some WidgetConfiguration {
    ActivityConfiguration(for: LyricLiveActivityAttributes.self) { context in
      if context.isStale {
        HStack {
          Spacer()
          closeButton(context.activityID)
        }.padding(.horizontal, 12)
      } else {
        // 锁屏与通知栏全宽实时滚动歌词卡片
        VStack(alignment: .leading, spacing: 6) {
          HStack(spacing: 8) {
            CoverArtBadge(data: context.state.coverData, playing: context.state.playing, size: 26)
            Text(
              context.state.trackArtist.isEmpty
                ? context.state.trackTitle
                : "\(context.state.trackTitle) - \(context.state.trackArtist)"
            )
            .font(.caption.weight(.semibold))
            .foregroundStyle(.white.opacity(0.78))
            .lineLimit(1)
            Spacer(minLength: 0)
            Image(systemName: context.state.playing ? "waveform" : "pause.fill")
              .font(.caption2.weight(.bold))
              .foregroundStyle(Color(red: 0.94, green: 0.44, blue: 0.54))
            closeButton(context.activityID)
          }

          GeometryReader { geo in
            ScrollingLyricRail(
              text: context.state.currentLine,
              lineId: context.state.lineId,
              progress: context.state.lineProgress,
              font: .system(size: 17, weight: .bold),
              fontSize: 17,
              viewportWidth: max(140, geo.size.width),
              color: .white
            )
          }
          .frame(height: 23)

          if !context.state.translation.isEmpty {
            GeometryReader { geo in
              ScrollingLyricRail(
                text: context.state.translation,
                lineId: context.state.lineId,
                progress: context.state.lineProgress,
                font: .system(size: 13.5, weight: .medium),
                fontSize: 13.5,
                viewportWidth: max(140, geo.size.width),
                color: .white.opacity(0.74)
              )
            }
            .frame(height: 19)
          } else if !context.state.nextLine.isEmpty {
            Text(context.state.nextLine)
              .font(.caption)
              .foregroundStyle(.white.opacity(0.55))
              .lineLimit(1)
          }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .activityBackgroundTint(Color(red: 0.11, green: 0.06, blue: 0.14).opacity(0.84))
        .activitySystemActionForegroundColor(.white)
      }
    } dynamicIsland: { context in
      DynamicIsland {
        DynamicIslandExpandedRegion(.leading) {
          if !context.isStale {
            HStack(spacing: 6) {
              CoverArtBadge(data: context.state.coverData, playing: context.state.playing, size: 26)
              Text(context.state.trackTitle)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.white)
                .lineLimit(1)
            }
            .padding(.leading, 4)
          }
        }
        DynamicIslandExpandedRegion(.trailing) {
          HStack(spacing: 4) {
            if !context.isStale && !context.state.trackArtist.isEmpty {
              Text(context.state.trackArtist)
                .font(.caption2.weight(.medium))
                .foregroundStyle(.white.opacity(0.68))
                .lineLimit(1)
            }
            closeButton(context.activityID)
          }
          .padding(.trailing, 4)
        }
        DynamicIslandExpandedRegion(.bottom) {
          if !context.isStale {
            // 展开态横跨整个灵动岛左右全宽，右进左出持续滚动
            VStack(spacing: 4) {
              GeometryReader { geo in
                ScrollingLyricRail(
                  text: context.state.currentLine,
                  lineId: context.state.lineId,
                  progress: context.state.lineProgress,
                  font: .system(size: 16, weight: .bold),
                  fontSize: 16,
                  viewportWidth: max(140, geo.size.width),
                  color: .white
                )
              }
              .frame(height: 22)

              if !context.state.translation.isEmpty {
                GeometryReader { geo in
                  ScrollingLyricRail(
                    text: context.state.translation,
                    lineId: context.state.lineId,
                    progress: context.state.lineProgress,
                    font: .system(size: 12.5, weight: .medium),
                    fontSize: 12.5,
                    viewportWidth: max(140, geo.size.width),
                    color: .white.opacity(0.76)
                  )
                }
                .frame(height: 17)
              } else if !context.state.nextLine.isEmpty {
                Text(context.state.nextLine)
                  .font(.caption2)
                  .foregroundStyle(.white.opacity(0.55))
                  .lineLimit(1)
                  .frame(maxWidth: .infinity, alignment: .leading)
              }
            }
            .padding(.horizontal, 6)
            .padding(.bottom, 4)
          }
        }
      } compactLeading: {
        if context.isStale {
          Color.clear.frame(width: 1, height: 1)
        } else {
          CoverArtBadge(data: context.state.coverData, playing: context.state.playing, size: 18)
        }
      } compactTrailing: {
        if context.isStale {
          Color.clear.frame(width: 1, height: 1)
        } else {
          compactLyrics(context.state)
        }
      } minimal: {
        if context.isStale {
          Color.clear.frame(width: 1, height: 1)
        } else {
          CoverArtBadge(data: context.state.coverData, playing: context.state.playing, size: 18)
        }
      }
      .keylineTint(Color(red: 0.90, green: 0.39, blue: 0.49))
    }
  }
}
#endif
