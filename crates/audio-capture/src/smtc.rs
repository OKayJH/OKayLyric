//! Windows SMTC (System Media Transport Controls) 媒体会话读取与监听。

use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 操作系统当前媒体播放器上报的曲目与播放进度信息。
#[derive(Clone, Debug, PartialEq)]
pub struct MediaSessionInfo {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub app_id: String,
    pub duration_secs: Option<f64>,
    pub position_secs: Option<f64>,
    pub playing: Option<bool>,
    pub sampled_at: Instant,
}

impl MediaSessionInfo {
    pub fn same_item(&self, other: &MediaSessionInfo) -> bool {
        self.title == other.title && self.artist == other.artist && self.app_id == other.app_id
    }

    /// 根据采集时刻的单调时钟外推当前播放秒数（仅在播放状态递增）。
    pub fn position_at(&self, now: Instant) -> Option<f64> {
        let base = self.position_secs?;
        if self.playing == Some(false) {
            Some(base)
        } else {
            let advanced = base + now.saturating_duration_since(self.sampled_at).as_secs_f64();
            match self.duration_secs {
                Some(dur) if dur > 0.0 => Some(advanced.clamp(0.0, dur)),
                _ => Some(advanced),
            }
        }
    }
}

/// 后台周期轮询 Windows SMTC，仅在曲目、播放状态或进度发生显著跳变时触发回调。
pub fn watch_media_session(
    on_update: impl Fn(Option<MediaSessionInfo>) + Send + 'static,
) -> mpsc::Sender<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let _ = std::thread::Builder::new()
        .name("okaylyric-smtc".to_string())
        .spawn(move || {
            #[cfg(windows)]
            let com_guard = SmtcComGuard::init_mta();
            #[cfg(windows)]
            let _ = &com_guard;

            let mut last: Option<Option<MediaSessionInfo>> = None;
            loop {
                let current = read_current_session();
                let changed = match (&last, &current) {
                    (None, _) => true,
                    (Some(None), None) => false,
                    (Some(Some(prev)), Some(next)) => {
                        !prev.same_item(next)
                            || prev.playing != next.playing
                            || prev.duration_secs != next.duration_secs
                            || match (prev.position_at(next.sampled_at), next.position_secs) {
                                (Some(a), Some(b)) => (a - b).abs() > 1.2,
                                (a, b) => a.is_some() != b.is_some(),
                            }
                    }
                    _ => true,
                };
                if changed {
                    log::debug!("SMTC 会话更新: {current:?}");
                    on_update(current.clone());
                    last = Some(current);
                }
                match stop_rx.recv_timeout(Duration::from_millis(600)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
            }
        });
    stop_tx
}

#[cfg(windows)]
struct SmtcComGuard {
    should_uninit: bool,
}

#[cfg(windows)]
impl SmtcComGuard {
    fn init_mta() -> Self {
        use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let should_uninit = hr == S_OK || hr == S_FALSE;
            if !should_uninit && hr != RPC_E_CHANGED_MODE {
                log::warn!("SMTC 线程 COM 初始化异常: {hr:?}");
            }
            Self { should_uninit }
        }
    }
}

#[cfg(windows)]
impl Drop for SmtcComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
pub fn read_current_session() -> Option<MediaSessionInfo> {
    let com_guard = SmtcComGuard::init_mta();
    let _ = &com_guard;
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };

    let read = || -> windows::core::Result<MediaSessionInfo> {
        let sampled_at = Instant::now();
        let manager = Manager::RequestAsync()?.get()?;
        let session = manager.GetCurrentSession()?;
        let props = session.TryGetMediaPropertiesAsync()?.get()?;
        let playback = session.GetPlaybackInfo()?.PlaybackStatus()?;
        let playing = match playback {
            Status::Playing => Some(true),
            Status::Paused | Status::Stopped => Some(false),
            _ => None,
        };
        let tl = session.GetTimelineProperties()?;
        let ticks_to_secs = |ticks: i64| ticks as f64 / 10_000_000.0;
        let duration_raw = ticks_to_secs(tl.EndTime()?.Duration - tl.StartTime()?.Duration);
        let updated = tl.LastUpdatedTime()?.UniversalTime;

        let (duration_secs, position_secs) = if duration_raw > 1.0 && updated > 0 {
            let mut pos = ticks_to_secs(tl.Position()?.Duration - tl.StartTime()?.Duration);
            if playing == Some(true) {
                let delta_ticks = (windows_filetime_now() - updated).max(0);
                pos += delta_ticks as f64 / 10_000_000.0;
            }
            (Some(duration_raw), Some(pos.clamp(0.0, duration_raw)))
        } else {
            (None, None)
        };

        let album_raw = props.AlbumTitle()?.to_string();
        Ok(MediaSessionInfo {
            title: props.Title()?.to_string(),
            artist: props.Artist()?.to_string(),
            album: (!album_raw.trim().is_empty()).then_some(album_raw),
            app_id: session.SourceAppUserModelId()?.to_string(),
            duration_secs,
            position_secs,
            playing,
            sampled_at,
        })
    };

    read().ok().filter(|info| !info.title.trim().is_empty())
}

#[cfg(windows)]
fn windows_filetime_now() -> i64 {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (unix.as_nanos() / 100) as i64 + 116_444_736_000_000_000
}

#[cfg(not(windows))]
pub fn read_current_session() -> Option<MediaSessionInfo> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_session_extrapolates_only_while_playing() {
        let base = Instant::now();
        let mut info = MediaSessionInfo {
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            album: None,
            app_id: "Spotify.exe".to_string(),
            duration_secs: Some(180.0),
            position_secs: Some(42.0),
            playing: Some(true),
            sampled_at: base,
        };
        assert!((info.position_at(base + Duration::from_secs(3)).unwrap() - 45.0).abs() < 1e-6);
        info.playing = Some(false);
        assert!((info.position_at(base + Duration::from_secs(10)).unwrap() - 42.0).abs() < 1e-6);
    }
}
