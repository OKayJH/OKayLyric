//! 跨端双向远程歌词同步接收端（PeerClient）：同时支持局域网直连与 6 位码跨网段共享。
//!
//! 任意 Windows 电脑、Android 手机或 iPhone 均可接入另一台运行 OKayLyric 的设备：
//! - 局域网直连：通过局域网地址 + 6 位配对码或完整共享链接直连对方内置服务；
//! - 跨网段共享：输入对方 6 位跨网段共享码或外网共享链接，在不同无线网络或移动网络间实时同步，
//!   并将暂停、重新识别与时间偏移微调反向转发至对方设备。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sync_engine::EngineSnapshot;
use tokio::sync::watch;

use crate::companion::{
    extract_query_param, spawn_background, CompanionAction, DEFAULT_SHARE_PORT,
};
use crate::palette::CoverPalette;
use crate::relay::resolve_relay_api_base;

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

/// 远程同步通道类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PeerChannel {
    #[default]
    Lan,
    Relay,
}

/// 接收端同步状态（供界面顶部状态与「设备共享」面板展示）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSyncStatus {
    pub active: bool,
    pub connected: bool,
    pub channel: PeerChannel,
    pub peer_name: String,
    pub peer_platform: String,
    pub peer_url: String,
    pub error: Option<String>,
}

/// 解析后的远程共享目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerTarget {
    pub channel: PeerChannel,
    pub base_url: String,
    pub token: String,
    pub display_name: String,
    pub platform: String,
}

fn extract_six_digit_code(raw: &str) -> Option<String> {
    let compact: String = raw.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    if compact.len() == 6 && compact.chars().all(|c| c.is_ascii_digit()) {
        Some(compact)
    } else {
        None
    }
}

/// 解析用户输入的 6 位跨网段共享码、跨网段分享链接、局域网完整共享链接或 `ip:port` + 单独配对码。
pub fn parse_peer_target(
    address_or_url: &str,
    pin: Option<&str>,
    fallback_name: Option<&str>,
    fallback_platform: Option<&str>,
) -> Result<PeerTarget, String> {
    let raw = address_or_url.trim();
    let pin_clean = pin.map(str::trim).unwrap_or("");

    // 1. 直接输入 6 位纯数字共享码（如 "482916" 或 "482 916"），自动走跨网段共享
    if let Some(code) = extract_six_digit_code(raw) {
        let base_url = resolve_relay_api_base();
        return Ok(PeerTarget {
            channel: PeerChannel::Relay,
            base_url,
            token: code.clone(),
            display_name: fallback_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("跨网段共享 ({code})")),
            platform: fallback_platform.unwrap_or("").to_string(),
        });
    }

    if raw.is_empty() {
        if let Some(code) = extract_six_digit_code(pin_clean) {
            return Ok(PeerTarget {
                channel: PeerChannel::Relay,
                base_url: resolve_relay_api_base(),
                token: code.clone(),
                display_name: format!("跨网段共享 ({code})"),
                platform: String::new(),
            });
        }
        return Err("请输入 6 位跨网段共享码，或粘贴对方的共享链接/局域网地址".to_string());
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
        return Err("共享地址缺少主机或地址信息".to_string());
    }
    let (path, query) = path_and_query.split_once('?').unwrap_or((path_and_query, ""));

    // 2. 跨网段分享链接（如 https://okayblog.me/lyric-sync/?code=482916）
    if path.starts_with("lyric-sync") || path.contains("/lyric-sync") || extract_query_param(query, "code").is_some() {
        let url_code = extract_query_param(query, "code").unwrap_or_default();
        let code_raw = if !url_code.trim().is_empty() {
            url_code
        } else {
            pin_clean.to_string()
        };
        let Some(code) = extract_six_digit_code(&code_raw) else {
            return Err("跨网段共享链接缺少有效的 6 位共享码".to_string());
        };
        let base_url = if authority.contains("okayblog.me") {
            resolve_relay_api_base()
        } else {
            format!("{scheme}://{authority}/cnv/api/lyric-relay")
        };
        return Ok(PeerTarget {
            channel: PeerChannel::Relay,
            base_url,
            token: code.clone(),
            display_name: fallback_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("跨网段共享 ({code})")),
            platform: fallback_platform.unwrap_or("").to_string(),
        });
    }

    // 3. 局域网直连地址
    let base_authority = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:{DEFAULT_SHARE_PORT}")
    };
    let base_url = format!("{scheme}://{base_authority}");

    let url_token = extract_query_param(query, "token").unwrap_or_default();
    let token = if !pin_clean.is_empty() {
        pin_clean.to_string()
    } else {
        url_token
    };
    if token.trim().is_empty() {
        return Err("请输入对方的 6 位配对码或粘贴包含口令的完整共享链接".to_string());
    }

    Ok(PeerTarget {
        channel: PeerChannel::Lan,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayPollResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    changed: bool,
    #[serde(default)]
    state: Option<SharedStatePayload>,
}

const SSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const LAN_SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const RELAY_SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const RECONNECT_BACKOFF: Duration = Duration::from_millis(1600);

pub struct PeerClient {
    lan_http: reqwest::Client,
    relay_http: reqwest::Client,
    status: Arc<Mutex<RemoteSyncStatus>>,
    latest: Arc<Mutex<Option<RemoteFrame>>>,
    target: Arc<Mutex<Option<PeerTarget>>>,
    stop_tx: Option<watch::Sender<bool>>,
    lan_idle_timeout: Duration,
    relay_idle_timeout: Duration,
    reconnect_backoff: Duration,
}

impl PeerClient {
    pub fn new() -> Self {
        // 局域网直连明确绕过系统代理并开启 TCP 保活，避免代理劫持或半开连接卡死
        let lan_http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .tcp_keepalive(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        // 跨网段中转走公网 HTTPS，保留系统代理配置并开启 TCP 保活
        let relay_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .tcp_keepalive(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            lan_http,
            relay_http,
            status: Arc::new(Mutex::new(RemoteSyncStatus::default())),
            latest: Arc::new(Mutex::new(None)),
            target: Arc::new(Mutex::new(None)),
            stop_tx: None,
            lan_idle_timeout: LAN_SSE_IDLE_TIMEOUT,
            relay_idle_timeout: RELAY_SSE_IDLE_TIMEOUT,
            reconnect_backoff: RECONNECT_BACKOFF,
        }
    }

    #[cfg(test)]
    fn with_timeouts(lan_idle: Duration, relay_idle: Duration, backoff: Duration) -> Self {
        let mut c = Self::new();
        c.lan_idle_timeout = lan_idle;
        c.relay_idle_timeout = relay_idle;
        c.reconnect_backoff = backoff;
        c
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

        let peer_url_display = if target.channel == PeerChannel::Relay {
            format!("跨网段共享码 {}", target.token)
        } else {
            target.base_url.clone()
        };
        let initial_status = RemoteSyncStatus {
            active: true,
            connected: false,
            channel: target.channel,
            peer_name: target.display_name.clone(),
            peer_platform: target.platform.clone(),
            peer_url: peer_url_display,
            error: None,
        };
        *self.target.lock().unwrap() = Some(target.clone());
        *self.status.lock().unwrap() = initial_status.clone();

        let (stop_tx, stop_rx) = watch::channel(false);
        self.stop_tx = Some(stop_tx);

        let status_shared = self.status.clone();
        let latest_shared = self.latest.clone();

        match target.channel {
            PeerChannel::Lan => {
                let http = self.lan_http.clone();
                let idle_timeout = self.lan_idle_timeout;
                let backoff = self.reconnect_backoff;
                spawn_background(run_lan_loop(
                    http,
                    target,
                    status_shared,
                    latest_shared,
                    stop_rx,
                    on_update,
                    idle_timeout,
                    backoff,
                ));
            }
            PeerChannel::Relay => {
                let http = self.relay_http.clone();
                let idle_timeout = self.relay_idle_timeout;
                let backoff = self.reconnect_backoff;
                spawn_background(run_relay_loop(
                    http,
                    target,
                    status_shared,
                    latest_shared,
                    stop_rx,
                    on_update,
                    idle_timeout,
                    backoff,
                ));
            }
        }

        initial_status
    }

    /// 向当前连接的远程共享端下发控制指令（暂停、重识、偏移微调）。
    pub async fn send_action(&self, action: &str, delta_ms: i64) -> Result<(), String> {
        let Some(target) = self.target.lock().unwrap().clone() else {
            return Err("当前未连接远程共享设备".to_string());
        };
        match target.channel {
            PeerChannel::Lan => {
                let url = format!("{}/api/action", target.base_url);
                let body = CompanionAction {
                    action: action.to_string(),
                    delta_ms,
                    token: target.token.clone(),
                };
                let resp = self
                    .lan_http
                    .post(&url)
                    .header("X-Pairing-Token", &target.token)
                    .json(&body)
                    .timeout(Duration::from_secs(6))
                    .send()
                    .await
                    .map_err(|err| format!("发送远程控制指令失败: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("远程设备拒绝控制指令（{}）", resp.status().as_u16()));
                }
                Ok(())
            }
            PeerChannel::Relay => {
                let url = format!("{}/room/{}/action", target.base_url, target.token);
                let body = serde_json::json!({
                    "action": action,
                    "deltaMs": delta_ms,
                });
                let resp = self
                    .relay_http
                    .post(&url)
                    .json(&body)
                    .timeout(Duration::from_secs(8))
                    .send()
                    .await
                    .map_err(|err| format!("发送跨网段控制指令失败: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("远程控制指令失败（{}）", resp.status().as_u16()));
                }
                Ok(())
            }
        }
    }
}

fn apply_received_payload(
    payload: SharedStatePayload,
    status_shared: &Arc<Mutex<RemoteSyncStatus>>,
    latest_shared: &Arc<Mutex<Option<RemoteFrame>>>,
    on_update: &Arc<dyn Fn() + Send + Sync>,
) {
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

#[allow(clippy::too_many_arguments)]
async fn run_lan_loop(
    http: reqwest::Client,
    target: PeerTarget,
    status_shared: Arc<Mutex<RemoteSyncStatus>>,
    latest_shared: Arc<Mutex<Option<RemoteFrame>>>,
    mut stop_rx: watch::Receiver<bool>,
    on_update: Arc<dyn Fn() + Send + Sync>,
    idle_timeout: Duration,
    reconnect_backoff: Duration,
) {
    let sse_url = format!("{}/events?token={}", target.base_url, target.token);
    loop {
        if *stop_rx.borrow() {
            break;
        }
        let connect_fut = tokio::time::timeout(SSE_HANDSHAKE_TIMEOUT, http.get(&sse_url).send());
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
            Ok(Ok(mut resp)) => {
                if resp.status() == reqwest::StatusCode::FORBIDDEN {
                    {
                        let mut st = status_shared.lock().unwrap();
                        st.connected = false;
                        st.error = Some("配对码不正确，请核对对方显示的 6 位配对码".to_string());
                    }
                    on_update();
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
                            chunk = tokio::time::timeout(idle_timeout, resp.chunk()) => chunk,
                        };
                        match next_chunk {
                            Ok(Ok(Some(bytes))) => {
                                raw_buf.extend_from_slice(&bytes);
                                while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                                    let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                                    let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                                    if let Some(json_str) = line.strip_prefix("data:") {
                                        let trimmed = json_str.trim();
                                        if let Ok(payload) =
                                            serde_json::from_str::<SharedStatePayload>(trimmed)
                                        {
                                            apply_received_payload(
                                                payload,
                                                &status_shared,
                                                &latest_shared,
                                                &on_update,
                                            );
                                        }
                                    }
                                }
                            }
                            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
                                // 对端关闭、传输错误或超过静默心跳窗口（半开断流）-> 立即断开并重连刷新最新曲目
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
            Ok(Err(_)) | Err(_) => {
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
            _ = tokio::time::sleep(reconnect_backoff) => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_relay_loop(
    http: reqwest::Client,
    target: PeerTarget,
    status_shared: Arc<Mutex<RemoteSyncStatus>>,
    latest_shared: Arc<Mutex<Option<RemoteFrame>>>,
    mut stop_rx: watch::Receiver<bool>,
    on_update: Arc<dyn Fn() + Send + Sync>,
    idle_timeout: Duration,
    reconnect_backoff: Duration,
) {
    let sse_url = format!("{}/room/{}/events", target.base_url, target.token);
    let viewer_id = format!("app-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let mut use_poll = false;
    let mut last_seq: u64 = 0;

    loop {
        if *stop_rx.borrow() {
            break;
        }

        if !use_poll {
            let connect_fut = tokio::time::timeout(SSE_HANDSHAKE_TIMEOUT, http.get(&sse_url).send());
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
                Ok(Ok(mut resp)) => {
                    if resp.status() == reqwest::StatusCode::NOT_FOUND
                        || resp.status() == reqwest::StatusCode::GONE
                    {
                        {
                            let mut st = status_shared.lock().unwrap();
                            st.connected = false;
                            st.error = Some("共享码不存在或对方已停止跨网段共享".to_string());
                        }
                        on_update();
                        let _ = stop_rx.changed().await;
                        break;
                    }
                    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        {
                            let mut st = status_shared.lock().unwrap();
                            st.connected = false;
                            st.error = Some("尝试过于频繁，请稍后再试".to_string());
                        }
                        on_update();
                        let _ = stop_rx.changed().await;
                        break;
                    }
                    if !resp.status().is_success() {
                        use_poll = true;
                        last_seq = 0;
                        continue;
                    }

                    {
                        let mut st = status_shared.lock().unwrap();
                        st.connected = true;
                        st.error = None;
                    }
                    on_update();

                    let mut raw_buf: Vec<u8> = Vec::new();
                    let mut closed_by_host = false;
                    let mut got_any_event = false;
                    let mut stalled = false;
                    loop {
                        let next_chunk = tokio::select! {
                            _ = stop_rx.changed() => {
                                if *stop_rx.borrow() {
                                    return;
                                }
                                continue;
                            }
                            chunk = tokio::time::timeout(idle_timeout, resp.chunk()) => chunk,
                        };
                        match next_chunk {
                            Ok(Ok(Some(bytes))) => {
                                raw_buf.extend_from_slice(&bytes);
                                while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                                    let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                                    let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                                    if line == "event: closed" {
                                        closed_by_host = true;
                                        break;
                                    }
                                    if let Some(json_str) = line.strip_prefix("data:") {
                                        let trimmed = json_str.trim();
                                        if let Ok(payload) =
                                            serde_json::from_str::<SharedStatePayload>(trimmed)
                                        {
                                            got_any_event = true;
                                            apply_received_payload(
                                                payload,
                                                &status_shared,
                                                &latest_shared,
                                                &on_update,
                                            );
                                        }
                                    }
                                }
                                if closed_by_host {
                                    break;
                                }
                            }
                            Ok(Ok(None)) | Ok(Err(_)) => break,
                            Err(_) => {
                                // 公网代理或移动网络静默中断 SSE 后立即切入可靠长轮询并全量拉新
                                stalled = true;
                                break;
                            }
                        }
                    }

                    if closed_by_host {
                        {
                            let mut st = status_shared.lock().unwrap();
                            st.connected = false;
                            st.error = Some("对方已停止跨网段共享".to_string());
                        }
                        on_update();
                        let _ = stop_rx.changed().await;
                        break;
                    }
                    if !got_any_event || stalled {
                        use_poll = true;
                        last_seq = 0;
                        continue;
                    }
                }
                Ok(Err(_)) | Err(_) => {
                    use_poll = true;
                    last_seq = 0;
                }
            }
        }

        if use_poll {
            let poll_url = format!(
                "{}/room/{}/poll?since={last_seq}&viewerId={viewer_id}",
                target.base_url, target.token
            );
            let poll_fut = http
                .get(&poll_url)
                .timeout(Duration::from_secs(22))
                .send();
            let resp_res = tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = poll_fut => res,
            };

            match resp_res {
                Ok(resp) => {
                    if resp.status() == reqwest::StatusCode::NOT_FOUND
                        || resp.status() == reqwest::StatusCode::GONE
                    {
                        {
                            let mut st = status_shared.lock().unwrap();
                            st.connected = false;
                            st.error = Some("共享码不存在或对方已停止跨网段共享".to_string());
                        }
                        on_update();
                        let _ = stop_rx.changed().await;
                        break;
                    }
                    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        {
                            let mut st = status_shared.lock().unwrap();
                            st.connected = false;
                            st.error = Some("尝试过于频繁，请稍后再试".to_string());
                        }
                        on_update();
                        let _ = stop_rx.changed().await;
                        break;
                    }
                    if resp.status().is_success() {
                        if let Ok(body) = resp.json::<RelayPollResp>().await {
                            if body.ok {
                                let was_connected = status_shared.lock().unwrap().connected;
                                if !was_connected {
                                    let mut st = status_shared.lock().unwrap();
                                    st.connected = true;
                                    st.error = None;
                                    drop(st);
                                    on_update();
                                }
                                last_seq = body.seq;
                                if body.changed {
                                    if let Some(payload) = body.state {
                                        apply_received_payload(
                                            payload,
                                            &status_shared,
                                            &latest_shared,
                                            &on_update,
                                        );
                                    }
                                }
                                continue;
                            }
                        }
                    }
                    last_seq = 0;
                    {
                        let mut st = status_shared.lock().unwrap();
                        st.connected = false;
                        st.error = Some("跨网段连接暂时波动，正在自动重连…".to_string());
                    }
                    on_update();
                }
                Err(_) => {
                    last_seq = 0;
                    {
                        let mut st = status_shared.lock().unwrap();
                        st.connected = false;
                        st.error = Some("无法连接跨网段共享服务，正在重试…".to_string());
                    }
                    on_update();
                }
            }
        }

        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(reconnect_backoff) => {}
        }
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
    fn parses_lan_and_cross_network_relay_targets() {
        let from_url = parse_peer_target(
            "http://192.168.1.28:18765/?token=482916",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(from_url.channel, PeerChannel::Lan);
        assert_eq!(from_url.base_url, "http://192.168.1.28:18765");
        assert_eq!(from_url.token, "482916");

        let from_host =
            parse_peer_target("192.168.1.66:18765", Some("654321"), Some("Android 手机"), Some("android"))
                .unwrap();
        assert_eq!(from_host.channel, PeerChannel::Lan);
        assert_eq!(from_host.base_url, "http://192.168.1.66:18765");
        assert_eq!(from_host.token, "654321");
        assert_eq!(from_host.display_name, "Android 手机");

        // 裸 6 位共享码（支持空格）自动走跨网段共享
        let from_code = parse_peer_target("482 916", None, None, None).unwrap();
        assert_eq!(from_code.channel, PeerChannel::Relay);
        assert_eq!(from_code.token, "482916");

        // 跨网段外网分享链接自动走跨网段共享
        let from_share = parse_peer_target(
            "https://okayblog.me/lyric-sync/?code=731504",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(from_share.channel, PeerChannel::Relay);
        assert_eq!(from_share.token, "731504");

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
            channel: PeerChannel::Lan,
            base_url: format!("http://127.0.0.1:{}", info.port),
            token: info.token.clone(),
            display_name: "Android 手机".to_string(),
            platform: "android".to_string(),
        };
        let notified = Arc::new(tokio::sync::Notify::new());
        let notified_cb = notified.clone();
        client.connect(target, Arc::new(move || notified_cb.notify_one()));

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

    #[tokio::test]
    async fn lan_client_recovers_from_half_open_stalled_sse_and_receives_new_song() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let make_payload = |title: &str, rev: u64| {
            serde_json::to_string(&SharedStatePayload {
                snap: EngineSnapshot {
                    state: EngineState::Synced,
                    mode: CaptureMode::Microphone,
                    monitoring_paused: false,
                    playback_paused: false,
                    track: Some(Track {
                        title: title.to_string(),
                        artist: "测试歌手".to_string(),
                        album: None,
                        duration_secs: Some(210.0),
                        isrc: None,
                        cover_url: None,
                        provider: "shazam".to_string(),
                        provider_track_id: None,
                    }),
                    lyrics: None,
                    lyrics_loading: false,
                    position_secs: Some(15.0),
                    rate: 1.0,
                    level: 0.2,
                    manual_offset_ms: 0,
                    output_latency_ms: 0,
                    active_device_id: "mobile-mic".to_string(),
                    active_device_name: "iPhone 麦克风".to_string(),
                    is_bluetooth: false,
                    last_rtt_ms: Some(100),
                    not_found_hint: false,
                    notice: None,
                    content_rev: rev,
                },
                palette: None,
                device_name: "iPhone".to_string(),
                platform_kind: "ios".to_string(),
            })
            .unwrap()
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let conn_count = Arc::new(AtomicUsize::new(0));
        let conn_count_srv = conn_count.clone();
        let p1 = make_payload("旧歌卡顿前", 1);
        let p2 = make_payload("重连后新歌", 5);

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let idx = conn_count_srv.fetch_add(1, Ordering::SeqCst);
                let body = if idx == 0 { p1.clone() } else { p2.clone() };
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 2048];
                    let _ = stream.read(&mut req_buf).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\r\ndata: {body}\n\n"
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    // 首条连接刻意保持打开但不再发任何字节（模拟 iPhone 锁屏或切后台造成的半开死连接）
                    tokio::time::sleep(Duration::from_secs(10)).await;
                });
            }
        });

        let mut client = PeerClient::with_timeouts(
            Duration::from_millis(220),
            Duration::from_millis(220),
            Duration::from_millis(60),
        );
        let notified = Arc::new(tokio::sync::Notify::new());
        let n_cb = notified.clone();
        client.connect(
            PeerTarget {
                channel: PeerChannel::Lan,
                base_url: format!("http://{addr}"),
                token: "123456".to_string(),
                display_name: "iPhone".to_string(),
                platform: "ios".to_string(),
            },
            Arc::new(move || n_cb.notify_one()),
        );

        let mut saw_first = false;
        let mut saw_second = false;
        for _ in 0..30 {
            if let Some(frame) = client.latest_handle().lock().unwrap().as_ref() {
                let title = frame.payload.snap.track.as_ref().map(|t| t.title.as_str());
                if title == Some("旧歌卡顿前") {
                    saw_first = true;
                } else if title == Some("重连后新歌") {
                    saw_second = true;
                    break;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(120), notified.notified()).await;
        }
        assert!(saw_first, "首次连接应先收到旧歌快照");
        assert!(
            saw_second,
            "半开连接超过静默超时后应自动重连并同步到新歌（实际连接次数: {}）",
            conn_count.load(Ordering::SeqCst)
        );

        client.disconnect();
        srv.abort();
    }
}
