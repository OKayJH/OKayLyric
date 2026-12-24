//! 桌面端局域网无线副屏同步服务（轻量 HTTP/1.1 + SSE + 二维码 SVG）。
//!
//! 供 Android 与 iPhone 手机通过同一局域网扫码直接打开全屏同步副屏（支持 PWA 安装），
//! 实时接收电脑端识曲进度与封面配色，并支持经配对口令保护的远程微调控制。

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

const COMPANION_HTML: &str = include_str!("companion_page.html");
const DEFAULT_PORT: u16 = 18765;

/// 无线副屏运行状态（供设置界面展示二维码与局域网访问链接）。
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionStatus {
    pub running: bool,
    pub url: String,
    pub token: String,
    pub port: u16,
    pub qr_svg: String,
    pub client_count: usize,
}

/// 手机副屏发回的远程控制动作。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionAction {
    pub action: String,
    #[serde(default)]
    pub delta_ms: i64,
    #[serde(default)]
    pub token: String,
}

/// 推送给所有已连接手机副屏的实时状态 JSON 字符串通道。
pub type JsonBroadcastRx = watch::Receiver<String>;

pub struct CompanionServer {
    status: Arc<Mutex<CompanionStatus>>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl CompanionServer {
    pub fn new() -> Self {
        Self {
            status: Arc::new(Mutex::new(CompanionStatus::default())),
            shutdown_tx: None,
        }
    }

    pub fn status(&self) -> CompanionStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn status_handle(&self) -> Arc<Mutex<CompanionStatus>> {
        self.status.clone()
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Ok(mut s) = self.status.lock() {
            *s = CompanionStatus::default();
        }
    }

    /// 启动局域网 HTTP + SSE 服务并返回绑定地址、口令与二维码 SVG。
    pub async fn start(
        &mut self,
        preferred_port: u16,
        state_rx: JsonBroadcastRx,
        action_tx: mpsc::UnboundedSender<CompanionAction>,
        on_clients_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<CompanionStatus, String> {
        self.stop();

        let base_port = if preferred_port == 0 {
            DEFAULT_PORT
        } else {
            preferred_port
        };
        let mut listener = None;
        let mut bound_port = base_port;
        for offset in 0..20u16 {
            let candidate = base_port.saturating_add(offset);
            let addr = SocketAddr::from(([0, 0, 0, 0], candidate));
            if let Ok(l) = TcpListener::bind(addr).await {
                bound_port = candidate;
                listener = Some(l);
                break;
            }
        }
        let listener = listener.ok_or_else(|| "局域网副屏端口均被占用，启动失败".to_string())?;

        let token = generate_pairing_token();
        let lan_ip = detect_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
        let url = format!("http://{lan_ip}:{bound_port}/?token={token}");
        let qr_svg = render_qr_svg(&url).unwrap_or_default();

        let info = CompanionStatus {
            running: true,
            url,
            token: token.clone(),
            port: bound_port,
            qr_svg,
            client_count: 0,
        };
        *self.status.lock().unwrap() = info.clone();

        let (stop_tx, mut stop_rx) = watch::channel(false);
        self.shutdown_tx = Some(stop_tx);

        let status_shared = self.status.clone();
        tokio::spawn(async move {
            log::info!("局域网无线副屏服务已启动: {}", info.url);
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, peer_addr)) = accepted else {
                            continue;
                        };
                        let _ = peer_addr;
                        let rx = state_rx.clone();
                        let act_tx = action_tx.clone();
                        let expected_token = token.clone();
                        let st = status_shared.clone();
                        let notify = on_clients_changed.clone();
                        let mut conn_stop = stop_rx.clone();
                        tokio::spawn(async move {
                            let _ = handle_connection(
                                stream,
                                rx,
                                act_tx,
                                expected_token,
                                st,
                                notify,
                                &mut conn_stop,
                            )
                            .await;
                        });
                    }
                }
            }
            log::info!("局域网无线副屏服务已停止");
        });

        Ok(self.status())
    }
}

/// 生成 12 位随机配对口令。
pub fn generate_pairing_token() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    raw[..12].to_string()
}

/// 探测本机主要局域网 IPv4 地址。
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

/// 将局域网访问 URL 编码为清晰矢量二维码 SVG。
pub fn render_qr_svg(content: &str) -> Result<String, String> {
    let code = QrCode::new(content.as_bytes()).map_err(|e| e.to_string())?;
    Ok(code
        .render::<svg::Color<'_>>()
        .min_dimensions(180, 180)
        .quiet_zone(true)
        .dark_color(svg::Color("#16141d"))
        .light_color(svg::Color("#ffffff"))
        .build())
}

async fn handle_connection(
    mut stream: TcpStream,
    mut state_rx: JsonBroadcastRx,
    action_tx: mpsc::UnboundedSender<CompanionAction>,
    expected_token: String,
    status: Arc<Mutex<CompanionStatus>>,
    on_clients_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    stop_rx: &mut watch::Receiver<bool>,
) -> std::io::Result<()> {
    let mut buf = vec![0u8; 8192];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(0);
    if n == 0 {
        return Ok(());
    }
    let req_text = String::from_utf8_lossy(&buf[..n]);
    let (method, target, headers, body) = parse_http_request(&req_text);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_http_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                COMPANION_HTML.as_bytes(),
            )
            .await
        }
        ("GET", "/manifest.webmanifest") => {
            let manifest = r##"{"name":"OKayLyric 无线副屏","short_name":"OKayLyric","start_url":"/","display":"standalone","background_color":"#1c1020","theme_color":"#1c1020"}"##;
            write_http_response(
                &mut stream,
                "200 OK",
                "application/manifest+json; charset=utf-8",
                manifest.as_bytes(),
            )
            .await
        }
        ("GET", "/events") => {
            let q_token = extract_query_param(query, "token").unwrap_or_default();
            if expected_token.is_empty() || q_token != expected_token {
                return write_http_response(
                    &mut stream,
                    "403 Forbidden",
                    "text/plain; charset=utf-8",
                    b"Invalid pairing token",
                )
                .await;
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nAccess-Control-Allow-Origin: *\r\n\r\n";
            stream.write_all(head.as_bytes()).await?;

            {
                if let Ok(mut st) = status.lock() {
                    st.client_count = st.client_count.saturating_add(1);
                }
                if let Some(cb) = &on_clients_changed {
                    cb();
                }
            }
            struct ClientGuard {
                status: Arc<Mutex<CompanionStatus>>,
                on_change: Option<Arc<dyn Fn() + Send + Sync>>,
            }
            impl Drop for ClientGuard {
                fn drop(&mut self) {
                    if let Ok(mut st) = self.status.lock() {
                        st.client_count = st.client_count.saturating_sub(1);
                    }
                    if let Some(cb) = &self.on_change {
                        cb();
                    }
                }
            }
            let client_guard = ClientGuard {
                status,
                on_change: on_clients_changed,
            };
            let _ = &client_guard;

            let initial = state_rx.borrow_and_update().clone();
            if !initial.is_empty() {
                stream
                    .write_all(format!("data: {initial}\n\n").as_bytes())
                    .await?;
            }

            let mut ping = tokio::time::interval(Duration::from_secs(15));
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = ping.tick() => {
                        if stream.write_all(b": ping\n\n").await.is_err() {
                            break;
                        }
                    }
                    changed = state_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let payload = state_rx.borrow_and_update().clone();
                        if !payload.is_empty()
                            && stream
                                .write_all(format!("data: {payload}\n\n").as_bytes())
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            Ok(())
        }
        ("POST", "/api/action") => {
            let header_token = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-pairing-token"))
                .map(|(_, v)| v.trim())
                .unwrap_or("");
            match serde_json::from_str::<CompanionAction>(body.trim()) {
                Ok(act) => {
                    let provided = if !header_token.is_empty() {
                        header_token
                    } else {
                        act.token.as_str()
                    };
                    if expected_token.is_empty() || provided != expected_token {
                        return write_http_response(
                            &mut stream,
                            "403 Forbidden",
                            "application/json",
                            br#"{"ok":false,"error":"unauthorized"}"#,
                        )
                        .await;
                    }
                    let _ = action_tx.send(act);
                    write_http_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#)
                        .await
                }
                Err(_) => {
                    write_http_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        br#"{"ok":false,"error":"invalid payload"}"#,
                    )
                    .await
                }
            }
        }
        ("OPTIONS", _) => {
            let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Content-Type, X-Pairing-Token\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nContent-Length: 0\r\n\r\n";
            stream.write_all(resp.as_bytes()).await
        }
        _ => {
            write_http_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"Not Found",
            )
            .await
        }
    }
}

async fn write_http_response(
    stream: &mut TcpStream,
    status_line: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await
}

pub fn parse_http_request(raw: &str) -> (&str, &str, Vec<(&str, &str)>, &str) {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    (method, target, headers, body)
}

pub fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_request_query_and_renders_qr_svg() {
        let raw = "POST /api/action?token=abc123 HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pairing-Token: abc123\r\n\r\n{\"action\":\"retry\"}";
        let (method, target, headers, body) = parse_http_request(raw);
        assert_eq!(method, "POST");
        assert_eq!(target, "/api/action?token=abc123");
        assert_eq!(headers.len(), 2);
        assert_eq!(body, "{\"action\":\"retry\"}");
        assert_eq!(extract_query_param("a=1&token=abc123", "token").as_deref(), Some("abc123"));

        let svg_out = render_qr_svg("http://192.168.1.10:18765/?token=abc123").unwrap();
        assert!(svg_out.contains("<svg") && svg_out.contains("</svg>"));
    }

    #[tokio::test]
    async fn companion_server_streams_sse_and_enforces_token_on_actions() {
        let (tx, rx) = watch::channel(r#"{"state":"synced","track":{"title":"晴天"}}"#.to_string());
        let (act_tx, mut act_rx) = mpsc::unbounded_channel();
        let mut srv = CompanionServer::new();
        let info = srv.start(29876, rx, act_tx, None).await.unwrap();
        assert!(info.running);
        assert!(info.qr_svg.contains("<svg"));

        // 1. 根路径返回无线副屏页面
        let mut s_index = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s_index
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = vec![0u8; 4096];
        let n = s_index.read(&mut resp).await.unwrap();
        let head = String::from_utf8_lossy(&resp[..n]);
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        assert!(head.contains("OKayLyric 无线副屏"));

        // 2. 错误口令访问事件流返回 403
        let mut s_bad = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s_bad
            .write_all(b"GET /events?token=wrong HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let n_bad = s_bad.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n_bad]).starts_with("HTTP/1.1 403"));

        // 3. 正确口令建立 SSE 并接收推送
        let mut s_sse = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let req_sse = format!(
            "GET /events?token={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
            info.token
        );
        s_sse.write_all(req_sse.as_bytes()).await.unwrap();
        let n_sse = s_sse.read(&mut resp).await.unwrap();
        let sse_text = String::from_utf8_lossy(&resp[..n_sse]);
        assert!(sse_text.contains("text/event-stream"));
        assert!(sse_text.contains("晴天"));

        // 4. 正确口令下发动作成功并到达接收端，错误口令返回 403
        let mut s_act_bad = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let bad_body = r#"{"action":"retry","token":"bad"}"#;
        let bad_req = format!(
            "POST /api/action HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            bad_body.len(),
            bad_body
        );
        s_act_bad.write_all(bad_req.as_bytes()).await.unwrap();
        let n_ab = s_act_bad.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n_ab]).starts_with("HTTP/1.1 403"));

        let mut s_act_ok = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let ok_body = format!(r#"{{"action":"adjustOffset","deltaMs":100,"token":"{}"}}"#, info.token);
        let ok_req = format!(
            "POST /api/action HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            ok_body.len(),
            ok_body
        );
        s_act_ok.write_all(ok_req.as_bytes()).await.unwrap();
        let n_ao = s_act_ok.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n_ao]).starts_with("HTTP/1.1 200 OK"));
        let received = act_rx.recv().await.unwrap();
        assert_eq!(received.action, "adjustOffset");
        assert_eq!(received.delta_ms, 100);

        drop(tx);
        srv.stop();
    }
}
