//! 跨网段歌词共享主机端（RelayHost）。
//!
//! 电脑、Android 手机或 iPhone 开启「跨网段共享」后，在博客中转服务创建临时 6 位共享码房间：
//! - 仅在歌词/状态实质变化或定时校时时推送最新快照，节省流量与电量；
//! - 后台长轮询拉取远程观众发回的暂停、重识与偏移微调动作，并同步在线连接人数；
//! - 停止共享或退出时主动关闭房间，房间仅驻留内存并在闲置 15 分钟后自动过期。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::companion::{render_qr_svg, spawn_background, CompanionAction, JsonBroadcastRx};
use crate::peer_client::SharedStatePayload;

pub const DEFAULT_RELAY_API_BASE: &str = "https://okayblog.me/cnv/api/lyric-relay";
pub const DEFAULT_RELAY_VIEW_BASE: &str = "https://okayblog.me/lyric-sync/";

pub fn resolve_relay_api_base() -> String {
    std::env::var("OKAYLYRIC_RELAY_API_BASE")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELAY_API_BASE.to_string())
}

/// 跨网段共享运行状态（供「设备共享」面板展示 6 位共享码、二维码与在线人数）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayStatus {
    pub running: bool,
    pub code: String,
    pub share_url: String,
    pub qr_svg: String,
    pub client_count: usize,
    pub error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRoomResp {
    ok: bool,
    #[serde(default)]
    code: String,
    #[serde(default)]
    host_key: String,
    #[serde(default)]
    share_url: String,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayActionItem {
    action: String,
    #[serde(default)]
    delta_ms: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostPollResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    client_count: usize,
    #[serde(default)]
    actions: Vec<RelayActionItem>,
}

#[derive(Clone, PartialEq)]
struct PushFingerprint {
    state: sync_engine::EngineState,
    monitoring_paused: bool,
    playback_paused: bool,
    content_rev: u64,
    manual_offset_ms: i64,
    lyrics_loading: bool,
    not_found_hint: bool,
    notice: Option<String>,
    palette_colors: Option<Vec<String>>,
    track_title: Option<String>,
    rate_q: i64,
}

struct LastPushed {
    fp: PushFingerprint,
    position_secs: Option<f64>,
    rate: f64,
    sent_at: Instant,
}

fn build_fingerprint(payload: &SharedStatePayload) -> PushFingerprint {
    PushFingerprint {
        state: payload.snap.state,
        monitoring_paused: payload.snap.monitoring_paused,
        playback_paused: payload.snap.playback_paused,
        content_rev: payload.snap.content_rev,
        manual_offset_ms: payload.snap.manual_offset_ms,
        lyrics_loading: payload.snap.lyrics_loading,
        not_found_hint: payload.snap.not_found_hint,
        notice: payload.snap.notice.clone(),
        palette_colors: payload.palette.as_ref().map(|p| p.colors.clone()),
        track_title: payload.snap.track.as_ref().map(|t| t.title.clone()),
        rate_q: (payload.snap.rate * 100.0).round() as i64,
    }
}

/// 判断新快照是否需要立即推送至跨网段中转（跳过仅电平变化或正常匀速推进的帧）。
fn should_push_now(last: Option<&LastPushed>, payload: &SharedStatePayload, now: Instant) -> bool {
    let Some(prev) = last else {
        return true;
    };
    let fp = build_fingerprint(payload);
    if fp != prev.fp {
        return true;
    }
    let elapsed = now.saturating_duration_since(prev.sent_at).as_secs_f64();
    if let (Some(prev_pos), Some(cur_pos)) = (prev.position_secs, payload.snap.position_secs) {
        let predicted = prev_pos + prev.rate * elapsed;
        if (cur_pos - predicted).abs() > 0.35 {
            return true;
        }
    } else if prev.position_secs.is_some() != payload.snap.position_secs.is_some() {
        return true;
    }
    // 播放中每 5 秒同步一次时间轴，待机或暂停时每 12 秒保活一次，防止跨端接收流超时假断
    let interval = if payload.snap.rate > 0.0 { 5.0 } else { 12.0 };
    elapsed >= interval
}

pub struct RelayHost {
    http: reqwest::Client,
    status: Arc<Mutex<RelayStatus>>,
    shutdown_tx: Option<watch::Sender<bool>>,
    active_session: Arc<Mutex<Option<(String, String, String)>>>,
}

impl RelayHost {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .tcp_keepalive(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            status: Arc::new(Mutex::new(RelayStatus::default())),
            shutdown_tx: None,
            active_session: Arc::new(Mutex::new(None)),
        }
    }

    pub fn status(&self) -> RelayStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn status_handle(&self) -> Arc<Mutex<RelayStatus>> {
        self.status.clone()
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some((api_base, code, host_key)) = self.active_session.lock().unwrap().take() {
            let http = self.http.clone();
            spawn_background(async move {
                let url = format!("{api_base}/room/{code}/close");
                let _ = http
                    .post(&url)
                    .header("X-Host-Key", host_key)
                    .timeout(Duration::from_secs(4))
                    .send()
                    .await;
            });
        }
        *self.status.lock().unwrap() = RelayStatus::default();
    }

    /// 创建跨网段共享房间并启动后台状态推送与远程控制监听。
    pub async fn start(
        &mut self,
        device_name: String,
        platform: String,
        state_rx: JsonBroadcastRx,
        action_tx: mpsc::UnboundedSender<CompanionAction>,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<RelayStatus, String> {
        self.start_with_base(
            resolve_relay_api_base(),
            device_name,
            platform,
            state_rx,
            action_tx,
            on_change,
        )
        .await
    }

    pub async fn start_with_base(
        &mut self,
        api_base: String,
        device_name: String,
        platform: String,
        mut state_rx: JsonBroadcastRx,
        action_tx: mpsc::UnboundedSender<CompanionAction>,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<RelayStatus, String> {
        self.stop();

        let initial_raw = state_rx.borrow().clone();
        let initial_val = serde_json::from_str::<serde_json::Value>(&initial_raw).ok();
        let create_body = serde_json::json!({
            "deviceName": device_name,
            "platform": platform,
            "initialState": initial_val,
        });

        let create_url = format!("{api_base}/room");
        let resp = self
            .http
            .post(&create_url)
            .json(&create_body)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|err| format!("连接跨网段共享服务失败，请检查网络: {err}"))?;

        if !resp.status().is_success() {
            return Err(format!(
                "跨网段共享服务暂时不可用（状态码 {}）",
                resp.status().as_u16()
            ));
        }

        let created: CreateRoomResp = resp
            .json()
            .await
            .map_err(|err| format!("解析跨网段共享响应失败: {err}"))?;
        if !created.ok || created.code.is_empty() || created.host_key.is_empty() {
            return Err(created
                .error
                .unwrap_or_else(|| "创建跨网段共享房间失败".to_string()));
        }

        let share_url = if created.share_url.trim().is_empty() {
            format!("{DEFAULT_RELAY_VIEW_BASE}?code={}", created.code)
        } else {
            created.share_url
        };
        let qr_svg = render_qr_svg(&share_url).unwrap_or_default();

        let info = RelayStatus {
            running: true,
            code: created.code.clone(),
            share_url,
            qr_svg,
            client_count: 0,
            error: None,
        };
        *self.status.lock().unwrap() = info.clone();
        *self.active_session.lock().unwrap() =
            Some((api_base.clone(), created.code.clone(), created.host_key.clone()));

        let (stop_tx, stop_rx) = watch::channel(false);
        self.shutdown_tx = Some(stop_tx);

        // 任务 1：按实质变化与低频校时推送最新歌词快照
        let http_push = self.http.clone();
        let status_push = self.status.clone();
        let act_tx_push = action_tx.clone();
        let on_change_push = on_change.clone();
        let api_push = api_base.clone();
        let code_push = created.code.clone();
        let key_push = created.host_key.clone();
        let mut stop_push = stop_rx.clone();
        let stop_signal_push = self.shutdown_tx.clone();

        spawn_background(async move {
            let state_url = format!("{api_push}/room/{code_push}/state");
            let mut last_pushed: Option<LastPushed> = None;
            let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    _ = stop_push.changed() => {
                        if *stop_push.borrow() {
                            break;
                        }
                    }
                    changed = state_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    _ = heartbeat.tick() => {}
                }
                if *stop_push.borrow() {
                    break;
                }
                let raw = state_rx.borrow_and_update().clone();
                if raw.is_empty() {
                    continue;
                }
                let Ok(parsed) = serde_json::from_str::<SharedStatePayload>(&raw) else {
                    continue;
                };
                let now = Instant::now();
                if !should_push_now(last_pushed.as_ref(), &parsed, now) {
                    continue;
                }

                let res = http_push
                    .post(&state_url)
                    .header("X-Host-Key", &key_push)
                    .header("Content-Type", "application/json")
                    .body(raw)
                    .timeout(Duration::from_secs(8))
                    .send()
                    .await;

                match res {
                    Ok(r) if r.status().is_success() => {
                        last_pushed = Some(LastPushed {
                            fp: build_fingerprint(&parsed),
                            position_secs: parsed.snap.position_secs,
                            rate: parsed.snap.rate,
                            sent_at: now,
                        });
                        if let Ok(body) = r.json::<HostPollResp>().await {
                            let mut changed_ui = false;
                            if let Ok(mut st) = status_push.lock() {
                                if st.client_count != body.client_count || st.error.is_some() {
                                    st.client_count = body.client_count;
                                    st.error = None;
                                    changed_ui = true;
                                }
                            }
                            for item in body.actions {
                                let _ = act_tx_push.send(CompanionAction {
                                    action: item.action,
                                    delta_ms: item.delta_ms,
                                    token: code_push.clone(),
                                });
                            }
                            if changed_ui {
                                if let Some(cb) = &on_change_push {
                                    cb();
                                }
                            }
                        }
                    }
                    Ok(r)
                        if r.status() == reqwest::StatusCode::NOT_FOUND
                            || r.status() == reqwest::StatusCode::GONE =>
                    {
                        if let Ok(mut st) = status_push.lock() {
                            st.running = false;
                            st.error = Some("跨网段共享房间已过期，请重新开启或刷新共享码".to_string());
                        }
                        if let Some(cb) = &on_change_push {
                            cb();
                        }
                        if let Some(tx) = &stop_signal_push {
                            let _ = tx.send(true);
                        }
                        break;
                    }
                    Ok(_) | Err(_) => {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        });

        // 任务 2：长轮询拉取远程观众控制动作并实时更新连接人数
        let http_poll = self.http.clone();
        let status_poll = self.status.clone();
        let mut stop_poll = stop_rx;
        let stop_signal_poll = self.shutdown_tx.clone();

        spawn_background(async move {
            let mut last_count: usize = 0;
            loop {
                if *stop_poll.borrow() {
                    break;
                }
                let poll_url = format!(
                    "{api_base}/room/{}/host-actions?lastCount={last_count}",
                    created.code
                );
                let req_fut = http_poll
                    .get(&poll_url)
                    .header("X-Host-Key", &created.host_key)
                    .timeout(Duration::from_secs(22))
                    .send();

                let resp_res = tokio::select! {
                    _ = stop_poll.changed() => {
                        if *stop_poll.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = req_fut => res,
                };

                match resp_res {
                    Ok(r) if r.status().is_success() => {
                        if let Ok(body) = r.json::<HostPollResp>().await {
                            if body.ok {
                                if body.client_count != last_count {
                                    last_count = body.client_count;
                                    if let Ok(mut st) = status_poll.lock() {
                                        st.client_count = body.client_count;
                                        st.error = None;
                                    }
                                    if let Some(cb) = &on_change {
                                        cb();
                                    }
                                }
                                for item in body.actions {
                                    let _ = action_tx.send(CompanionAction {
                                        action: item.action,
                                        delta_ms: item.delta_ms,
                                        token: created.code.clone(),
                                    });
                                }
                            }
                        }
                    }
                    Ok(r)
                        if r.status() == reqwest::StatusCode::NOT_FOUND
                            || r.status() == reqwest::StatusCode::GONE =>
                    {
                        if let Ok(mut st) = status_poll.lock() {
                            st.running = false;
                            st.error = Some("跨网段共享房间已过期，请重新开启或刷新共享码".to_string());
                        }
                        if let Some(cb) = &on_change {
                            cb();
                        }
                        if let Some(tx) = &stop_signal_poll {
                            let _ = tx.send(true);
                        }
                        break;
                    }
                    Ok(_) | Err(_) => {
                        tokio::select! {
                            _ = stop_poll.changed() => {
                                if *stop_poll.borrow() {
                                    break;
                                }
                            }
                            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                        }
                    }
                }
            }
        });

        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer_client::{PeerChannel, PeerClient, PeerTarget};
    use lyrics_provider::{LyricLine, Lyrics};
    use recognizer::Track;
    use sync_engine::{CaptureMode, EngineSnapshot, EngineState};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_payload(title: &str, pos: f64, rev: u64) -> SharedStatePayload {
        SharedStatePayload {
            snap: EngineSnapshot {
                state: EngineState::Synced,
                mode: CaptureMode::Auto,
                monitoring_paused: false,
                playback_paused: false,
                track: Some(Track {
                    title: title.to_string(),
                    artist: "周杰伦".to_string(),
                    album: None,
                    duration_secs: Some(269.0),
                    isrc: None,
                    cover_url: None,
                    provider: "shazam".to_string(),
                    provider_track_id: None,
                }),
                lyrics: Some(Arc::new(Lyrics {
                    synced: vec![LyricLine {
                        time: 10.0,
                        end_time: Some(15.0),
                        text: "故事的小黄花".to_string(),
                        translation: None,
                        words: Vec::new(),
                    }],
                    plain: None,
                    instrumental: false,
                    has_word_timing: false,
                    has_translation: false,
                    duration_secs: Some(269.0),
                    source: "kugou".to_string(),
                })),
                lyrics_loading: false,
                position_secs: Some(pos),
                rate: 1.0,
                level: 0.25,
                manual_offset_ms: 0,
                output_latency_ms: 30,
                active_device_id: "spk".to_string(),
                active_device_name: "扬声器".to_string(),
                is_bluetooth: false,
                last_rtt_ms: Some(90),
                not_found_hint: false,
                notice: None,
                content_rev: rev,
            },
            palette: None,
            device_name: "测试电脑".to_string(),
            platform_kind: "windows".to_string(),
        }
    }

    #[test]
    fn relay_push_filter_skips_steady_ticks_and_flushes_real_changes() {
        let now = Instant::now();
        let p1 = sample_payload("晴天", 12.0, 1);
        assert!(should_push_now(None, &p1, now));

        let last = LastPushed {
            fp: build_fingerprint(&p1),
            position_secs: p1.snap.position_secs,
            rate: p1.snap.rate,
            sent_at: now,
        };
        // 1 秒后匀速推进且仅电平变化 -> 跳过不重复上报
        let mut steady = sample_payload("晴天", 13.0, 1);
        steady.snap.level = 0.05;
        assert!(!should_push_now(Some(&last), &steady, now + Duration::from_secs(1)));

        // 进度跳变超过 0.35s -> 立即推送
        let seeked = sample_payload("晴天", 25.0, 1);
        assert!(should_push_now(Some(&last), &seeked, now + Duration::from_secs(1)));

        // 切歌 -> 立即推送
        let next_song = sample_payload("稻香", 13.0, 2);
        assert!(should_push_now(Some(&last), &next_song, now + Duration::from_secs(1)));

        // 播放中超过 5 秒 -> 定期校时推送
        let later = sample_payload("晴天", 17.2, 1);
        assert!(should_push_now(Some(&last), &later, now + Duration::from_secs(5)));
    }

    #[tokio::test]
    async fn relay_host_and_peer_client_round_trip_via_local_mock_relay() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let state_store: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let actions_store: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let state_srv = state_store.clone();
        let act_srv = actions_store.clone();

        let srv_task = tokio::spawn(async move {
            for _ in 0..24 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let st = state_srv.clone();
                let acts = act_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let (method, target, _, body) = crate::companion::parse_http_request(&req);
                    let path = target.split('?').next().unwrap_or(target);
                    let resp_body = match (method, path) {
                        ("POST", "/room") => {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                                if let Some(init) = v.get("initialState").filter(|x| !x.is_null()) {
                                    *st.lock().unwrap() = init.to_string();
                                }
                            }
                            r#"{"ok":true,"code":"618293","hostKey":"secretkey","shareUrl":"https://okayblog.me/lyric-sync/?code=618293"}"#.to_string()
                        }
                        ("POST", "/room/618293/state") => {
                            *st.lock().unwrap() = body.to_string();
                            r#"{"ok":true,"seq":2,"clientCount":1,"actions":[]}"#.to_string()
                        }
                        ("GET", "/room/618293/host-actions") => {
                            let drained: Vec<_> = acts.lock().unwrap().drain(..).collect();
                            serde_json::json!({"ok":true,"clientCount":1,"actions":drained}).to_string()
                        }
                        ("GET", "/room/618293/events") => {
                            let payload = st.lock().unwrap().clone();
                            let sse = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\r\ndata: {payload}\n\n"
                            );
                            let _ = stream.write_all(sse.as_bytes()).await;
                            tokio::time::sleep(Duration::from_secs(3)).await;
                            return;
                        }
                        ("POST", "/room/618293/action") => {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                                acts.lock().unwrap().push(v);
                            }
                            r#"{"ok":true}"#.to_string()
                        }
                        ("POST", "/room/618293/close") => r#"{"ok":true}"#.to_string(),
                        _ => r#"{"ok":false}"#.to_string(),
                    };
                    let raw = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(raw.as_bytes()).await;
                });
            }
        });

        let p = sample_payload("晴天", 12.5, 1);
        let (state_tx, state_rx) = watch::channel(serde_json::to_string(&p).unwrap());
        let (act_tx, mut act_rx) = mpsc::unbounded_channel();

        let api_base = format!("http://{addr}");
        let mut host = RelayHost::new();
        let info = host
            .start_with_base(
                api_base.clone(),
                "测试电脑".to_string(),
                "windows".to_string(),
                state_rx,
                act_tx,
                None,
            )
            .await
            .unwrap();
        assert!(info.running);
        assert_eq!(info.code, "618293");
        assert!(info.qr_svg.contains("<svg"));

        let mut client = PeerClient::new();
        let notified = Arc::new(tokio::sync::Notify::new());
        let n_cb = notified.clone();
        client.connect(
            PeerTarget {
                channel: PeerChannel::Relay,
                base_url: api_base,
                token: "618293".to_string(),
                display_name: "跨网段共享 (618293)".to_string(),
                platform: String::new(),
            },
            Arc::new(move || n_cb.notify_one()),
        );

        let mut got_track = false;
        for _ in 0..20 {
            if let Some(frame) = client.latest_handle().lock().unwrap().as_ref() {
                if frame.payload.snap.track.as_ref().map(|t| t.title.as_str()) == Some("晴天") {
                    got_track = true;
                    break;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(120), notified.notified()).await;
        }
        assert!(got_track, "跨网段接收端应通过中转收到实时歌词");

        client.send_action("adjustOffset", 100).await.unwrap();
        let act = tokio::time::timeout(Duration::from_secs(3), act_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(act.action, "adjustOffset");
        assert_eq!(act.delta_ms, 100);

        client.disconnect();
        host.stop();
        drop(state_tx);
        srv_task.abort();
    }
}
