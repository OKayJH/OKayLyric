//! 跨端局域网远程歌词同步接收端（PeerClient）。
//!
//! 任意 Windows 电脑、Android 手机或 iPhone 均可接入另一台运行 OKayLyric 的设备，
//! 通过带配对码鉴权的事件推送实时接收对方的曲目、逐字/双语歌词、封面配色与时间轴，
//! 并将暂停、重新识别与时间偏移微调反向转发至对方设备。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sync_engine::EngineSnapshot;
use tokio::sync::watch;

use crate::companion::{
    extract_query_param, spawn_background, CompanionAction, DEFAULT_SHARE_PORT,
};
use crate::palette::CoverPalette;

/// 共享通道中传输的实时状态载荷（与网页副屏协议一致并附带源设备信息）。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedStatePayload {
    #[serde(flatten)]
    pub snap: EngineSnapshot,
    #[serde(default)]
    pub palette: Option<CoverPalette>,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub platform_kind: String,
}

/// 接收端同步状态（供界面顶部状态与「设备共享」面板展示）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSyncStatus {
    pub active: bool,
    pub connected: bool,
    pub peer_name: String,
    pub peer_platform: String,
    pub peer_url: String,
    pub error: Option<String>,
}

/// 解析后的远程共享目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerTarget {
    pub base_url: String,
    pub token: String,
    pub display_name: String,
    pub platform: String,
}

/// 解析用户粘贴的完整共享链接（`http://ip:port/?token=xxxxxx`）或 `ip:port` + 单独配对码。
pub fn parse_peer_target(
    address_or_url: &str,
    pin: Option<&str>,
    fallback_name: Option<&str>,
    fallback_platform: Option<&str>,
) -> Result<PeerTarget, String> {
    let raw = address_or_url.trim();
    if raw.is_empty() {
        return Err("请输入对方的共享链接或局域网地址".to_string());
    }
    let normalized = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };

    let (scheme, rest) = normalized
        .split_once("://")
        .ok_or_else(|| "共享地址格式无效".to_string())?;
    let (authority, path_and_query) = match rest.split_once('/') {
        Some((a, b)) => (a, b),
        None => (rest, ""),
    };
    let authority = authority.trim();
    if authority.is_empty() {
        return Err("共享地址缺少主机或 IP".to_string());
    }
    let base_authority = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:{DEFAULT_SHARE_PORT}")
    };
    let base_url = format!("{scheme}://{base_authority}");

    let query = path_and_query.split_once('?').map(|(_, q)| q).unwrap_or("");
    let url_token = extract_query_param(query, "token").unwrap_or_default();
    let pin_clean = pin.map(str::trim).unwrap_or("");
    let token = if !pin_clean.is_empty() {
        pin_clean.to_string()
    } else {
        url_token
    };
    if token.trim().is_empty() {
        return Err("请输入对方的 6 位配对码或粘贴包含口令的完整共享链接".to_string());
    }

    Ok(PeerTarget {
        base_url,
        token,
        display_name: fallback_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(authority)
            .to_string(),
        platform: fallback_platform.unwrap_or("").to_string(),
    })
}

pub struct RemoteFrame {
    pub payload: SharedStatePayload,
    pub received_at: Instant,
}

pub struct PeerClient {
    http: reqwest::Client,
    status: Arc<Mutex<RemoteSyncStatus>>,
    latest: Arc<Mutex<Option<RemoteFrame>>>,
    target: Arc<Mutex<Option<PeerTarget>>>,
    stop_tx: Option<watch::Sender<bool>>,
}

impl PeerClient {
    pub fn new() -> Self {
        // 局域网直连明确绕过系统代理，避免代理软件劫持内网 IP 请求
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            status: Arc::new(Mutex::new(RemoteSyncStatus::default())),
            latest: Arc::new(Mutex::new(None)),
            target: Arc::new(Mutex::new(None)),
            stop_tx: None,
        }
    }

    pub fn status_handle(&self) -> Arc<Mutex<RemoteSyncStatus>> {
        self.status.clone()
    }

    pub fn latest_handle(&self) -> Arc<Mutex<Option<RemoteFrame>>> {
        self.latest.clone()
    }

    pub fn status(&self) -> RemoteSyncStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn disconnect(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(true);
        }
        *self.target.lock().unwrap() = None;
        *self.latest.lock().unwrap() = None;
        *self.status.lock().unwrap() = RemoteSyncStatus::default();
    }

    /// 连接到指定远程共享设备，后台保持长连接并实时推送最新歌词快照。
    pub fn connect(
        &mut self,
        target: PeerTarget,
        on_update: Arc<dyn Fn() + Send + Sync>,
    ) -> RemoteSyncStatus {
        self.disconnect();

        let initial_status = RemoteSyncStatus {
            active: true,
            connected: false,
            peer_name: target.display_name.clone(),
            peer_platform: target.platform.clone(),
            peer_url: target.base_url.clone(),
            error: None,
        };
        *self.target.lock().unwrap() = Some(target.clone());
        *self.status.lock().unwrap() = initial_status.clone();

        let (stop_tx, mut stop_rx) = watch::channel(false);
        self.stop_tx = Some(stop_tx);

        let http = self.http.clone();
        let status_shared = self.status.clone();
        let latest_shared = self.latest.clone();

        spawn_background(async move {
            let sse_url = format!("{}/events?token={}", target.base_url, target.token);
            loop {
                if *stop_rx.borrow() {
                    break;
                }
                let connect_fut = http.get(&sse_url).send();
                let resp_res = tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = connect_fut => res,
                };

                match resp_res {
                    Ok(mut resp) => {
                        if resp.status() == reqwest::StatusCode::FORBIDDEN {
                            {
                                let mut st = status_shared.lock().unwrap();
                                st.connected = false;
                                st.error = Some("配对码不正确，请核对对方显示的 6 位配对码".to_string());
                            }
                            on_update();
                            // 配对码错误停止无效重试，等待用户修正或断开
                            let _ = stop_rx.changed().await;
                            break;
                        }
                        if !resp.status().is_success() {
                            {
                                let mut st = status_shared.lock().unwrap();
                                st.connected = false;
                                st.error = Some(format!("连接共享设备失败（状态码 {}）", resp.status().as_u16()));
                            }
                            on_update();
                        } else {
                            {
                                let mut st = status_shared.lock().unwrap();
                                st.connected = true;
                                st.error = None;
                            }
                            on_update();

                            let mut raw_buf: Vec<u8> = Vec::new();
                            loop {
                                let next_chunk = tokio::select! {
                                    _ = stop_rx.changed() => {
                                        if *stop_rx.borrow() {
                                            return;
                                        }
                                        continue;
                                    }
                                    chunk = resp.chunk() => chunk,
                                };
                                match next_chunk {
                                    Ok(Some(bytes)) => {
                                        raw_buf.extend_from_slice(&bytes);
                                        while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                                            let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                                            let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                                            if let Some(json_str) = line.strip_prefix("data:") {
                                                let trimmed = json_str.trim();
                                                if let Ok(payload) =
                                                    serde_json::from_str::<SharedStatePayload>(trimmed)
                                                {
                                                    if !payload.device_name.trim().is_empty() {
                                                        let mut st = status_shared.lock().unwrap();
                                                        st.peer_name = payload.device_name.clone();
                                                        if !payload.platform_kind.is_empty() {
                                                            st.peer_platform = payload.platform_kind.clone();
                                                        }
                                                    }
                                                    *latest_shared.lock().unwrap() = Some(RemoteFrame {
                                                        payload,
                                                        received_at: Instant::now(),
                                                    });
                                                    on_update();
                                                }
                                            }
                                        }
                                    }
                                    Ok(None) | Err(_) => {
                                        break;
                                    }
                                }
                            }
                            if !*stop_rx.borrow() {
                                {
                                    let mut st = status_shared.lock().unwrap();
                                    st.connected = false;
                                    st.error = Some("对方连接暂时中断，正在自动重连…".to_string());
                                }
                                on_update();
                            }
                        }
                    }
                    Err(_) => {
                        {
                            let mut st = status_shared.lock().unwrap();
                            st.connected = false;
                            st.error = Some("无法连接对方设备，请确认处于同一局域网且对方已开启共享".to_string());
                        }
                        on_update();
                    }
                }

                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(2400)) => {}
                }
            }
        });

        initial_status
    }

    /// 向当前连接的远程共享端下发控制指令（暂停、重识、偏移微调）。
    pub async fn send_action(&self, action: &str, delta_ms: i64) -> Result<(), String> {
        let Some(target) = self.target.lock().unwrap().clone() else {
            return Err("当前未连接远程共享设备".to_string());
        };
        let url = format!("{}/api/action", target.base_url);
        let body = CompanionAction {
            action: action.to_string(),
            delta_ms,
            token: target.token.clone(),
        };
        let resp = self
            .http
            .post(&url)
            .header("X-Pairing-Token", &target.token)
            .json(&body)
            .send()
            .await
            .map_err(|err| format!("发送远程控制指令失败: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!("远程设备拒绝控制指令（{}）", resp.status().as_u16()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::CompanionServer;
    use lyrics_provider::{LyricLine, Lyrics};
    use recognizer::Track;
    use sync_engine::{CaptureMode, EngineState};
    use tokio::sync::mpsc;

    #[test]
    fn parses_full_url_and_host_with_pin() {
        let from_url = parse_peer_target(
            "http://192.168.1.28:18765/?token=482916",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(from_url.base_url, "http://192.168.1.28:18765");
        assert_eq!(from_url.token, "482916");

        let from_host =
            parse_peer_target("192.168.1.66:18765", Some("654321"), Some("Android 手机"), Some("android"))
                .unwrap();
        assert_eq!(from_host.base_url, "http://192.168.1.66:18765");
        assert_eq!(from_host.token, "654321");
        assert_eq!(from_host.display_name, "Android 手机");

        assert!(parse_peer_target("192.168.1.66:18765", None, None, None).is_err());
    }

    #[tokio::test]
    async fn bidirectional_host_to_peer_sync_and_remote_control() {
        let snap = EngineSnapshot {
            state: EngineState::Synced,
            mode: CaptureMode::Microphone,
            monitoring_paused: false,
            playback_paused: false,
            track: Some(Track {
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                album: Some("叶惠美".to_string()),
                duration_secs: Some(269.0),
                isrc: None,
                cover_url: None,
                provider: "shazam".to_string(),
                provider_track_id: None,
            }),
            lyrics: Some(Arc::new(Lyrics {
                synced: vec![LyricLine {
                    time: 12.0,
                    end_time: Some(16.0),
                    text: "从出生那年就飘着".to_string(),
                    translation: Some("Floating since birth".to_string()),
                    words: Vec::new(),
                }],
                plain: None,
                instrumental: false,
                has_word_timing: false,
                has_translation: true,
                duration_secs: Some(269.0),
                source: "netease".to_string(),
            })),
            lyrics_loading: false,
            position_secs: Some(13.5),
            rate: 1.0,
            level: 0.2,
            manual_offset_ms: 0,
            output_latency_ms: 0,
            active_device_id: "mobile-mic".to_string(),
            active_device_name: "手机麦克风".to_string(),
            is_bluetooth: false,
            last_rtt_ms: Some(120),
            not_found_hint: false,
            notice: None,
            content_rev: 3,
        };
        let payload = SharedStatePayload {
            snap,
            palette: Some(CoverPalette {
                colors: vec!["#e0566f".into(), "#6a2f7a".into(), "#f0a35e".into()],
                light: false,
            }),
            device_name: "Android 手机".to_string(),
            platform_kind: "android".to_string(),
        };
        let initial_json = serde_json::to_string(&payload).unwrap();
        let (state_tx, state_rx) = watch::channel(initial_json);
        let (act_tx, mut act_rx) = mpsc::unbounded_channel();

        let mut host = CompanionServer::new("phone-1".to_string(), "android".to_string());
        let info = host
            .start(29910, None, "Android 手机".to_string(), state_rx, act_tx, None)
            .await
            .unwrap();

        let mut client = PeerClient::new();
        let target = PeerTarget {
            base_url: format!("http://127.0.0.1:{}", info.port),
            token: info.token.clone(),
            display_name: "Android 手机".to_string(),
            platform: "android".to_string(),
        };
        let notified = Arc::new(tokio::sync::Notify::new());
        let notified_cb = notified.clone();
        client.connect(target, Arc::new(move || notified_cb.notify_one()));

        // 等待接收到共享端的实时曲目与歌词
        let mut received_ok = false;
        for _ in 0..20 {
            if let Some(frame) = client.latest_handle().lock().unwrap().as_ref() {
                if frame.payload.snap.track.as_ref().map(|t| t.title.as_str()) == Some("晴天") {
                    assert_eq!(frame.payload.device_name, "Android 手机");
                    assert_eq!(
                        frame.payload.snap.lyrics.as_ref().unwrap().synced[0].text,
                        "从出生那年就飘着"
                    );
                    received_ok = true;
                    break;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(150), notified.notified()).await;
        }
        assert!(received_ok, "接收端应收到对方手机共享的实时歌词快照");

        // 接收端向共享端发送偏移微调动作
        client.send_action("adjustOffset", -100).await.unwrap();
        let act = tokio::time::timeout(Duration::from_secs(2), act_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(act.action, "adjustOffset");
        assert_eq!(act.delta_ms, -100);

        client.disconnect();
        assert!(!client.status().active);
        drop(state_tx);
        host.stop();
    }
}
