//! 跨端局域网双向歌词共享服务与设备发现（HTTP/1.1 + SSE + 二维码 SVG + UDP 局域网广播）。
//!
//! 同时运行于 Windows、Android 与 iOS：
//! - 任意一端开启「共享本机给其他设备」后，启动局域网共享服务并广播本机设备名与在播曲目（绝不广播配对码）；
//! - 浏览器扫码即可免安装打开全屏同步页面；
//! - 另一台电脑或手机上的 OKayLyric 客户端可通过局域网发现列表 + 6 位配对码或直接粘贴链接实时同步。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket as TokioUdpSocket};
use tokio::sync::{mpsc, watch};

const COMPANION_HTML: &str = include_str!("companion_page.html");
pub const DEFAULT_SHARE_PORT: u16 = 18765;
pub const DISCOVERY_UDP_PORT: u16 = 18766;
const DISCOVERY_MAGIC: &str = "OKAYLYRIC_PEER_V1";

/// 局域网可选访问地址（网卡名称 + IPv4）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAddressOption {
    pub ip: String,
    pub label: String,
    pub is_virtual: bool,
}

/// 局域网中发现的其他在线 OKayLyric 共享设备。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub host: String,
    pub port: u16,
    pub track_title: String,
    pub track_artist: String,
}

/// 本机共享服务运行状态（供设置界面展示二维码、6 位配对码、网卡选择与访问地址）。
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionStatus {
    pub running: bool,
    pub device_id: String,
    pub device_name: String,
    pub host: String,
    pub url: String,
    pub token: String,
    pub port: u16,
    pub qr_svg: String,
    pub client_count: usize,
    pub candidates: Vec<LanAddressOption>,
}

/// 远程设备发回的控制动作。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionAction {
    pub action: String,
    #[serde(default)]
    pub delta_ms: i64,
    #[serde(default)]
    pub token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveryBeaconPacket {
    magic: String,
    device_id: String,
    device_name: String,
    platform: String,
    host: String,
    port: u16,
    #[serde(default)]
    track_title: String,
    #[serde(default)]
    track_artist: String,
}

/// 推送给所有已连接远程设备的实时状态 JSON 字符串通道。
pub type JsonBroadcastRx = watch::Receiver<String>;

/// 诊断报告生成器（供局域网 `/api/diag` 携带配对码拉取真机实时日志与布局数据）。
pub type DiagProvider = Arc<dyn Fn() -> String + Send + Sync>;

pub struct CompanionServer {
    status: Arc<Mutex<CompanionStatus>>,
    shutdown_tx: Option<watch::Sender<bool>>,
    device_id: String,
    platform: String,
    track_summary: Arc<Mutex<(String, String)>>,
    diag_provider: Arc<Mutex<Option<DiagProvider>>>,
}

impl CompanionServer {
    pub fn new(device_id: String, platform: String) -> Self {
        Self {
            status: Arc::new(Mutex::new(CompanionStatus {
                device_id: device_id.clone(),
                ..CompanionStatus::default()
            })),
            shutdown_tx: None,
            device_id,
            platform,
            track_summary: Arc::new(Mutex::new((String::new(), String::new()))),
            diag_provider: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_diag_provider(&self, provider: DiagProvider) {
        if let Ok(mut guard) = self.diag_provider.lock() {
            *guard = Some(provider);
        }
    }

    pub fn status(&self) -> CompanionStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn status_handle(&self) -> Arc<Mutex<CompanionStatus>> {
        self.status.clone()
    }

    pub fn track_summary_handle(&self) -> Arc<Mutex<(String, String)>> {
        self.track_summary.clone()
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Ok(mut st) = self.status.lock() {
            *st = CompanionStatus {
                device_id: self.device_id.clone(),
                ..CompanionStatus::default()
            };
        }
    }

    /// 切换二维码、访问链接与局域网广播所使用的 IPv4 地址（无需重启监听端口）。
    pub fn set_host(&self, preferred_host: Option<&str>) -> CompanionStatus {
        let candidates = enumerate_lan_ipv4_candidates();
        let chosen = pick_host_ip(&candidates, preferred_host);
        if let Ok(mut st) = self.status.lock() {
            st.candidates = candidates;
            if st.running {
                st.host = chosen.clone();
                st.url = format!("http://{}:{}/?token={}", chosen, st.port, st.token);
                st.qr_svg = render_qr_svg(&st.url).unwrap_or_default();
            }
            return st.clone();
        }
        self.status()
    }

    /// 启动跨端局域网 HTTP + SSE 共享服务与 UDP 发现广播，返回绑定地址、6 位配对码与二维码 SVG。
    pub async fn start(
        &mut self,
        preferred_port: u16,
        preferred_host: Option<&str>,
        device_name: String,
        state_rx: JsonBroadcastRx,
        action_tx: mpsc::UnboundedSender<CompanionAction>,
        on_clients_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<CompanionStatus, String> {
        self.stop();

        let base_port = if preferred_port == 0 {
            DEFAULT_SHARE_PORT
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
        let listener = listener.ok_or_else(|| "局域网共享端口均被占用，启动失败".to_string())?;

        let token = generate_pairing_code();
        let candidates = enumerate_lan_ipv4_candidates();
        let chosen_host = pick_host_ip(&candidates, preferred_host);
        let url = format!("http://{chosen_host}:{bound_port}/?token={token}");
        let qr_svg = render_qr_svg(&url).unwrap_or_default();

        let info = CompanionStatus {
            running: true,
            device_id: self.device_id.clone(),
            device_name: device_name.clone(),
            host: chosen_host,
            url,
            token: token.clone(),
            port: bound_port,
            qr_svg,
            client_count: 0,
            candidates,
        };
        *self.status.lock().unwrap() = info.clone();

        let (stop_tx, mut stop_rx) = watch::channel(false);
        self.shutdown_tx = Some(stop_tx);

        // 启动非敏感 UDP 局域网发现广播（仅播报设备名、地址、端口与在播曲目，不广播配对码）
        let status_for_beacon = self.status.clone();
        let track_for_beacon = self.track_summary.clone();
        let mut beacon_stop = stop_rx.clone();
        let beacon_platform = self.platform.clone();
        let beacon_id = self.device_id.clone();
        tokio::spawn(async move {
            let Ok(sock) = TokioUdpSocket::bind("0.0.0.0:0").await else {
                return;
            };
            if sock.set_broadcast(true).is_err() {
                return;
            }
            let dest = SocketAddr::from(([255, 255, 255, 255], DISCOVERY_UDP_PORT));
            let mut ticker = tokio::time::interval(Duration::from_secs(2));
            loop {
                tokio::select! {
                    _ = beacon_stop.changed() => {
                        if *beacon_stop.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let (running, host, port, name) = {
                            let st = status_for_beacon.lock().unwrap();
                            (st.running, st.host.clone(), st.port, st.device_name.clone())
                        };
                        if !running || host.is_empty() || host == "127.0.0.1" {
                            continue;
                        }
                        let (title, artist) = track_for_beacon.lock().unwrap().clone();
                        let pkt = DiscoveryBeaconPacket {
                            magic: DISCOVERY_MAGIC.to_string(),
                            device_id: beacon_id.clone(),
                            device_name: name,
                            platform: beacon_platform.clone(),
                            host,
                            port,
                            track_title: title,
                            track_artist: artist,
                        };
                        if let Ok(bytes) = serde_json::to_vec(&pkt) {
                            let _ = sock.send_to(&bytes, dest).await;
                        }
                    }
                }
            }
        });

        let status_shared = self.status.clone();
        let platform_for_http = self.platform.clone();
        let diag_shared = self.diag_provider.clone();
        tokio::spawn(async move {
            log::info!("局域网双向共享服务已启动: {}", info.url);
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
                        let _ = stream.set_nodelay(true);
                        let _ = peer_addr;
                        let rx = state_rx.clone();
                        let act_tx = action_tx.clone();
                        let expected_token = token.clone();
                        let st = status_shared.clone();
                        let plat = platform_for_http.clone();
                        let notify = on_clients_changed.clone();
                        let diag = diag_shared.clone();
                        let mut conn_stop = stop_rx.clone();
                        tokio::spawn(async move {
                            let _ = handle_connection(
                                stream,
                                rx,
                                act_tx,
                                expected_token,
                                st,
                                plat,
                                notify,
                                diag,
                                &mut conn_stop,
                            )
                            .await;
                        });
                    }
                }
            }
            log::info!("局域网双向共享服务已停止");
        });

        Ok(self.status())
    }
}

pub(crate) fn spawn_background<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        tauri::async_runtime::spawn(fut);
    }
}

/// 局域网设备发现监听器：接收同网段其他 OKayLyric 实例广播并自动淘汰离线设备。
pub struct PeerDiscovery {
    peers: Arc<Mutex<HashMap<String, (DiscoveredPeer, Instant)>>>,
}

impl PeerDiscovery {
    pub fn start(self_device_id: String, on_changed: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        let peers: Arc<Mutex<HashMap<String, (DiscoveredPeer, Instant)>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let peers_bg = peers.clone();

        spawn_background(async move {
            let Some(sock) = bind_reusable_udp(DISCOVERY_UDP_PORT) else {
                log::debug!("局域网发现端口 {} 未能绑定，将使用链接直连模式", DISCOVERY_UDP_PORT);
                return;
            };
            let mut buf = vec![0u8; 2048];
            let mut prune_tick = tokio::time::interval(Duration::from_secs(3));
            loop {
                tokio::select! {
                    recv = sock.recv_from(&mut buf) => {
                        let Ok((n, src)) = recv else {
                            continue;
                        };
                        let Ok(pkt) = serde_json::from_slice::<DiscoveryBeaconPacket>(&buf[..n]) else {
                            continue;
                        };
                        if let Some(peer) = accept_beacon_packet(pkt, src.ip(), &self_device_id) {
                            let changed = {
                                let mut map = peers_bg.lock().unwrap();
                                let prev = map.get(&peer.device_id).map(|(p, _)| p.clone());
                                map.insert(peer.device_id.clone(), (peer.clone(), Instant::now()));
                                prev.as_ref() != Some(&peer)
                            };
                            if changed {
                                if let Some(cb) = &on_changed {
                                    cb();
                                }
                            }
                        }
                    }
                    _ = prune_tick.tick() => {
                        let removed = {
                            let mut map = peers_bg.lock().unwrap();
                            let before = map.len();
                            map.retain(|_, (_, seen)| seen.elapsed() < Duration::from_secs(9));
                            map.len() != before
                        };
                        if removed {
                            if let Some(cb) = &on_changed {
                                cb();
                            }
                        }
                    }
                }
            }
        });

        Self { peers }
    }

    pub fn list(&self) -> Vec<DiscoveredPeer> {
        let mut items: Vec<DiscoveredPeer> = self
            .peers
            .lock()
            .unwrap()
            .values()
            .filter(|(_, seen)| seen.elapsed() < Duration::from_secs(9))
            .map(|(p, _)| p.clone())
            .collect();
        items.sort_by(|a, b| a.device_name.cmp(&b.device_name).then_with(|| a.host.cmp(&b.host)));
        items
    }
}

fn accept_beacon_packet(
    pkt: DiscoveryBeaconPacket,
    src_ip: IpAddr,
    self_device_id: &str,
) -> Option<DiscoveredPeer> {
    if pkt.magic != DISCOVERY_MAGIC
        || pkt.device_id.trim().is_empty()
        || pkt.device_id == self_device_id
        || pkt.port == 0
    {
        return None;
    }
    let host = if pkt.host.trim().is_empty() || pkt.host == "127.0.0.1" {
        src_ip.to_string()
    } else {
        pkt.host
    };
    Some(DiscoveredPeer {
        device_id: pkt.device_id,
        device_name: if pkt.device_name.trim().is_empty() {
            "OKayLyric 设备".to_string()
        } else {
            pkt.device_name
        },
        platform: pkt.platform,
        host,
        port: pkt.port,
        track_title: pkt.track_title,
        track_artist: pkt.track_artist,
    })
}

fn bind_reusable_udp(port: u16) -> Option<TokioUdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    let _ = sock.set_reuse_address(true);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    sock.bind(&addr.into()).ok()?;
    sock.set_nonblocking(true).ok()?;
    let std_sock: UdpSocket = sock.into();
    TokioUdpSocket::from_std(std_sock).ok()
}

/// 生成 6 位随机数字配对码（便于电脑与手机间快速输入或扫码校验）。
pub fn generate_pairing_code() -> String {
    let bytes = *uuid::Uuid::new_v4().as_bytes();
    let num = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 1_000_000;
    format!("{num:06}")
}

/// 生成默认友好设备名称。
pub fn default_device_name(platform: &str) -> String {
    match platform {
        "android" => "Android 手机".to_string(),
        "ios" => "iPhone".to_string(),
        _ => std::env::var("COMPUTERNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|name| format!("{name}（电脑）"))
            .unwrap_or_else(|| "Windows 电脑".to_string()),
    }
}

#[derive(Clone, Debug)]
struct RawAdapterAddr {
    ip: Ipv4Addr,
    name: String,
    description: String,
    is_wifi_or_eth: bool,
    has_gateway: bool,
    oper_up: bool,
}

fn is_benchmark_or_tun_ip(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    // 198.18.0.0/15：Clash / Mihomo / Sing-box / Shadowrocket 等代理 TUN 虚拟网段
    octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
}

fn is_cgnat_ip(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    // 100.64.0.0/10：运营商级 NAT 及 Tailscale / ZeroTier 等覆盖网络
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
}

fn is_rfc1918_private(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168)
}

fn is_virtual_adapter(name: &str, description: &str, is_wifi_or_eth: bool, ip: Ipv4Addr) -> bool {
    if !is_wifi_or_eth || is_cgnat_ip(ip) {
        return true;
    }
    let combined = format!("{} {}", name.to_lowercase(), description.to_lowercase());
    const VIRTUAL_KEYWORDS: &[&str] = &[
        "vethernet",
        "hyper-v",
        "wsl",
        "vmware",
        "virtualbox",
        "vbox",
        "virtual",
        "tunnel",
        "wintun",
        "wireguard",
        "tailscale",
        "zerotier",
        "clash",
        "mihomo",
        "meta",
        "sing-box",
        "tap-windows",
        "openvpn",
        "radmin",
        "hamachi",
        "docker",
        "loopback",
        "bluetooth",
        "蓝牙",
        "vpn",
        "utun",
        "pdp_ip",
        "rmnet",
        "ccmni",
        "awdl",
        "llw",
        "ipsec",
        "dummy",
        "p2p",
        "veth",
    ];
    let name_lower = name.to_lowercase();
    if name_lower.starts_with("tun")
        || name_lower.starts_with("utun")
        || name_lower.starts_with("wg")
        || name_lower.starts_with("rmnet")
        || name_lower.starts_with("pdp_ip")
        || name_lower.starts_with("br-")
    {
        return true;
    }
    VIRTUAL_KEYWORDS.iter().any(|kw| combined.contains(kw))
}

fn rank_lan_candidates(adapters: &[RawAdapterAddr]) -> Vec<LanAddressOption> {
    let mut scored: Vec<(i32, LanAddressOption)> = Vec::new();
    for ad in adapters {
        if !ad.oper_up
            || ad.ip.is_loopback()
            || ad.ip.is_link_local()
            || ad.ip.is_unspecified()
            || ad.ip.is_multicast()
            || ad.ip.is_broadcast()
            || is_benchmark_or_tun_ip(ad.ip)
        {
            continue;
        }
        let virtual_flag = is_virtual_adapter(&ad.name, &ad.description, ad.is_wifi_or_eth, ad.ip);
        let mut score: i32 = 0;
        if !virtual_flag {
            score += 1000;
        }
        if ad.has_gateway {
            score += 300;
        }
        let octets = ad.ip.octets();
        if octets[0] == 192 && octets[1] == 168 {
            score += 200;
        } else if octets[0] == 10 {
            score += 150;
        } else if octets[0] == 172 && (16..=31).contains(&octets[1]) {
            score += 100;
        } else if is_cgnat_ip(ad.ip) {
            score += 40;
        }
        if ad.is_wifi_or_eth {
            score += 50;
        }

        let clean_name = if ad.name.trim().is_empty() {
            ad.description.trim()
        } else {
            ad.name.trim()
        };
        let label = if virtual_flag {
            format!("{} · {}（虚拟）", ad.ip, clean_name)
        } else if !clean_name.is_empty() {
            format!("{} · {}", ad.ip, clean_name)
        } else {
            ad.ip.to_string()
        };

        scored.push((
            score,
            LanAddressOption {
                ip: ad.ip.to_string(),
                label,
                is_virtual: virtual_flag,
            },
        ));
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.ip.cmp(&b.1.ip)));

    let mut unique: Vec<LanAddressOption> = Vec::new();
    for (_, opt) in scored {
        if !unique.iter().any(|existing| existing.ip == opt.ip) {
            unique.push(opt);
        }
    }
    unique
}

fn pick_host_ip(candidates: &[LanAddressOption], preferred: Option<&str>) -> String {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if candidates.iter().any(|c| c.ip == pref) {
            return pref.to_string();
        }
    }
    if let Some(first_physical) = candidates.iter().find(|c| !c.is_virtual) {
        return first_physical.ip.clone();
    }
    if let Some(first_any) = candidates.first() {
        return first_any.ip.clone();
    }
    detect_lan_ipv4_fallback()
        .unwrap_or(Ipv4Addr::LOCALHOST)
        .to_string()
}

/// 枚举本机可用的局域网 IPv4 地址，跨 Windows / Android / iOS 自动过滤代理 TUN、蜂窝与回环网段。
pub fn enumerate_lan_ipv4_candidates() -> Vec<LanAddressOption> {
    #[cfg(windows)]
    {
        let raw = enumerate_windows_adapters();
        let ranked = rank_lan_candidates(&raw);
        if !ranked.is_empty() {
            return ranked;
        }
    }
    #[cfg(unix)]
    {
        let raw = enumerate_unix_adapters();
        let ranked = rank_lan_candidates(&raw);
        if !ranked.is_empty() {
            return ranked;
        }
    }
    if let Some(ip) = detect_lan_ipv4_fallback() {
        return vec![LanAddressOption {
            ip: ip.to_string(),
            label: ip.to_string(),
            is_virtual: false,
        }];
    }
    Vec::new()
}

#[cfg(windows)]
fn enumerate_windows_adapters() -> Vec<RawAdapterAddr> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IF_TYPE_ETHERNET_CSMACD,
        IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let mut out = Vec::new();
    let mut buf_len: u32 = 16 * 1024;
    let mut buf: Vec<u8> = vec![0u8; buf_len as usize];

    unsafe {
        let mut ret = GetAdaptersAddresses(
            AF_INET.0 as u32,
            GAA_FLAG_INCLUDE_GATEWAYS,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(buf_len as usize, 0);
            ret = GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_INCLUDE_GATEWAYS,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            );
        }
        if ret != NO_ERROR.0 {
            return out;
        }

        let mut cursor = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !cursor.is_null() {
            let adapter = &*cursor;
            let oper_up = adapter.OperStatus == IfOperStatusUp;
            let is_wifi_or_eth = adapter.IfType == IF_TYPE_ETHERNET_CSMACD
                || adapter.IfType == IF_TYPE_IEEE80211;
            let has_gateway = !adapter.FirstGatewayAddress.is_null();
            let name = if !adapter.FriendlyName.is_null() {
                adapter.FriendlyName.to_string().unwrap_or_default()
            } else {
                String::new()
            };
            let description = if !adapter.Description.is_null() {
                adapter.Description.to_string().unwrap_or_default()
            } else {
                String::new()
            };

            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let u = &*unicast;
                let sa = u.Address.lpSockaddr;
                if !sa.is_null() && (*sa).sa_family == AF_INET {
                    let sin = &*(sa as *const SOCKADDR_IN);
                    let b = sin.sin_addr.S_un.S_un_b;
                    let ip = Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4);
                    out.push(RawAdapterAddr {
                        ip,
                        name: name.clone(),
                        description: description.clone(),
                        is_wifi_or_eth,
                        has_gateway,
                        oper_up,
                    });
                }
                unicast = u.Next;
            }
            cursor = adapter.Next;
        }
    }
    out
}

#[cfg(unix)]
fn enumerate_unix_adapters() -> Vec<RawAdapterAddr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if let IpAddr::V4(ip) = iface.ip() {
            let lower = iface.name.to_lowercase();
            let is_wifi_or_eth = lower.starts_with("wlan")
                || lower.starts_with("wl")
                || lower.starts_with("en")
                || lower.starts_with("eth");
            let friendly = if lower.starts_with("wlan") || lower == "en0" {
                format!("Wi-Fi ({})", iface.name)
            } else {
                iface.name.clone()
            };
            let oper_up = !iface.is_loopback();
            out.push(RawAdapterAddr {
                ip,
                name: friendly,
                description: iface.name,
                is_wifi_or_eth,
                has_gateway: is_wifi_or_eth && is_rfc1918_private(ip),
                oper_up,
            });
        }
    }
    out
}

fn detect_lan_ipv4_fallback() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip)
            if !ip.is_loopback()
                && !ip.is_link_local()
                && !is_benchmark_or_tun_ip(ip)
                && is_rfc1918_private(ip) =>
        {
            Some(ip)
        }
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

#[allow(clippy::too_many_arguments)]
async fn handle_connection(
    mut stream: TcpStream,
    mut state_rx: JsonBroadcastRx,
    action_tx: mpsc::UnboundedSender<CompanionAction>,
    expected_token: String,
    status: Arc<Mutex<CompanionStatus>>,
    platform: String,
    on_clients_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    diag_provider: Arc<Mutex<Option<DiagProvider>>>,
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
            let manifest = r##"{"name":"OKayLyric 同步歌词","short_name":"OKayLyric","start_url":"/","display":"standalone","background_color":"#1c1020","theme_color":"#1c1020"}"##;
            write_http_response(
                &mut stream,
                "200 OK",
                "application/manifest+json; charset=utf-8",
                manifest.as_bytes(),
            )
            .await
        }
        ("GET", "/api/info") => {
            let (device_id, device_name, port) = {
                let st = status.lock().unwrap();
                (st.device_id.clone(), st.device_name.clone(), st.port)
            };
            let info_json = serde_json::json!({
                "app": "OKayLyric",
                "deviceId": device_id,
                "deviceName": device_name,
                "platform": platform,
                "port": port,
            })
            .to_string();
            write_http_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                info_json.as_bytes(),
            )
            .await
        }
        ("GET", "/api/diag") => {
            let q_token = extract_query_param(query, "token").unwrap_or_default();
            let header_token = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-pairing-token"))
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            let provided = if !header_token.is_empty() {
                header_token
            } else {
                q_token
            };
            if expected_token.is_empty() || provided != expected_token {
                return write_http_response(
                    &mut stream,
                    "403 Forbidden",
                    "application/json; charset=utf-8",
                    br#"{"ok":false,"error":"unauthorized"}"#,
                )
                .await;
            }
            let payload = diag_provider
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .map(|f| f())
                .unwrap_or_else(|| r#"{"ok":true,"logs":[]}"#.to_string());
            write_http_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                payload.as_bytes(),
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
            if !initial.is_empty()
                && !matches!(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        stream.write_all(format!("data: {initial}\n\n").as_bytes()),
                    )
                    .await,
                    Ok(Ok(()))
                )
            {
                return Ok(());
            }

            // 每 5 秒发送轻量 SSE 心跳并附带 5 秒写入超时，及时感知半开死连接并配合接收端超时重连
            let mut ping = tokio::time::interval(Duration::from_secs(5));
            ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = ping.tick() => {
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            stream.write_all(b": ping\n\n"),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            _ => break,
                        }
                    }
                    changed = state_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let payload = state_rx.borrow_and_update().clone();
                        if !payload.is_empty() {
                            match tokio::time::timeout(
                                Duration::from_secs(5),
                                stream.write_all(format!("data: {payload}\n\n").as_bytes()),
                            )
                            .await
                            {
                                Ok(Ok(())) => {}
                                _ => break,
                            }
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
    fn peer_discovery_starts_safely_outside_tokio_runtime() {
        let discovery = PeerDiscovery::start("sync-thread-device".to_string(), None);
        assert!(discovery.list().is_empty());
    }

    #[test]
    fn parses_http_request_query_and_renders_qr_svg() {
        let raw = "POST /api/action?token=482916 HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pairing-Token: 482916\r\n\r\n{\"action\":\"retry\"}";
        let (method, target, headers, body) = parse_http_request(raw);
        assert_eq!(method, "POST");
        assert_eq!(target, "/api/action?token=482916");
        assert_eq!(headers.len(), 2);
        assert_eq!(body, "{\"action\":\"retry\"}");
        assert_eq!(
            extract_query_param("a=1&token=482916", "token").as_deref(),
            Some("482916")
        );

        let code = generate_pairing_code();
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));

        let svg_out = render_qr_svg("http://192.168.1.10:18765/?token=482916").unwrap();
        assert!(svg_out.contains("<svg") && svg_out.contains("</svg>"));
    }

    #[tokio::test]
    async fn companion_server_streams_sse_and_enforces_token_on_actions() {
        let (tx, rx) = watch::channel(r#"{"state":"synced","track":{"title":"晴天"}}"#.to_string());
        let (act_tx, mut act_rx) = mpsc::unbounded_channel();
        let mut srv = CompanionServer::new("dev-a".to_string(), "windows".to_string());
        let info = srv
            .start(29876, None, "测试电脑".to_string(), rx, act_tx, None)
            .await
            .unwrap();
        assert!(info.running);
        assert_eq!(info.token.len(), 6);
        assert!(info.qr_svg.contains("<svg"));

        // 1. 根路径与设备信息接口正常返回
        let mut s_index = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s_index
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = vec![0u8; 4096];
        let n = s_index.read(&mut resp).await.unwrap();
        let head = String::from_utf8_lossy(&resp[..n]);
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        assert!(head.contains("OKayLyric 同步歌词"));

        // 2. 错误配对码访问事件流返回 403
        let mut s_bad = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s_bad
            .write_all(b"GET /events?token=000000 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let n_bad = s_bad.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n_bad]).starts_with("HTTP/1.1 403"));

        // 3. 正确配对码建立 SSE 并接收推送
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

        // 4. 动作下发与口令校验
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
        let ok_body = format!(
            r#"{{"action":"adjustOffset","deltaMs":100,"token":"{}"}}"#,
            info.token
        );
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

        // 5. 诊断日志端点校验口令并返回完整 JSON
        srv.set_diag_provider(Arc::new(|| r#"{"platform":"windows","ok":true}"#.to_string()));
        let mut s_diag_bad = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s_diag_bad
            .write_all(b"GET /api/diag?token=000000 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let n_db = s_diag_bad.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n_db]).starts_with("HTTP/1.1 403"));

        let mut s_diag_ok = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let req_diag = format!(
            "GET /api/diag?token={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
            info.token
        );
        s_diag_ok.write_all(req_diag.as_bytes()).await.unwrap();
        let n_do = s_diag_ok.read(&mut resp).await.unwrap();
        let diag_text = String::from_utf8_lossy(&resp[..n_do]);
        assert!(diag_text.starts_with("HTTP/1.1 200 OK"));
        assert!(diag_text.contains(r#""platform":"windows""#));

        drop(tx);
        srv.stop();
    }

    #[test]
    fn filters_windows_android_and_ios_virtual_adapters_and_self_beacon() {
        // Windows 场景：跳过代理 TUN、Hyper-V、Tailscale、断开的 WLAN，选中物理以太网
        let win_adapters = vec![
            RawAdapterAddr {
                ip: Ipv4Addr::new(198, 18, 0, 1),
                name: "Meta".to_string(),
                description: "Meta Tunnel".to_string(),
                is_wifi_or_eth: false,
                has_gateway: true,
                oper_up: true,
            },
            RawAdapterAddr {
                ip: Ipv4Addr::new(172, 26, 208, 1),
                name: "vEthernet (WSL)".to_string(),
                description: "Hyper-V Virtual Ethernet Adapter".to_string(),
                is_wifi_or_eth: true,
                has_gateway: false,
                oper_up: true,
            },
            RawAdapterAddr {
                ip: Ipv4Addr::new(100, 64, 0, 10),
                name: "Tailscale".to_string(),
                description: "Tailscale Tunnel".to_string(),
                is_wifi_or_eth: false,
                has_gateway: false,
                oper_up: true,
            },
            RawAdapterAddr {
                ip: Ipv4Addr::new(192, 168, 1, 28),
                name: "以太网".to_string(),
                description: "Realtek PCIe 2.5GbE Family Controller".to_string(),
                is_wifi_or_eth: true,
                has_gateway: true,
                oper_up: true,
            },
        ];
        let win_ranked = rank_lan_candidates(&win_adapters);
        assert!(!win_ranked.iter().any(|c| c.ip == "198.18.0.1"));
        assert_eq!(win_ranked[0].ip, "192.168.1.28");

        // Android / iOS 场景：跳过蜂窝 rmnet/pdp_ip 与代理 tun0/utun3，选中 wlan0 / en0
        let mobile_adapters = vec![
            RawAdapterAddr {
                ip: Ipv4Addr::new(198, 18, 0, 2),
                name: "utun3".to_string(),
                description: "utun3".to_string(),
                is_wifi_or_eth: false,
                has_gateway: false,
                oper_up: true,
            },
            RawAdapterAddr {
                ip: Ipv4Addr::new(10, 88, 12, 5),
                name: "rmnet_data0".to_string(),
                description: "rmnet_data0".to_string(),
                is_wifi_or_eth: false,
                has_gateway: false,
                oper_up: true,
            },
            RawAdapterAddr {
                ip: Ipv4Addr::new(192, 168, 1, 66),
                name: "Wi-Fi (wlan0)".to_string(),
                description: "wlan0".to_string(),
                is_wifi_or_eth: true,
                has_gateway: true,
                oper_up: true,
            },
        ];
        let mobile_ranked = rank_lan_candidates(&mobile_adapters);
        assert_eq!(mobile_ranked[0].ip, "192.168.1.66");
        assert!(!mobile_ranked[0].is_virtual);

        // 发现广播应过滤本机自身包并接收其他设备包
        let own_pkt = DiscoveryBeaconPacket {
            magic: DISCOVERY_MAGIC.to_string(),
            device_id: "self-1".to_string(),
            device_name: "本机".to_string(),
            platform: "android".to_string(),
            host: "192.168.1.66".to_string(),
            port: 18765,
            track_title: "晴天".to_string(),
            track_artist: "周杰伦".to_string(),
        };
        assert!(accept_beacon_packet(own_pkt.clone(), IpAddr::V4(Ipv4Addr::LOCALHOST), "self-1").is_none());
        let peer = accept_beacon_packet(own_pkt, IpAddr::V4(Ipv4Addr::LOCALHOST), "other-2").unwrap();
        assert_eq!(peer.host, "192.168.1.66");
        assert_eq!(peer.track_title, "晴天");

        // 本机实测探测不应命中 198.18.0.0/15
        let live = enumerate_lan_ipv4_candidates();
        assert!(!live
            .iter()
            .any(|c| c.ip.starts_with("198.18.") || c.ip.starts_with("198.19.")));
    }
}
