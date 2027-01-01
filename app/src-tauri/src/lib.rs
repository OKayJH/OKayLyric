//! OKayLyric 跨端应用壳：连接音频采集、同步状态机、多源歌词、三端局域网双向共享与原生悬浮窗/托盘。

#[cfg(desktop)]
mod autostart;
mod companion;
mod logging;
mod palette;
mod peer_client;
mod relay;
mod settings;
mod updater;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use audio_capture::{AudioDeviceInfo, AudioInputKind, AudioSource, NoAudio};
use companion::{
    default_device_name, CompanionAction, CompanionServer, CompanionStatus, DiscoveredPeer,
    PeerDiscovery,
};
use lyrics_provider::{HistoryItem, LocalStore, MultiSourceLyricsService};
use peer_client::{
    parse_peer_target, PeerClient, RemoteFrame, RemoteSyncStatus, SharedStatePayload,
};
use recognizer::{NeteaseRecognizer, RecognizerChain, ShazamRecognizer};
use relay::{RelayHost, RelayStatus};
use serde::Serialize;
use settings::{AppPaths, AppSettings, LayoutMode, ShortcutSettings, ThemeMode};
use sync_engine::{
    CaptureMode, EngineCommand, EngineConfig, EngineSnapshot, EngineState, SyncEngine,
};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_mobile_bridge::{MobileBridgeExt, MobilePermissions};
use tokio::sync::{mpsc, watch};
use updater::{UpdateManager, UpdateStatus};

#[cfg(desktop)]
use std::collections::HashMap;
#[cfg(desktop)]
use audio_capture::{enumerate_devices, watch_media_session, AudioCaptureHandle};
#[cfg(desktop)]
use settings::WindowBounds;
#[cfg(desktop)]
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
#[cfg(desktop)]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
#[cfg(desktop)]
use tauri::window::{Effect, EffectsBuilder};
#[cfg(desktop)]
use tauri::{LogicalSize, PhysicalPosition, PhysicalSize, WebviewWindow};
#[cfg(desktop)]
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

#[cfg(mobile)]
use audio_capture::ExternalAudioHandle;
#[cfg(mobile)]
use tauri_plugin_mobile_bridge::{MobileAuxEvent, OverlayLyricPayload};

#[cfg(desktop)]
const MULTI_DEFAULT_SIZE: (f64, f64) = (440.0, 620.0);
#[cfg(desktop)]
const COMPACT_DEFAULT_SIZE: (f64, f64) = (480.0, 134.0);
#[cfg(desktop)]
const SINGLE_DEFAULT_SIZE: (f64, f64) = (480.0, 86.0);
#[cfg(desktop)]
const MODAL_EXPANDED_SIZE: (f64, f64) = (440.0, 560.0);

#[cfg(desktop)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortcutAction {
    ToggleWindow,
    TogglePause,
    ToggleClickThrough,
    OffsetMinus,
    OffsetPlus,
}

struct AppState {
    cmd: mpsc::Sender<EngineCommand>,
    #[cfg(desktop)]
    capture: Mutex<Option<AudioCaptureHandle>>,
    #[cfg(mobile)]
    external_audio: ExternalAudioHandle,
    settings: Mutex<AppSettings>,
    paths: AppPaths,
    store: Arc<LocalStore>,
    latest: watch::Receiver<EngineSnapshot>,
    palette: Mutex<Option<palette::CoverPalette>>,
    devices: Mutex<Vec<AudioDeviceInfo>>,
    #[cfg(desktop)]
    shortcut_map: Mutex<HashMap<u32, ShortcutAction>>,
    #[cfg(desktop)]
    modal_expanded: Mutex<bool>,
    toast_text: Mutex<Option<String>>,
    companion_srv: tokio::sync::Mutex<CompanionServer>,
    companion_status: Arc<Mutex<CompanionStatus>>,
    companion_track_summary: Arc<Mutex<(String, String)>>,
    companion_tx: watch::Sender<String>,
    companion_action_tx: mpsc::UnboundedSender<CompanionAction>,
    relay_host: tokio::sync::Mutex<RelayHost>,
    relay_status: Arc<Mutex<RelayStatus>>,
    peer_discovery: PeerDiscovery,
    peer_client: tokio::sync::Mutex<PeerClient>,
    remote_status: Arc<Mutex<RemoteSyncStatus>>,
    remote_latest: Arc<Mutex<Option<RemoteFrame>>>,
    mobile_permissions: Mutex<MobilePermissions>,
    #[cfg(mobile)]
    live_started: tokio::sync::Notify,
    diag_client: Mutex<String>,
    diag_native: Mutex<String>,
    updater: Arc<UpdateManager>,
}

#[cfg(desktop)]
struct SmtcWatchHolder(#[allow(dead_code)] Mutex<Option<std::sync::mpsc::Sender<()>>>);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UiState {
    #[serde(flatten)]
    snap: EngineSnapshot,
    settings: AppSettings,
    palette: Option<palette::CoverPalette>,
    devices: Vec<AudioDeviceInfo>,
    toast: Option<String>,
    app_version: &'static str,
    platform_kind: &'static str,
    device_name: String,
    companion: CompanionStatus,
    relay: RelayStatus,
    remote_sync: RemoteSyncStatus,
    discovered_peers: Vec<DiscoveredPeer>,
    mobile_permissions: MobilePermissions,
    update: UpdateStatus,
}

fn current_platform_kind() -> &'static str {
    #[cfg(target_os = "android")]
    {
        "android"
    }
    #[cfg(target_os = "ios")]
    {
        "ios"
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        "windows"
    }
}

#[cfg(mobile)]
fn mode_wire_name(mode: CaptureMode) -> &'static str {
    match mode {
        CaptureMode::Auto => "auto",
        CaptureMode::SystemLoopback => "system-loopback",
        CaptureMode::Microphone => "microphone",
    }
}

fn resolved_device_name(settings: &AppSettings) -> String {
    settings
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_device_name(current_platform_kind()))
}

fn empty_remote_snapshot(peer_name: &str, notice: Option<String>) -> EngineSnapshot {
    EngineSnapshot {
        state: EngineState::Idle,
        mode: CaptureMode::Auto,
        monitoring_paused: false,
        playback_paused: false,
        track: None,
        lyrics: None,
        lyrics_loading: false,
        position_secs: None,
        rate: 0.0,
        level: 0.0,
        manual_offset_ms: 0,
        output_latency_ms: 0,
        active_device_id: "remote-peer".to_string(),
        active_device_name: format!("同步自 {peer_name}"),
        is_bluetooth: false,
        last_rtt_ms: None,
        not_found_hint: false,
        notice,
        content_rev: 0,
    }
}

impl AppState {
    fn is_remote_active(&self) -> bool {
        self.remote_status.lock().unwrap().active
    }

    fn effective_snapshot_and_palette(&self) -> (EngineSnapshot, Option<palette::CoverPalette>) {
        let remote_st = self.remote_status.lock().unwrap().clone();
        if remote_st.active {
            if let Some(frame) = self.remote_latest.lock().unwrap().as_ref() {
                let mut snap = frame.payload.snap.clone();
                if let Some(base_pos) = snap.position_secs {
                    let advanced = base_pos + snap.rate * frame.received_at.elapsed().as_secs_f64();
                    snap.position_secs = Some(advanced.max(0.0));
                }
                let src_name = if !frame.payload.device_name.trim().is_empty() {
                    frame.payload.device_name.as_str()
                } else {
                    remote_st.peer_name.as_str()
                };
                snap.active_device_name = format!("同步自 {src_name}");
                if !remote_st.connected {
                    snap.notice = remote_st.error.clone();
                }
                return (snap, frame.payload.palette.clone());
            }
            return (
                empty_remote_snapshot(&remote_st.peer_name, remote_st.error),
                None,
            );
        }
        (
            self.latest.borrow().clone(),
            self.palette.lock().unwrap().clone(),
        )
    }

    fn ui_state(&self) -> UiState {
        let settings = self.settings.lock().unwrap().clone();
        let (snap, palette) = self.effective_snapshot_and_palette();
        let devices = self.devices.lock().unwrap().clone();
        let toast = self.toast_text.lock().unwrap().clone();
        let mobile_permissions = self.mobile_permissions.lock().unwrap().clone();
        let companion = self.companion_status.lock().unwrap().clone();
        let relay = self.relay_status.lock().unwrap().clone();
        let remote_sync = self.remote_status.lock().unwrap().clone();
        let discovered_peers = self.peer_discovery.list();
        let device_name = resolved_device_name(&settings);
        let update = self.updater.status();
        UiState {
            snap,
            settings,
            palette,
            devices,
            toast,
            app_version: env!("CARGO_PKG_VERSION"),
            platform_kind: current_platform_kind(),
            device_name,
            companion,
            relay,
            remote_sync,
            discovered_peers,
            mobile_permissions,
            update,
        }
    }

    fn save_settings(&self) {
        let s = self.settings.lock().unwrap().clone();
        if let Err(err) = s.save(&self.paths.settings_file) {
            log::warn!("保存应用配置失败: {err}");
        }
    }

    fn build_diagnostic_json(&self) -> String {
        let (snap, _) = self.effective_snapshot_and_palette();
        let settings = self.settings.lock().unwrap().clone();
        let perms = self.mobile_permissions.lock().unwrap().clone();
        let client_diag = self.diag_client.lock().unwrap().clone();
        let native_diag = self.diag_native.lock().unwrap().clone();
        let device_name = resolved_device_name(&settings);
        let (logs, log_source) = logging::diagnostic_logs(&self.paths.log_file);

        let report = serde_json::json!({
            "appVersion": env!("CARGO_PKG_VERSION"),
            "platform": current_platform_kind(),
            "deviceName": device_name,
            "state": snap.state,
            "mode": snap.mode,
            "monitoringPaused": snap.monitoring_paused,
            "playbackPaused": snap.playback_paused,
            "track": snap.track.as_ref().map(|t| format!("{} - {}", t.title, t.artist)),
            "positionSecs": snap.position_secs,
            "rate": snap.rate,
            "level": snap.level,
            "lastRttMs": snap.last_rtt_ms,
            "activeDevice": snap.active_device_name,
            "notice": snap.notice,
            "settings": {
                "audioMode": settings.audio_mode,
                "layout": settings.layout,
                "theme": settings.theme,
                "opacity": settings.opacity,
                "mobileOverlayEnabled": settings.mobile_overlay_enabled,
                "liveActivityEnabled": settings.live_activity_enabled,
                "clickThrough": settings.click_through,
                "holdLyrics": settings.hold_lyrics_until_next_track,
            },
            "permissions": perms,
            "nativeLayout": native_diag,
            "clientLayout": client_diag,
            "logSource": log_source,
            "logLineCount": logs.len(),
            "lyricsSource": snap.lyrics.as_ref().map(|l| l.source.as_str()),
            "syncedLines": snap.lyrics.as_ref().map_or(0, |l| l.synced.len()),
            "hasWordTiming": snap.lyrics.as_ref().is_some_and(|l| l.has_word_timing),
            "logs": logs,
        });
        serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string())
    }
}

/// 导出运行日志前脱敏地址中的配对口令与跨网段共享码，避免复制分享时泄露有效凭据。
fn redact_sensitive_query(line: &str) -> String {
    let mut out = line.to_string();
    for key in ["token=", "code=", "accesskey="] {
        let mut cursor = 0usize;
        while let Some(pos) = out[cursor..].find(key) {
            let val_start = cursor + pos + key.len();
            let val_len = out[val_start..]
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .unwrap_or(out.len() - val_start);
            if val_len > 0 {
                out.replace_range(val_start..val_start + val_len, "***");
                cursor = val_start + 3;
            } else {
                cursor = val_start;
            }
        }
    }
    out
}

#[cfg(desktop)]
fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

fn push_state(app: &AppHandle, state: &AppState) {
    let ui = state.ui_state();
    // 仅在处于本机独立识曲模式时对外广播本机状态，避免循环转发远程同步流
    if !ui.remote_sync.active {
        let track_pair = ui
            .snap
            .track
            .as_ref()
            .map(|t| (t.title.clone(), t.artist.clone()))
            .unwrap_or_default();
        *state.companion_track_summary.lock().unwrap() = track_pair;

        let payload = SharedStatePayload {
            snap: ui.snap.clone(),
            palette: ui.palette.clone(),
            device_name: ui.device_name.clone(),
            platform_kind: ui.platform_kind.to_string(),
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = state.companion_tx.send(json);
        }
    }
    let _ = app.emit("okaylyric://state", ui);
}

fn make_state_notifier(app: &AppHandle, state: &Arc<AppState>) -> Arc<dyn Fn() + Send + Sync> {
    let app_cb = app.clone();
    let st_cb = state.clone();
    Arc::new(move || {
        push_state(&app_cb, &st_cb);
    })
}

#[cfg(any(desktop, target_os = "ios"))]
fn show_brief_toast(app: &AppHandle, state: &Arc<AppState>, text: impl Into<String>) {
    *state.toast_text.lock().unwrap() = Some(text.into());
    push_state(app, state);
    let app_clone = app.clone();
    let st_clone = state.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(2200)).await;
        *st_clone.toast_text.lock().unwrap() = None;
        push_state(&app_clone, &st_clone);
    });
}

#[cfg(desktop)]
fn input_kind_for(mode: CaptureMode) -> AudioInputKind {
    match mode {
        CaptureMode::Auto | CaptureMode::SystemLoopback => AudioInputKind::SystemLoopback,
        CaptureMode::Microphone => AudioInputKind::Microphone,
    }
}

#[cfg(desktop)]
fn selected_device_for(settings: &AppSettings) -> Option<String> {
    match settings.audio_mode {
        CaptureMode::Auto | CaptureMode::SystemLoopback => settings.playback_device_id.clone(),
        CaptureMode::Microphone => settings.microphone_device_id.clone(),
    }
}

#[cfg(desktop)]
fn start_audio_capture(
    app: &AppHandle,
    state: Option<Arc<AppState>>,
    mode: CaptureMode,
    device_id: Option<String>,
    paused: bool,
) -> (Option<AudioCaptureHandle>, Arc<dyn AudioSource>) {
    if paused {
        return (None, Arc::new(NoAudio));
    }
    let app_cb = app.clone();
    let cb = state.map(|st| {
        Arc::new(move |devs: Vec<AudioDeviceInfo>| {
            *st.devices.lock().unwrap() = devs;
            let _ = rebuild_tray_menu(&app_cb, &st);
            push_state(&app_cb, &st);
        }) as audio_capture::DeviceChangeCallback
    });

    match AudioCaptureHandle::start(input_kind_for(mode), device_id, cb) {
        Ok(handle) => {
            let src = handle.source();
            (Some(handle), src)
        }
        Err(err) => {
            log::error!("启动音频采集失败: {err}");
            let ring = audio_capture::RingBuffer::new(2.0);
            ring.set_error(err);
            (None, Arc::new(ring))
        }
    }
}

#[cfg(desktop)]
async fn restart_capture(
    app: &AppHandle,
    state: Arc<AppState>,
    paused: bool,
    preserve_track: bool,
) -> Result<(), String> {
    let (mode, device_id) = {
        let s = state.settings.lock().unwrap();
        (s.audio_mode, selected_device_for(&s))
    };

    // 先停止旧采集流，防止设备句柄冲突
    drop(state.capture.lock().unwrap().take());

    let app_clone = app.clone();
    let st_clone = state.clone();
    let (cap, source) = tauri::async_runtime::spawn_blocking(move || {
        start_audio_capture(&app_clone, Some(st_clone), mode, device_id, paused)
    })
    .await
    .map_err(|e| e.to_string())?;

    *state.capture.lock().unwrap() = cap;
    state
        .cmd
        .send(EngineCommand::SetCapture {
            mode,
            source,
            preserve_track,
        })
        .await
        .map_err(|e| e.to_string())?;
    let _ = rebuild_tray_menu(app, &state);
    push_state(app, &state);
    Ok(())
}

#[cfg(mobile)]
async fn restart_capture(
    app: &AppHandle,
    state: Arc<AppState>,
    paused: bool,
    preserve_track: bool,
) -> Result<(), String> {
    let mode = state.settings.lock().unwrap().audio_mode;
    let source: Arc<dyn AudioSource> = if paused {
        let _ = app.mobile_bridge().stop_capture().await;
        Arc::new(NoAudio)
    } else {
        if let Err(err) = app.mobile_bridge().start_capture(mode_wire_name(mode)).await {
            log::warn!("启动移动端音频采集失败: {err}");
            state.external_audio.set_error(err);
        }
        state.external_audio.source()
    };

    state
        .cmd
        .send(EngineCommand::SetCapture {
            mode,
            source,
            preserve_track,
        })
        .await
        .map_err(|e| e.to_string())?;
    push_state(app, &state);
    Ok(())
}

async fn apply_companion_enabled(
    app: &AppHandle,
    state: &Arc<AppState>,
    enabled: bool,
) -> Result<CompanionStatus, String> {
    if enabled && state.is_remote_active() {
        // 开启本机共享前自动断开远程同步并恢复本机独立识曲
        let _ = disconnect_remote_internal(app, state).await;
    }
    if enabled && state.relay_status.lock().unwrap().running {
        let mut relay = state.relay_host.lock().await;
        relay.stop();
        state.settings.lock().unwrap().relay_enabled = false;
    }

    let (port, preferred_host, dev_name) = {
        let mut s = state.settings.lock().unwrap();
        s.companion_enabled = enabled;
        (
            s.companion_port,
            s.companion_host.clone(),
            resolved_device_name(&s),
        )
    };
    state.save_settings();

    let status = if enabled {
        let app_cb = app.clone();
        let st_cb = state.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            push_state(&app_cb, &st_cb);
        });
        let mut srv = state.companion_srv.lock().await;
        srv.start(
            port,
            preferred_host.as_deref(),
            dev_name,
            state.companion_tx.subscribe(),
            state.companion_action_tx.clone(),
            Some(notify),
        )
        .await?
    } else {
        let mut srv = state.companion_srv.lock().await;
        srv.stop();
        srv.status()
    };

    push_state(app, state);
    Ok(status)
}

async fn apply_relay_enabled(
    app: &AppHandle,
    state: &Arc<AppState>,
    enabled: bool,
) -> Result<RelayStatus, String> {
    if enabled && state.is_remote_active() {
        let _ = disconnect_remote_internal(app, state).await;
    }
    if enabled && state.companion_status.lock().unwrap().running {
        let mut srv = state.companion_srv.lock().await;
        srv.stop();
        state.settings.lock().unwrap().companion_enabled = false;
    }

    let dev_name = {
        let mut s = state.settings.lock().unwrap();
        s.relay_enabled = enabled;
        resolved_device_name(&s)
    };
    state.save_settings();

    let status = if enabled {
        let app_cb = app.clone();
        let st_cb = state.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            push_state(&app_cb, &st_cb);
        });
        let mut relay = state.relay_host.lock().await;
        match relay
            .start(
                dev_name,
                current_platform_kind().to_string(),
                state.companion_tx.subscribe(),
                state.companion_action_tx.clone(),
                Some(notify),
            )
            .await
        {
            Ok(st) => st,
            Err(err) => {
                state.settings.lock().unwrap().relay_enabled = false;
                state.save_settings();
                push_state(app, state);
                return Err(err);
            }
        }
    } else {
        let mut relay = state.relay_host.lock().await;
        relay.stop();
        relay.status()
    };

    push_state(app, state);
    Ok(status)
}

async fn disconnect_remote_internal(
    app: &AppHandle,
    state: &Arc<AppState>,
) -> Result<RemoteSyncStatus, String> {
    let status = {
        let mut client = state.peer_client.lock().await;
        client.disconnect();
        client.status()
    };
    let _ = restart_capture(app, state.clone(), false, false).await;
    let _ = state
        .cmd
        .send(EngineCommand::SetMonitoringPaused(false))
        .await;
    push_state(app, state);
    Ok(status)
}

#[cfg(desktop)]
fn default_size_for(layout: LayoutMode) -> (f64, f64) {
    match layout {
        LayoutMode::Multi => MULTI_DEFAULT_SIZE,
        LayoutMode::Compact => COMPACT_DEFAULT_SIZE,
        LayoutMode::Single => SINGLE_DEFAULT_SIZE,
    }
}

#[cfg(desktop)]
fn min_size_for(layout: LayoutMode) -> (f64, f64) {
    match layout {
        LayoutMode::Multi => (320.0, 340.0),
        LayoutMode::Compact => (300.0, 96.0),
        LayoutMode::Single => (280.0, 68.0),
    }
}

#[cfg(desktop)]
fn is_bounds_visible_on_any_monitor(w: &WebviewWindow, bounds: &WindowBounds) -> bool {
    let Ok(monitors) = w.available_monitors() else {
        return false;
    };
    let cx = bounds.x + (bounds.width as i32) / 2;
    let cy = bounds.y + (bounds.height as i32) / 2;
    monitors.iter().any(|m| {
        let pos = m.position();
        let size = m.size();
        cx >= pos.x
            && cx <= pos.x + size.width as i32
            && cy >= pos.y
            && cy <= pos.y + size.height as i32
    })
}

#[cfg(desktop)]
fn apply_layout_geometry(w: &WebviewWindow, settings: &AppSettings, layout: LayoutMode) {
    let (min_w, min_h) = min_size_for(layout);
    let _ = w.set_min_size(Some(LogicalSize::new(min_w, min_h)));
    if let Some(saved) = settings.bounds_for(layout) {
        if is_bounds_visible_on_any_monitor(w, saved) {
            let _ = w.set_size(PhysicalSize::new(saved.width, saved.height));
            let _ = w.set_position(PhysicalPosition::new(saved.x, saved.y));
            return;
        }
    }
    let (dw, dh) = default_size_for(layout);
    let _ = w.set_size(LogicalSize::new(dw, dh));
}

#[cfg(desktop)]
fn apply_click_through(app: &AppHandle, state: &Arc<AppState>, locked: bool) -> Result<(), String> {
    if let Some(w) = main_window(app) {
        w.set_ignore_cursor_events(locked)
            .map_err(|e| format!("设置鼠标穿透失败: {e}"))?;
    }
    let unlock_key = {
        let mut s = state.settings.lock().unwrap();
        s.click_through = locked;
        s.shortcuts.toggle_click_through.clone()
    };
    state.save_settings();
    let _ = rebuild_tray_menu(app, state);
    if locked {
        show_brief_toast(app, state, format!("已锁定穿透 · {unlock_key} 解锁"));
    } else {
        show_brief_toast(app, state, "已解除鼠标穿透");
    }
    Ok(())
}

#[cfg(desktop)]
fn apply_desktop_backdrop(app: &AppHandle, state: &AppState) {
    let Some(w) = main_window(app) else {
        return;
    };
    let modal_open = *state.modal_expanded.lock().unwrap();
    let (opacity, theme) = {
        let s = state.settings.lock().unwrap();
        (s.opacity, s.theme)
    };
    // 纯透明模式或极简主题（弹窗关闭时）须撤销 Windows Mica 与窗口阴影，否则背景仍会残留不透明底板
    let pure_transparent = !modal_open && (opacity <= 0.01 || theme == ThemeMode::Minimal);
    let _ = w.set_theme(Some(if theme == ThemeMode::FrostLight {
        tauri::Theme::Light
    } else {
        tauri::Theme::Dark
    }));
    if pure_transparent {
        let _ = w.set_effects(None);
        let _ = w.set_shadow(false);
    } else {
        let _ = w.set_effects(EffectsBuilder::new().effect(Effect::Mica).build());
        let _ = w.set_shadow(true);
    }
}

#[cfg(desktop)]
fn apply_always_on_top(app: &AppHandle, state: &AppState, pinned: bool) -> Result<(), String> {
    if let Some(w) = main_window(app) {
        w.set_always_on_top(pinned).map_err(|e| e.to_string())?;
    }
    state.settings.lock().unwrap().always_on_top = pinned;
    state.save_settings();
    let _ = rebuild_tray_menu(app, state);
    push_state(app, state);
    Ok(())
}

fn apply_layout(app: &AppHandle, state: &AppState, layout: LayoutMode) -> Result<(), String> {
    #[allow(unused_variables)]
    let snapshot_settings = {
        let mut s = state.settings.lock().unwrap();
        s.layout = layout;
        s.clone()
    };
    state.save_settings();
    #[cfg(desktop)]
    {
        if let Some(w) = main_window(app) {
            if !*state.modal_expanded.lock().unwrap() {
                apply_layout_geometry(&w, &snapshot_settings, layout);
            }
        }
        let _ = rebuild_tray_menu(app, state);
    }
    push_state(app, state);
    Ok(())
}

#[cfg(desktop)]
fn toggle_window_visibility(app: &AppHandle, from_tray: bool) {
    if let Some(w) = main_window(app) {
        let visible = w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false);
        let in_front = from_tray
            || w.is_focused().unwrap_or(false)
            || w.is_always_on_top().unwrap_or(false);
        if visible && in_front {
            let _ = w.hide();
        } else {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

#[cfg(desktop)]
fn open_panel_in_window(app: &AppHandle, state: &Arc<AppState>, event_name: &str) {
    if state.settings.lock().unwrap().click_through {
        let _ = apply_click_through(app, state, false);
    }
    if let Some(w) = main_window(app) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
    let _ = app.emit(event_name, ());
}

#[cfg(desktop)]
fn register_all_shortcuts(app: &AppHandle, state: &AppState) -> Vec<String> {
    let shortcuts = state.settings.lock().unwrap().shortcuts.clone();
    let _ = app.global_shortcut().unregister_all();
    let mut map = HashMap::new();
    let mut warnings = Vec::new();

    let entries = [
        (&shortcuts.toggle_window, ShortcutAction::ToggleWindow, "显示/隐藏悬浮窗"),
        (&shortcuts.toggle_pause, ShortcutAction::TogglePause, "暂停/恢复监听"),
        (&shortcuts.toggle_click_through, ShortcutAction::ToggleClickThrough, "锁定/解锁鼠标穿透"),
        (&shortcuts.offset_minus, ShortcutAction::OffsetMinus, "偏移减 0.1 秒"),
        (&shortcuts.offset_plus, ShortcutAction::OffsetPlus, "偏移加 0.1 秒"),
    ];

    for (raw, action, label) in entries {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed.parse::<Shortcut>() {
            Ok(sc) => match app.global_shortcut().register(sc) {
                Ok(()) => {
                    map.insert(sc.id(), action);
                }
                Err(err) => {
                    log::warn!("注册全局快捷键 {label} ({trimmed}) 失败: {err}");
                    warnings.push(format!("{label} ({trimmed}) 注册失败"));
                }
            },
            Err(err) => {
                log::warn!("解析快捷键 {label} ({trimmed}) 失败: {err}");
                warnings.push(format!("{label} ({trimmed}) 格式无效"));
            }
        }
    }
    *state.shortcut_map.lock().unwrap() = map;
    warnings
}

#[cfg(desktop)]
fn build_tray_menu(app: &AppHandle, state: &AppState) -> tauri::Result<Menu<tauri::Wry>> {
    let s = state.settings.lock().unwrap().clone();
    let snap = state.latest.borrow().clone();
    let devices = state.devices.lock().unwrap().clone();

    let toggle_win = MenuItem::with_id(
        app,
        "toggle-window",
        "显示 / 隐藏悬浮歌词",
        true,
        Some(s.shortcuts.toggle_window.as_str()),
    )?;
    let pause_label = if snap.monitoring_paused {
        "恢复持续监听"
    } else {
        "暂停持续监听"
    };
    let toggle_pause = MenuItem::with_id(
        app,
        "toggle-pause",
        pause_label,
        true,
        Some(s.shortcuts.toggle_pause.as_str()),
    )?;

    // 输入模式子菜单
    let m_auto = CheckMenuItem::with_id(
        app,
        "mode-auto",
        "智能模式（播放器优先 + 内录）",
        true,
        s.audio_mode == CaptureMode::Auto,
        None::<&str>,
    )?;
    let m_sys = CheckMenuItem::with_id(
        app,
        "mode-system",
        "系统内录（纯声纹识别）",
        true,
        s.audio_mode == CaptureMode::SystemLoopback,
        None::<&str>,
    )?;
    let m_mic = CheckMenuItem::with_id(
        app,
        "mode-mic",
        "麦克风监听（环境音乐）",
        true,
        s.audio_mode == CaptureMode::Microphone,
        None::<&str>,
    )?;
    let mode_sub = Submenu::with_items(app, "输入模式", true, &[&m_auto, &m_sys, &m_mic])?;

    // 播放设备子菜单
    let pb_default = CheckMenuItem::with_id(
        app,
        "dev-out::__default__",
        "跟随系统默认播放设备",
        true,
        s.playback_device_id.is_none(),
        None::<&str>,
    )?;
    let mut pb_items: Vec<Box<dyn tauri::menu::IsMenuItem<tauri::Wry>>> =
        vec![Box::new(pb_default)];
    for dev in devices
        .iter()
        .filter(|d| d.kind == AudioInputKind::SystemLoopback)
    {
        let label = if dev.is_default {
            format!("{}（默认）", dev.name)
        } else {
            dev.name.clone()
        };
        let checked = s.playback_device_id.as_deref() == Some(dev.id.as_str());
        let item = CheckMenuItem::with_id(
            app,
            format!("dev-out::{}", dev.id),
            label,
            true,
            checked,
            None::<&str>,
        )?;
        pb_items.push(Box::new(item));
    }
    let pb_refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
        pb_items.iter().map(|b| b.as_ref()).collect();
    let playback_sub = Submenu::with_items(app, "播放设备（内录）", true, &pb_refs)?;

    // 麦克风设备子菜单
    let mic_default = CheckMenuItem::with_id(
        app,
        "dev-mic::__default__",
        "跟随系统默认麦克风",
        true,
        s.microphone_device_id.is_none(),
        None::<&str>,
    )?;
    let mut mic_items: Vec<Box<dyn tauri::menu::IsMenuItem<tauri::Wry>>> =
        vec![Box::new(mic_default)];
    for dev in devices
        .iter()
        .filter(|d| d.kind == AudioInputKind::Microphone)
    {
        let label = if dev.is_default {
            format!("{}（默认）", dev.name)
        } else {
            dev.name.clone()
        };
        let checked = s.microphone_device_id.as_deref() == Some(dev.id.as_str());
        let item = CheckMenuItem::with_id(
            app,
            format!("dev-mic::{}", dev.id),
            label,
            true,
            checked,
            None::<&str>,
        )?;
        mic_items.push(Box::new(item));
    }
    let mic_refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
        mic_items.iter().map(|b| b.as_ref()).collect();
    let mic_sub = Submenu::with_items(app, "麦克风设备", true, &mic_refs)?;

    // 窗口选项
    let pin = CheckMenuItem::with_id(app, "pin", "始终置顶", true, s.always_on_top, None::<&str>)?;
    let click_through = CheckMenuItem::with_id(
        app,
        "click-through",
        "锁定鼠标穿透",
        true,
        s.click_through,
        Some(s.shortcuts.toggle_click_through.as_str()),
    )?;

    let lay_single = CheckMenuItem::with_id(
        app,
        "layout-single",
        "单行悬浮",
        true,
        s.layout == LayoutMode::Single,
        None::<&str>,
    )?;
    let lay_compact = CheckMenuItem::with_id(
        app,
        "layout-compact",
        "双行紧凑",
        true,
        s.layout == LayoutMode::Compact,
        None::<&str>,
    )?;
    let lay_multi = CheckMenuItem::with_id(
        app,
        "layout-multi",
        "多行沉浸",
        true,
        s.layout == LayoutMode::Multi,
        None::<&str>,
    )?;
    let layout_sub = Submenu::with_items(
        app,
        "显示布局",
        true,
        &[&lay_single, &lay_compact, &lay_multi],
    )?;

    let companion_item = MenuItem::with_id(
        app,
        "open-companion",
        "设备共享（双向同步）…",
        true,
        None::<&str>,
    )?;
    let history = MenuItem::with_id(app, "open-history", "听歌历史…", true, None::<&str>)?;
    let prefs = MenuItem::with_id(app, "open-settings", "偏好设置…", true, None::<&str>)?;
    let startup = CheckMenuItem::with_id(
        app,
        "autostart",
        "开机自动启动",
        true,
        s.launch_at_startup,
        None::<&str>,
    )?;
    let check_updates = MenuItem::with_id(app, "check-updates", "检查更新…", true, None::<&str>)?;
    let logs = MenuItem::with_id(app, "open-logs", "打开日志目录", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出 OKayLyric", true, None::<&str>)?;

    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let sep3 = PredefinedMenuItem::separator(app)?;

    Menu::with_items(
        app,
        &[
            &toggle_win,
            &toggle_pause,
            &sep1,
            &mode_sub,
            &playback_sub,
            &mic_sub,
            &sep2,
            &pin,
            &click_through,
            &layout_sub,
            &sep3,
            &companion_item,
            &history,
            &prefs,
            &startup,
            &check_updates,
            &logs,
            &quit,
        ],
    )
}

#[cfg(desktop)]
fn rebuild_tray_menu(app: &AppHandle, state: &AppState) -> tauri::Result<()> {
    if let Some(tray) = app.tray_by_id("main") {
        let menu = build_tray_menu(app, state)?;
        tray.set_menu(Some(menu))?;
    }
    Ok(())
}

#[cfg(desktop)]
fn setup_tray(app: &AppHandle, state: &Arc<AppState>) -> tauri::Result<()> {
    let menu = build_tray_menu(app, state)?;
    let st = state.clone();

    let icon = app
        .default_window_icon()
        .cloned()
        .expect("应用图标缺失")
        .to_owned();

    TrayIconBuilder::with_id("main")
        .icon(icon)
        .tooltip("OKayLyric")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| {
            let id = event.id().as_ref();
            let st_clone = st.clone();
            let app_clone = app.clone();
            match id {
                "toggle-window" => toggle_window_visibility(app, true),
                "toggle-pause" => {
                    tauri::async_runtime::spawn(async move {
                        if st_clone.is_remote_active() {
                            let _ = st_clone
                                .peer_client
                                .lock()
                                .await
                                .send_action("togglePause", 0)
                                .await;
                            return;
                        }
                        let next_paused = !st_clone.latest.borrow().monitoring_paused;
                        if next_paused {
                            let _ = st_clone
                                .cmd
                                .send(EngineCommand::SetMonitoringPaused(true))
                                .await;
                            let _ = restart_capture(&app_clone, st_clone, true, true).await;
                        } else {
                            let _ =
                                restart_capture(&app_clone, st_clone.clone(), false, true).await;
                            let _ = st_clone
                                .cmd
                                .send(EngineCommand::SetMonitoringPaused(false))
                                .await;
                        }
                    });
                }
                "mode-auto" | "mode-system" | "mode-mic" => {
                    let mode = match id {
                        "mode-system" => CaptureMode::SystemLoopback,
                        "mode-mic" => CaptureMode::Microphone,
                        _ => CaptureMode::Auto,
                    };
                    st.settings.lock().unwrap().audio_mode = mode;
                    st.save_settings();
                    let paused = st.latest.borrow().monitoring_paused;
                    tauri::async_runtime::spawn(async move {
                        let _ = restart_capture(&app_clone, st_clone, paused, false).await;
                    });
                }
                "pin" => {
                    let next = !st.settings.lock().unwrap().always_on_top;
                    let _ = apply_always_on_top(app, &st, next);
                }
                "click-through" => {
                    let next = !st.settings.lock().unwrap().click_through;
                    let _ = apply_click_through(app, &st, next);
                }
                "layout-single" => {
                    let _ = apply_layout(app, &st, LayoutMode::Single);
                }
                "layout-compact" => {
                    let _ = apply_layout(app, &st, LayoutMode::Compact);
                }
                "layout-multi" => {
                    let _ = apply_layout(app, &st, LayoutMode::Multi);
                }
                "open-companion" => open_panel_in_window(app, &st, "okaylyric://open-companion"),
                "open-history" => open_panel_in_window(app, &st, "okaylyric://open-history"),
                "open-settings" => open_panel_in_window(app, &st, "okaylyric://open-settings"),
                "autostart" => {
                    let next = !st.settings.lock().unwrap().launch_at_startup;
                    if autostart::set_autostart(next).is_ok() {
                        st.settings.lock().unwrap().launch_at_startup = next;
                        st.save_settings();
                        let _ = rebuild_tray_menu(app, &st);
                        push_state(app, &st);
                    }
                }
                "check-updates" => {
                    open_panel_in_window(app, &st, "okaylyric://open-update");
                    let notify = make_state_notifier(&app_clone, &st_clone);
                    tauri::async_runtime::spawn(async move {
                        let _ = st_clone.updater.check_for_updates(false, notify).await;
                    });
                }
                "open-logs" => {
                    use tauri_plugin_opener::OpenerExt;
                    let _ = std::fs::create_dir_all(&st.paths.log_dir);
                    let _ = app
                        .opener()
                        .open_path(st.paths.log_dir.to_string_lossy(), None::<&str>);
                }
                "quit" => {
                    if let Ok(mut relay) = st.relay_host.try_lock() {
                        relay.stop();
                    }
                    let _ = st.cmd.try_send(EngineCommand::Shutdown);
                    app.exit(0);
                }
                other if other.starts_with("dev-out::") => {
                    let raw = &other["dev-out::".len()..];
                    let chosen = (raw != "__default__").then(|| raw.to_string());
                    st.settings.lock().unwrap().playback_device_id = chosen;
                    st.save_settings();
                    let paused = st.latest.borrow().monitoring_paused;
                    tauri::async_runtime::spawn(async move {
                        let _ = restart_capture(&app_clone, st_clone, paused, false).await;
                    });
                }
                other if other.starts_with("dev-mic::") => {
                    let raw = &other["dev-mic::".len()..];
                    let chosen = (raw != "__default__").then(|| raw.to_string());
                    st.settings.lock().unwrap().microphone_device_id = chosen;
                    st.save_settings();
                    let paused = st.latest.borrow().monitoring_paused;
                    tauri::async_runtime::spawn(async move {
                        let _ = restart_capture(&app_clone, st_clone, paused, false).await;
                    });
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_window_visibility(tray.app_handle(), true);
            }
        })
        .build(app)?;
    Ok(())
}

#[cfg(mobile)]
fn layout_wire_name(layout: LayoutMode) -> String {
    match layout {
        LayoutMode::Single => "single".to_string(),
        LayoutMode::Compact => "compact".to_string(),
        LayoutMode::Multi => "multi".to_string(),
    }
}

#[cfg(mobile)]
fn theme_wire_name(theme: ThemeMode) -> String {
    match theme {
        ThemeMode::Ambient => "ambient".to_string(),
        ThemeMode::FrostLight => "frost-light".to_string(),
        ThemeMode::Minimal => "minimal".to_string(),
    }
}

#[cfg(mobile)]
fn lyric_line_id(title: &str, artist: &str, active_idx: usize, text: &str) -> u32 {
    let mut hash: u32 = 2166136261;
    for part in [title.as_bytes(), b"\0", artist.as_bytes(), b"\0", text.as_bytes()] {
        for &b in part {
            hash ^= u32::from(b);
            hash = hash.wrapping_mul(16777619);
        }
    }
    hash ^= (active_idx as u32).wrapping_mul(2654435761);
    (hash & 0x7FFF_FFFF).max(1)
}

#[cfg(mobile)]
fn compute_overlay_payload(
    snap: &EngineSnapshot,
    at_pos: f64,
    show_translation: bool,
    layout: LayoutMode,
    opacity: f32,
    theme: ThemeMode,
    click_through: bool,
    include_line_progress: bool,
) -> OverlayLyricPayload {
    let title = snap
        .track
        .as_ref()
        .map(|t| t.title.clone())
        .unwrap_or_default();
    let artist = snap
        .track
        .as_ref()
        .map(|t| t.artist.clone())
        .unwrap_or_default();
    let cover_url = snap
        .track
        .as_ref()
        .and_then(|t| t.cover_url.clone())
        .unwrap_or_default();
    let playing = !snap.monitoring_paused && !snap.playback_paused && snap.rate > 0.0;
    let state_label = format!("{:?}", snap.state).to_lowercase();
    let layout_str = layout_wire_name(layout);
    let opacity_pct = (opacity.clamp(0.0, 1.0) * 100.0).round() as u8;
    let theme_str = theme_wire_name(theme);

    if let Some(lyrics) = snap.lyrics.as_ref() {
        let lines = &lyrics.synced;
        if !lines.is_empty() {
            let idx = lines.partition_point(|line| line.time <= at_pos);
            let active = idx.saturating_sub(1);
            let prev_line = if idx > 1 {
                lines[active - 1].text.clone()
            } else {
                String::new()
            };
            let current_line = if idx > 0 {
                lines[active].text.clone()
            } else {
                lines[0].text.clone()
            };
            let translation = if show_translation && idx > 0 {
                lines[active].translation.clone().unwrap_or_default()
            } else {
                String::new()
            };
            let next_line = if idx > 0 && active + 1 < lines.len() {
                lines[active + 1].text.clone()
            } else {
                String::new()
            };
            let line_id = lyric_line_id(&title, &artist, idx, &current_line);
            // 仅在启用灵动岛实时活动时上报句内进度，避免 Android/仅画中画模式每 250ms 产生多余跨桥调用；
            // 暂停时保持当前进度百分比而不归零，防止灵动岛跑马灯回弹句首
            let line_progress_pct = if include_line_progress && idx > 0 {
                let start = lines[active].time;
                let end = if active + 1 < lines.len() {
                    lines[active + 1].time
                } else {
                    snap.track
                        .as_ref()
                        .and_then(|t| t.duration_secs)
                        .unwrap_or(start + 5.0)
                };
                let dur = (end - start).clamp(1.2, 20.0);
                (((at_pos - start) / dur).clamp(0.0, 1.0) * 100.0).round() as u8
            } else {
                0
            };
            return OverlayLyricPayload {
                title,
                artist,
                cover_url,
                prev_line,
                current_line,
                next_line,
                translation,
                line_id,
                line_progress_pct,
                playing,
                state: state_label,
                layout: layout_str,
                opacity_pct,
                theme: theme_str,
                click_through,
            };
        }
    }

    let current_line = if !title.is_empty() {
        format!("♪ {title}（暂无同步歌词）")
    } else if snap.monitoring_paused {
        "已暂停监听".to_string()
    } else {
        "等待播放音乐".to_string()
    };
    let line_id = lyric_line_id(&title, &artist, 0, &current_line);

    OverlayLyricPayload {
        title,
        artist,
        cover_url,
        prev_line: String::new(),
        current_line,
        next_line: String::new(),
        translation: String::new(),
        line_id,
        line_progress_pct: 0,
        playing,
        state: state_label,
        layout: layout_str,
        opacity_pct,
        theme: theme_str,
        click_through,
    }
}

// ---------------- Tauri IPC Commands ----------------

#[tauri::command]
fn get_ui_state(state: State<'_, Arc<AppState>>) -> UiState {
    state.ui_state()
}

#[tauri::command]
async fn toggle_monitoring_paused(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    if state.is_remote_active() {
        state
            .peer_client
            .lock()
            .await
            .send_action("togglePause", 0)
            .await?;
        let current = state
            .effective_snapshot_and_palette()
            .0
            .monitoring_paused;
        return Ok(!current);
    }

    let next = !state.latest.borrow().monitoring_paused;
    if next {
        state
            .cmd
            .send(EngineCommand::SetMonitoringPaused(true))
            .await
            .map_err(|e| e.to_string())?;
        restart_capture(&app, state.inner().clone(), true, true).await?;
    } else {
        restart_capture(&app, state.inner().clone(), false, true).await?;
        state
            .cmd
            .send(EngineCommand::SetMonitoringPaused(false))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(next)
}

#[tauri::command]
async fn retry_recognition(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    if state.is_remote_active() {
        return state
            .peer_client
            .lock()
            .await
            .send_action("retry", 0)
            .await;
    }
    state
        .cmd
        .send(EngineCommand::RetryNow)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn adjust_offset(delta_ms: i64, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    if state.is_remote_active() {
        return state
            .peer_client
            .lock()
            .await
            .send_action("adjustOffset", delta_ms)
            .await;
    }
    state
        .cmd
        .send(EngineCommand::AdjustOffsetMs(delta_ms))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn reset_offset(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    if state.is_remote_active() {
        return state
            .peer_client
            .lock()
            .await
            .send_action("resetOffset", 0)
            .await;
    }
    state
        .cmd
        .send(EngineCommand::ResetOffset)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_capture_mode(
    mode: CaptureMode,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state.settings.lock().unwrap().audio_mode = mode;
    state.save_settings();
    if state.is_remote_active() {
        push_state(&app, &state);
        return Ok(());
    }
    let paused = state.latest.borrow().monitoring_paused;
    // 切换模式时保留当前已识别曲目与歌词时钟，避免轻点按钮或操作设置导致丢歌重识
    restart_capture(&app, state.inner().clone(), paused, true).await
}

#[tauri::command]
async fn set_audio_device(
    kind: AudioInputKind,
    device_id: Option<String>,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    {
        let mut s = state.settings.lock().unwrap();
        let cleaned = device_id.filter(|id| !id.trim().is_empty() && id != "default");
        match kind {
            AudioInputKind::SystemLoopback => s.playback_device_id = cleaned,
            AudioInputKind::Microphone => s.microphone_device_id = cleaned,
        }
    }
    state.save_settings();
    if state.is_remote_active() {
        push_state(&app, &state);
        return Ok(());
    }
    let paused = state.latest.borrow().monitoring_paused;
    restart_capture(&app, state.inner().clone(), paused, false).await
}

#[tauri::command]
fn refresh_audio_devices(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Vec<AudioDeviceInfo> {
    #[cfg(desktop)]
    {
        let list = enumerate_devices();
        *state.devices.lock().unwrap() = list.clone();
        let _ = rebuild_tray_menu(&app, &state);
        push_state(&app, &state);
        list
    }
    #[cfg(mobile)]
    {
        let _ = (app, state);
        Vec::new()
    }
}

#[tauri::command]
fn set_layout(
    layout: LayoutMode,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    apply_layout(&app, &state, layout)
}

#[tauri::command]
fn set_theme(
    theme: ThemeMode,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    {
        let mut s = state.settings.lock().unwrap();
        s.theme = theme;
        s.theme_customized = true;
    }
    state.save_settings();
    #[cfg(desktop)]
    apply_desktop_backdrop(&app, &state);
    #[cfg(mobile)]
    {
        let (show_trans, layout, opacity, click_through, live_on) = {
            let s = state.settings.lock().unwrap();
            (
                s.show_translation,
                s.layout,
                s.opacity,
                s.click_through,
                s.live_activity_enabled,
            )
        };
        let (snap, _) = state.effective_snapshot_and_palette();
        let pos = snap.position_secs.unwrap_or(0.0).max(0.0);
        let payload = compute_overlay_payload(
            &snap,
            pos,
            show_trans,
            layout,
            opacity,
            theme,
            click_through,
            live_on,
        );
        let app_c = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = app_c.mobile_bridge().update_overlay_lyric(&payload).await;
        });
    }
    push_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_appearance(
    font_family: String,
    font_size: u32,
    opacity: f32,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    {
        let mut s = state.settings.lock().unwrap();
        s.font_family = font_family;
        s.font_size = font_size.clamp(16, 44);
        s.opacity = opacity.clamp(0.0, 1.0);
    }
    state.save_settings();
    #[cfg(desktop)]
    apply_desktop_backdrop(&app, &state);
    push_state(&app, &state);
    Ok(())
}

#[tauri::command]
async fn set_lyrics_options(
    show_translation: bool,
    chinese_lyrics_enabled: bool,
    auto_translate_missing: Option<bool>,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let auto_translate_active = {
        let mut s = state.settings.lock().unwrap();
        s.show_translation = show_translation;
        s.chinese_lyrics_enabled = chinese_lyrics_enabled;
        if let Some(v) = auto_translate_missing {
            s.auto_translate_missing = v;
        }
        s.show_translation && s.auto_translate_missing
    };
    state.save_settings();
    state
        .cmd
        .send(EngineCommand::SetChineseLyricsEnabled(chinese_lyrics_enabled))
        .await
        .map_err(|e| e.to_string())?;
    state
        .cmd
        .send(EngineCommand::SetAutoTranslateEnabled(auto_translate_active))
        .await
        .map_err(|e| e.to_string())?;
    push_state(&app, &state);
    Ok(())
}

#[tauri::command]
async fn set_netease_recognition(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state.cmd.send(EngineCommand::SetNeteaseRecognition(enabled))
        .await.map_err(|e| e.to_string())?;
    state.settings.lock().unwrap().netease_recognition_enabled = enabled;
    state.save_settings();
    push_state(&app, &state);
    Ok(())
}

#[tauri::command]
async fn set_hold_lyrics_until_next_track(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state.settings.lock().unwrap().hold_lyrics_until_next_track = enabled;
    state.save_settings();
    state
        .cmd
        .send(EngineCommand::SetHoldLyricsUntilNextTrack(enabled))
        .await
        .map_err(|e| e.to_string())?;
    push_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_always_on_top(
    pinned: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        apply_always_on_top(&app, &state, pinned)
    }
    #[cfg(mobile)]
    {
        let _ = (pinned, app, state);
        Ok(())
    }
}

#[tauri::command]
fn set_click_through(
    locked: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        apply_click_through(&app, state.inner(), locked)
    }
    #[cfg(mobile)]
    {
        state.settings.lock().unwrap().click_through = locked;
        state.save_settings();
        let enabled = state.settings.lock().unwrap().mobile_overlay_enabled;
        if enabled {
            let app_c = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = app_c.mobile_bridge().set_overlay_enabled(true, locked).await;
            });
        }
        push_state(&app, &state);
        Ok(())
    }
}

#[tauri::command]
fn set_launch_at_startup(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        autostart::set_autostart(enabled)?;
        state.settings.lock().unwrap().launch_at_startup = enabled;
        state.save_settings();
        let _ = rebuild_tray_menu(&app, &state);
        push_state(&app, &state);
        Ok(())
    }
    #[cfg(mobile)]
    {
        let _ = (enabled, app, state);
        Ok(())
    }
}

#[tauri::command]
fn update_shortcuts(
    shortcuts: ShortcutSettings,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    #[cfg(desktop)]
    {
        state.settings.lock().unwrap().shortcuts = shortcuts;
        state.save_settings();
        let warnings = register_all_shortcuts(&app, &state);
        let _ = rebuild_tray_menu(&app, &state);
        push_state(&app, &state);
        Ok(warnings)
    }
    #[cfg(mobile)]
    {
        let _ = (shortcuts, app, state);
        Ok(Vec::new())
    }
}

#[tauri::command]
fn set_modal_expanded(
    expanded: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        *state.modal_expanded.lock().unwrap() = expanded;
        let s = state.settings.lock().unwrap().clone();
        if let Some(w) = main_window(&app) {
            if expanded {
                if s.layout != LayoutMode::Multi {
                    let _ = w.set_min_size(Some(LogicalSize::new(360.0, 440.0)));
                    let _ =
                        w.set_size(LogicalSize::new(MODAL_EXPANDED_SIZE.0, MODAL_EXPANDED_SIZE.1));
                }
            } else {
                apply_layout_geometry(&w, &s, s.layout);
            }
        }
        apply_desktop_backdrop(&app, &state);
    }
    #[cfg(mobile)]
    {
        let _ = (expanded, app, state);
    }
    Ok(())
}

#[tauri::command]
fn get_companion_status(state: State<'_, Arc<AppState>>) -> CompanionStatus {
    state.companion_status.lock().unwrap().clone()
}

#[tauri::command]
async fn set_companion_enabled(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<CompanionStatus, String> {
    apply_companion_enabled(&app, state.inner(), enabled).await
}

#[tauri::command]
async fn refresh_companion_token(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<CompanionStatus, String> {
    apply_companion_enabled(&app, state.inner(), true).await
}

#[tauri::command]
async fn set_companion_host(
    host: String,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<CompanionStatus, String> {
    let trimmed = host.trim().to_string();
    let chosen = (!trimmed.is_empty()).then_some(trimmed);
    state.settings.lock().unwrap().companion_host = chosen.clone();
    state.save_settings();
    let status = {
        let srv = state.companion_srv.lock().await;
        srv.set_host(chosen.as_deref())
    };
    push_state(&app, &state);
    Ok(status)
}

#[tauri::command]
async fn set_relay_enabled(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<RelayStatus, String> {
    apply_relay_enabled(&app, state.inner(), enabled).await
}

#[tauri::command]
async fn refresh_relay_code(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<RelayStatus, String> {
    apply_relay_enabled(&app, state.inner(), true).await
}

#[tauri::command]
fn list_discovered_peers(app: AppHandle, state: State<'_, Arc<AppState>>) -> Vec<DiscoveredPeer> {
    let peers = state.peer_discovery.list();
    push_state(&app, &state);
    peers
}

#[tauri::command]
async fn connect_remote_peer(
    address: String,
    pin: Option<String>,
    peer_name: Option<String>,
    peer_platform: Option<String>,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<RemoteSyncStatus, String> {
    let target = parse_peer_target(
        &address,
        pin.as_deref(),
        peer_name.as_deref(),
        peer_platform.as_deref(),
    )?;

    // 接收其他设备共享时停止本机局域网与跨网段共享及本机采集，防止循环同步并节省电量
    if state.companion_status.lock().unwrap().running {
        let mut srv = state.companion_srv.lock().await;
        srv.stop();
        state.settings.lock().unwrap().companion_enabled = false;
        state.save_settings();
    }
    if state.relay_status.lock().unwrap().running {
        let mut relay = state.relay_host.lock().await;
        relay.stop();
        state.settings.lock().unwrap().relay_enabled = false;
        state.save_settings();
    }
    let _ = state
        .cmd
        .send(EngineCommand::SetMonitoringPaused(true))
        .await;
    let _ = restart_capture(&app, state.inner().clone(), true, false).await;

    let app_cb = app.clone();
    let st_cb = state.inner().clone();
    let on_update: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        push_state(&app_cb, &st_cb);
    });

    let status = {
        let mut client = state.peer_client.lock().await;
        client.connect(target, on_update)
    };
    push_state(&app, &state);
    Ok(status)
}

#[tauri::command]
async fn disconnect_remote_peer(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<RemoteSyncStatus, String> {
    disconnect_remote_internal(&app, state.inner()).await
}

#[tauri::command]
async fn get_mobile_permissions(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<MobilePermissions, String> {
    let perms = app.mobile_bridge().get_permissions().await?;
    #[cfg(target_os = "ios")]
    if perms.live_activity != "granted" {
        let was_enabled = state.settings.lock().unwrap().live_activity_enabled;
        if was_enabled {
            state.settings.lock().unwrap().live_activity_enabled = false;
            state.save_settings();
            let _ = app.mobile_bridge().set_live_activity_enabled(false).await;
        }
    }
    *state.mobile_permissions.lock().unwrap() = perms.clone();
    push_state(&app, &state);
    Ok(perms)
}

#[tauri::command]
async fn request_mobile_permission(
    kind: String,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<MobilePermissions, String> {
    let perms = app.mobile_bridge().request_permission(&kind).await?;
    *state.mobile_permissions.lock().unwrap() = perms.clone();
    #[cfg(mobile)]
    {
        let paused = state.latest.borrow().monitoring_paused;
        if (kind == "microphone" || kind == "playback")
            && perms.microphone == "granted"
            && !paused
            && !state.is_remote_active()
        {
            let _ = restart_capture(&app, state.inner().clone(), false, true).await;
        }
    }
    push_state(&app, &state);
    Ok(perms)
}

#[tauri::command]
async fn set_mobile_overlay(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let click_through = state.settings.lock().unwrap().click_through;
    app.mobile_bridge()
        .set_overlay_enabled(enabled, click_through)
        .await?;
    state.settings.lock().unwrap().mobile_overlay_enabled = enabled;
    state.save_settings();
    push_state(&app, &state);
    #[cfg(target_os = "ios")]
    show_brief_toast(
        &app,
        state.inner(),
        if enabled {
            "已开启画中画，切到桌面或其它应用时自动浮现"
        } else {
            "已关闭画中画"
        },
    );
    Ok(enabled)
}

#[tauri::command]
async fn set_live_activity(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let actual = app
        .mobile_bridge()
        .set_live_activity_enabled(enabled)
        .await?;
    state.settings.lock().unwrap().live_activity_enabled = actual;
    #[cfg(mobile)]
    if actual {
        state.live_started.notify_one();
    }
    state.save_settings();
    push_state(&app, &state);
    Ok(actual)
}

#[tauri::command]
fn report_client_diag(
    category: String,
    message: String,
    state: State<'_, Arc<AppState>>,
) {
    if category == "layout" {
        *state.diag_client.lock().unwrap() = message.clone();
    }
    logging::record_diagnostic(&category, &message);
}

#[tauri::command]
async fn export_diagnostic_report(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    #[cfg(mobile)]
    {
        if let Ok(native) = app.mobile_bridge().collect_native_diagnostics().await {
            if !native.trim().is_empty() && native != "{}" {
                *state.diag_native.lock().unwrap() = native.clone();
                logging::record_diagnostic("native", &native);
            }
        }
    }
    #[cfg(not(mobile))]
    let _ = app;
    Ok(state.build_diagnostic_json())
}

#[tauri::command]
async fn send_diagnostics(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    share: bool,
) -> Result<usize, String> {
    #[cfg(target_os = "ios")]
    {
        let report = export_diagnostic_report(app.clone(), state).await?;
        let sent = app.mobile_bridge().send_diagnostics(&report, share).await?;
        Ok(if sent { report.len() } else { 0 })
    }
    #[cfg(not(target_os = "ios"))]
    {
        let _ = (app, state, share);
        Err("当前设备请使用复制日志".into())
    }
}

#[tauri::command]
fn list_history(limit: usize, state: State<'_, Arc<AppState>>) -> Vec<HistoryItem> {
    state.store.list_history(limit.clamp(1, 200))
}

#[tauri::command]
fn delete_history_item(id: i64, state: State<'_, Arc<AppState>>) {
    state.store.delete_history_item(id);
}

#[tauri::command]
fn clear_history(state: State<'_, Arc<AppState>>) {
    state.store.clear_history();
}

#[tauri::command]
fn clear_lyrics_cache(state: State<'_, Arc<AppState>>) {
    state.store.clear_lyrics_cache();
}

#[tauri::command]
fn open_log_folder(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    #[cfg(desktop)]
    {
        use tauri_plugin_opener::OpenerExt;
        let _ = std::fs::create_dir_all(&state.paths.log_dir);
        app.opener()
            .open_path(state.paths.log_dir.to_string_lossy(), None::<&str>)
            .map_err(|e| e.to_string())
    }
    #[cfg(mobile)]
    {
        let _ = (app, state);
        Ok(())
    }
}

#[tauri::command]
fn get_update_status(state: State<'_, Arc<AppState>>) -> UpdateStatus {
    state.updater.status()
}

#[tauri::command]
async fn check_for_updates(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UpdateStatus, String> {
    let notify = make_state_notifier(&app, state.inner());
    state.updater.check_for_updates(false, notify).await
}

#[tauri::command]
async fn download_update(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UpdateStatus, String> {
    let notify = make_state_notifier(&app, state.inner());
    state.updater.download_update(notify).await?;
    Ok(state.updater.status())
}

#[tauri::command]
fn cancel_update(app: AppHandle, state: State<'_, Arc<AppState>>) -> UpdateStatus {
    let notify = make_state_notifier(&app, state.inner());
    state.updater.cancel(notify.as_ref());
    state.updater.status()
}

#[tauri::command]
async fn apply_update(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    #[cfg(windows)]
    {
        let notify = make_state_notifier(&app, state.inner());
        let (release, downloaded_exe) = state.updater.try_begin_apply(notify.as_ref())?;
        let raw_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("无法获取当前程序路径: {e}");
                state.updater.mark_apply_error(msg.clone(), notify.as_ref());
                return Err(msg);
            }
        };
        let old_exe = updater::strip_verbatim_prefix(&raw_exe);
        let target_dir = match old_exe.parent() {
            Some(p) => p.to_path_buf(),
            None => {
                let msg = "无法解析程序所在目录。".to_string();
                state.updater.mark_apply_error(msg.clone(), notify.as_ref());
                return Err(msg);
            }
        };

        let cfg = updater::WindowsApplyConfig {
            old_pid: std::process::id(),
            old_exe,
            target_dir,
            downloaded_exe,
            expected_sha256: release.sha256,
            updates_dir: state.paths.updates_dir.clone(),
            launch_new_exe: true,
            sync_shortcuts_and_autostart: true,
        };
        if let Err(err) = updater::launch_windows_apply_update(&cfg) {
            state.updater.mark_apply_error(err.clone(), notify.as_ref());
            return Err(err);
        }

        // 停止共享服务、远端连接与本机音频采集，确保旧进程干净退出供原地覆盖替换
        {
            let mut relay = state.relay_host.lock().await;
            relay.stop();
        }
        {
            let mut srv = state.companion_srv.lock().await;
            srv.stop();
        }
        {
            let mut client = state.peer_client.lock().await;
            client.disconnect();
        }
        drop(state.capture.lock().unwrap().take());
        let _ = state.cmd.try_send(EngineCommand::Shutdown);

        let app_exit = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            app_exit.exit(0);
        });
        Ok(())
    }

    #[cfg(target_os = "android")]
    {
        let notify = make_state_notifier(&app, state.inner());
        let (_, downloaded_apk) = state.updater.try_begin_apply(notify.as_ref())?;
        let downloaded_str = downloaded_apk.to_string_lossy().to_string();
        match app.mobile_bridge().install_apk(&downloaded_str).await {
            Ok(res) if res.needs_permission => {
                state.updater.mark_apply_error(
                    "请在系统设置中允许安装未知应用，返回后再次点击「安装新版本」。".to_string(),
                    notify.as_ref(),
                );
                Ok(())
            }
            Ok(_) => {
                // 拉起系统安装器后恢复就绪态，便于取消系统弹窗后可随时再次点击安装
                state.updater.mark_ready(notify.as_ref());
                Ok(())
            }
            Err(err) => {
                state.updater.mark_apply_error(err.clone(), notify.as_ref());
                Err(err)
            }
        }
    }

    #[cfg(target_os = "ios")]
    {
        use tauri_plugin_opener::OpenerExt;
        let status = state.updater.status();
        let url = status
            .release
            .as_ref()
            .map(|r| r.download_url.clone())
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| "https://okayblog.me/#okaylyric".to_string());
        app.opener()
            .open_url(&url, None::<&str>)
            .map_err(|e| format!("无法打开下载页面: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
    {
        let _ = (app, state);
        Err("当前系统暂不支持自动覆盖安装。".to_string())
    }
}

#[tauri::command]
fn set_auto_check_updates(
    enabled: bool,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state.settings.lock().unwrap().auto_check_updates = enabled;
    state.save_settings();
    push_state(&app, &state);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_mobile_bridge::init());

    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            let _ = (args, cwd);
            log::info!("检测到重复启动，唤起已运行实例");
            if let Some(w) = main_window(app) {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, sc: &Shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    let Some(state) = app.try_state::<Arc<AppState>>() else {
                        return;
                    };
                    let action = state.shortcut_map.lock().unwrap().get(&sc.id()).copied();
                    let Some(action) = action else {
                        return;
                    };
                    match action {
                        ShortcutAction::ToggleWindow => toggle_window_visibility(app, false),
                        ShortcutAction::TogglePause => {
                            let app_c = app.clone();
                            let st_c = state.inner().clone();
                            tauri::async_runtime::spawn(async move {
                                if st_c.is_remote_active() {
                                    let _ = st_c
                                        .peer_client
                                        .lock()
                                        .await
                                        .send_action("togglePause", 0)
                                        .await;
                                    return;
                                }
                                let next = !st_c.latest.borrow().monitoring_paused;
                                if next {
                                    let _ = st_c
                                        .cmd
                                        .send(EngineCommand::SetMonitoringPaused(true))
                                        .await;
                                    let _ = restart_capture(&app_c, st_c.clone(), true, true).await;
                                } else {
                                    let _ =
                                        restart_capture(&app_c, st_c.clone(), false, true).await;
                                    let _ = st_c
                                        .cmd
                                        .send(EngineCommand::SetMonitoringPaused(false))
                                        .await;
                                }
                                show_brief_toast(
                                    &app_c,
                                    &st_c,
                                    if next { "已暂停监听" } else { "已恢复监听" },
                                );
                            });
                        }
                        ShortcutAction::ToggleClickThrough => {
                            let next = !state.settings.lock().unwrap().click_through;
                            let _ = apply_click_through(app, state.inner(), next);
                        }
                        ShortcutAction::OffsetMinus => {
                            let st_c = state.inner().clone();
                            tauri::async_runtime::spawn(async move {
                                if st_c.is_remote_active() {
                                    let _ = st_c
                                        .peer_client
                                        .lock()
                                        .await
                                        .send_action("adjustOffset", -100)
                                        .await;
                                } else {
                                    let _ = st_c.cmd.send(EngineCommand::AdjustOffsetMs(-100)).await;
                                }
                            });
                        }
                        ShortcutAction::OffsetPlus => {
                            let st_c = state.inner().clone();
                            tauri::async_runtime::spawn(async move {
                                if st_c.is_remote_active() {
                                    let _ = st_c
                                        .peer_client
                                        .lock()
                                        .await
                                        .send_action("adjustOffset", 100)
                                        .await;
                                } else {
                                    let _ = st_c.cmd.send(EngineCommand::AdjustOffsetMs(100)).await;
                                }
                            });
                        }
                    }
                })
                .build(),
        );

    let builder = builder.setup(move |app| {
        let app_data_dir = app.path().app_data_dir().ok();
        let app_cache_dir = app.path().app_cache_dir().ok();
        let paths = AppPaths::resolve(app_data_dir, app_cache_dir);
        logging::init_rotating_logger(paths.log_file.clone());
        updater::cleanup_stale_updates(&paths.updates_dir);
        log::info!(
            "OKayLyric {} 启动 ({})",
            env!("CARGO_PKG_VERSION"),
            current_platform_kind()
        );

        #[cfg_attr(mobile, allow(unused_mut))]
        let mut settings = AppSettings::load(&paths.settings_file);
        #[cfg(desktop)]
        {
            settings.launch_at_startup = autostart::is_autostart_enabled();
        }

        let store = Arc::new(
            LocalStore::open(&paths.db_file)
                .or_else(|err| {
                    log::error!("打开持久化数据库失败，降级内存存储: {err}");
                    LocalStore::open_in_memory()
                })
                .expect("初始化存储"),
        );

        #[cfg(desktop)]
        let initial_devices = enumerate_devices();
        #[cfg(mobile)]
        let initial_devices = Vec::new();

        let lyrics_service = Arc::new(MultiSourceLyricsService::new_with_options(
            Some(store.clone()),
            settings.chinese_lyrics_enabled,
            settings.show_translation && settings.auto_translate_missing,
        ));

        let recognizers = RecognizerChain {
            recognizers: vec![Arc::new(ShazamRecognizer::new()), Arc::new(NeteaseRecognizer::default())],
        };

        #[cfg(mobile)]
        let external_audio = ExternalAudioHandle::new(16_000, 1, true);
        #[cfg(mobile)]
        let initial_source: Arc<dyn AudioSource> = external_audio.source();
        #[cfg(desktop)]
        let initial_source: Arc<dyn AudioSource> = Arc::new(NoAudio);

        let engine_cfg = EngineConfig {
            hold_lyrics_until_next_track: settings.hold_lyrics_until_next_track,
            ..EngineConfig::default()
        };
        let mut engine = SyncEngine::new(
            engine_cfg,
            settings.audio_mode,
            initial_source,
            recognizers,
            lyrics_service,
            Some(store.clone()),
        );

        engine.handle_command(
            EngineCommand::SetNeteaseRecognition(settings.netease_recognition_enabled),
            Instant::now(),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (snap_tx, snap_rx) = watch::channel(engine.snapshot(Instant::now()));
        tauri::async_runtime::spawn(engine.run(cmd_rx, snap_tx));

        let device_id = uuid::Uuid::new_v4().simple().to_string();
        let companion_srv = CompanionServer::new(
            device_id.clone(),
            current_platform_kind().to_string(),
        );
        let companion_status = companion_srv.status_handle();
        let companion_track_summary = companion_srv.track_summary_handle();
        let (companion_tx, _) = watch::channel(String::new());
        let (companion_action_tx, mut companion_action_rx) = mpsc::unbounded_channel();

        let relay_host = RelayHost::new();
        let relay_status = relay_host.status_handle();

        let peer_client = PeerClient::new();
        let remote_status = peer_client.status_handle();
        let remote_latest = peer_client.latest_handle();

        let discovery_notify_app = app.handle().clone();
        let peer_discovery = PeerDiscovery::start(
            device_id,
            Some(Arc::new(move || {
                if let Some(st) = discovery_notify_app.try_state::<Arc<AppState>>() {
                    push_state(&discovery_notify_app, st.inner());
                }
            })),
        );

        let updater = Arc::new(UpdateManager::new(
            env!("CARGO_PKG_VERSION"),
            current_platform_kind(),
            paths.updates_dir.clone(),
        ));

        let state = Arc::new(AppState {
            cmd: cmd_tx.clone(),
            #[cfg(desktop)]
            capture: Mutex::new(None),
            #[cfg(mobile)]
            external_audio: external_audio.clone(),
            settings: Mutex::new(settings.clone()),
            paths,
            store,
            latest: snap_rx.clone(),
            palette: Mutex::new(None),
            devices: Mutex::new(initial_devices),
            #[cfg(desktop)]
            shortcut_map: Mutex::new(HashMap::new()),
            #[cfg(desktop)]
            modal_expanded: Mutex::new(false),
            toast_text: Mutex::new(None),
            companion_srv: tokio::sync::Mutex::new(companion_srv),
            companion_status,
            companion_track_summary,
            companion_tx,
            companion_action_tx,
            relay_host: tokio::sync::Mutex::new(relay_host),
            relay_status,
            peer_discovery,
            peer_client: tokio::sync::Mutex::new(peer_client),
            remote_status,
            remote_latest,
            mobile_permissions: Mutex::new(MobilePermissions::default()),
            #[cfg(mobile)]
            live_started: tokio::sync::Notify::new(),
            diag_client: Mutex::new(String::new()),
            diag_native: Mutex::new(String::new()),
            updater,
        });
        {
            let st_diag = state.clone();
            let provider: companion::DiagProvider =
                Arc::new(move || st_diag.build_diagnostic_json());
            if let Ok(srv) = state.companion_srv.try_lock() {
                srv.set_diag_provider(provider);
            }
        }
        app.manage(state.clone());

        // 延迟静默检查在线更新，不影响首屏启动速度
        if settings.auto_check_updates {
            let app_upd = app.handle().clone();
            let st_upd = state.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                let notify = make_state_notifier(&app_upd, &st_upd);
                let _ = st_upd.updater.check_for_updates(true, notify).await;
            });
        }

        // 三端通用：若上次开启了本机共享则自动恢复
        if settings.companion_enabled {
            let app_comp = app.handle().clone();
            let st_comp = state.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = apply_companion_enabled(&app_comp, &st_comp, true).await {
                    log::warn!("自动启动局域网共享服务失败: {err}");
                }
            });
        } else if settings.relay_enabled {
            let app_rel = app.handle().clone();
            let st_rel = state.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = apply_relay_enabled(&app_rel, &st_rel, true).await {
                    log::warn!("自动恢复跨网段共享失败: {err}");
                }
            });
        }

        // 三端通用：处理已连接远程设备发回的控制动作（暂停、重识、偏移微调）
        let app_act = app.handle().clone();
        let st_act = state.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(act) = companion_action_rx.recv().await {
                if st_act.is_remote_active() {
                    continue;
                }
                match act.action.as_str() {
                    "togglePause" => {
                        let next = !st_act.latest.borrow().monitoring_paused;
                        if next {
                            let _ = st_act
                                .cmd
                                .send(EngineCommand::SetMonitoringPaused(true))
                                .await;
                            let _ = restart_capture(&app_act, st_act.clone(), true, true).await;
                        } else {
                            let _ = restart_capture(&app_act, st_act.clone(), false, true).await;
                            let _ = st_act
                                .cmd
                                .send(EngineCommand::SetMonitoringPaused(false))
                                .await;
                        }
                    }
                    "retry" => {
                        let _ = st_act.cmd.send(EngineCommand::RetryNow).await;
                    }
                    "adjustOffset" => {
                        let delta = act.delta_ms.clamp(-2000, 2000);
                        let _ = st_act.cmd.send(EngineCommand::AdjustOffsetMs(delta)).await;
                    }
                    "resetOffset" => {
                        let _ = st_act.cmd.send(EngineCommand::ResetOffset).await;
                    }
                    _ => {}
                }
            }
        });

        #[cfg(desktop)]
        {
            // 启动桌面音频采集并绑定设备热插拔回调
            let app_hot = app.handle().clone();
            let st_hot = state.clone();
            tauri::async_runtime::spawn(async move {
                let _ = restart_capture(&app_hot, st_hot, false, false).await;
            });

            // 启动 Windows SMTC 监听线程
            let smtc_tx = cmd_tx.clone();
            let stop_smtc = watch_media_session(move |info| {
                let _ = smtc_tx.blocking_send(EngineCommand::MediaSession(info));
            });
            app.manage(SmtcWatchHolder(Mutex::new(Some(stop_smtc))));
        }

        #[cfg(mobile)]
        {
            // 绑定移动端原生音频通道、媒体会话、悬浮窗状态同步与诊断事件，授权后自动开始监听
            let app_mob = app.handle().clone();
            let st_mob = state.clone();
            let ext_audio = external_audio;
            let media_tx = cmd_tx.clone();
            tauri::async_runtime::spawn(async move {
                let on_media: Arc<dyn Fn(Option<audio_capture::MediaSessionInfo>) + Send + Sync> =
                    Arc::new(move |info| {
                        let _ = media_tx.try_send(EngineCommand::MediaSession(info));
                    });
                let app_aux = app_mob.clone();
                let st_aux = st_mob.clone();
                let on_aux: Arc<dyn Fn(MobileAuxEvent) + Send + Sync> = Arc::new(move |ev| {
                    match ev {
                        MobileAuxEvent::OverlayState { active, reason } => {
                            logging::record_diagnostic(
                                "overlay",
                                &format!("state active={active} reason={reason}"),
                            );
                            let mut changed = false;
                            {
                                let mut s = st_aux.settings.lock().unwrap();
                                if s.mobile_overlay_enabled != active {
                                    s.mobile_overlay_enabled = active;
                                    changed = true;
                                }
                            }
                            if changed {
                                st_aux.save_settings();
                                push_state(&app_aux, &st_aux);
                            }
                        }
                        MobileAuxEvent::OverlayAction { action, delta_ms } => {
                            logging::record_diagnostic(
                                "overlay",
                                &format!("action={action} delta={delta_ms}"),
                            );
                            if action == "liveActivityEnded" {
                                st_aux.settings.lock().unwrap().live_activity_enabled = false;
                                st_aux.save_settings();
                                push_state(&app_aux, &st_aux);
                                return;
                            }
                            let app_c = app_aux.clone();
                            let st_c = st_aux.clone();
                            tauri::async_runtime::spawn(async move {
                                match action.as_str() {
                                    "togglePause" => {
                                        if st_c.is_remote_active() {
                                            let _ = st_c
                                                .peer_client
                                                .lock()
                                                .await
                                                .send_action("togglePause", 0)
                                                .await;
                                        } else {
                                            let next = !st_c.latest.borrow().monitoring_paused;
                                            if next {
                                                let _ = st_c
                                                    .cmd
                                                    .send(EngineCommand::SetMonitoringPaused(true))
                                                    .await;
                                                let _ = restart_capture(
                                                    &app_c,
                                                    st_c.clone(),
                                                    true,
                                                    true,
                                                )
                                                .await;
                                            } else {
                                                let _ = restart_capture(
                                                    &app_c,
                                                    st_c.clone(),
                                                    false,
                                                    true,
                                                )
                                                .await;
                                                let _ = st_c
                                                    .cmd
                                                    .send(EngineCommand::SetMonitoringPaused(false))
                                                    .await;
                                            }
                                        }
                                    }
                                    "retry" => {
                                        if st_c.is_remote_active() {
                                            let _ = st_c
                                                .peer_client
                                                .lock()
                                                .await
                                                .send_action("retry", 0)
                                                .await;
                                        } else {
                                            let _ = st_c.cmd.send(EngineCommand::RetryNow).await;
                                        }
                                    }
                                    "adjustOffset" => {
                                        let delta = delta_ms.clamp(-2000, 2000);
                                        if st_c.is_remote_active() {
                                            let _ = st_c
                                                .peer_client
                                                .lock()
                                                .await
                                                .send_action("adjustOffset", delta)
                                                .await;
                                        } else {
                                            let _ = st_c
                                                .cmd
                                                .send(EngineCommand::AdjustOffsetMs(delta))
                                                .await;
                                        }
                                    }
                                    "cycleLayout" => {
                                        let next = {
                                            let s = st_c.settings.lock().unwrap();
                                            match s.layout {
                                                LayoutMode::Multi => LayoutMode::Compact,
                                                LayoutMode::Compact => LayoutMode::Single,
                                                LayoutMode::Single => LayoutMode::Multi,
                                            }
                                        };
                                        let _ = apply_layout(&app_c, &st_c, next);
                                    }
                                    "cycleOpacity" => {
                                        {
                                            let mut s = st_c.settings.lock().unwrap();
                                            s.opacity = if s.opacity > 0.65 {
                                                0.45
                                            } else if s.opacity > 0.15 {
                                                0.0
                                            } else {
                                                0.88
                                            };
                                        }
                                        st_c.save_settings();
                                        push_state(&app_c, &st_c);
                                    }
                                    "setClickThrough" => {
                                        let locked = delta_ms != 0;
                                        st_c.settings.lock().unwrap().click_through = locked;
                                        st_c.save_settings();
                                        let ov_on =
                                            st_c.settings.lock().unwrap().mobile_overlay_enabled;
                                        if ov_on {
                                            let _ = app_c
                                                .mobile_bridge()
                                                .set_overlay_enabled(true, locked)
                                                .await;
                                        }
                                        push_state(&app_c, &st_c);
                                    }
                                    _ => {}
                                }
                            });
                        }
                        MobileAuxEvent::Diagnostic { category, message } => {
                            if category == "layout" || category == "native" {
                                *st_aux.diag_native.lock().unwrap() = message.clone();
                            }
                            logging::record_diagnostic(&category, &message);
                        }
                    }
                });
                if let Err(err) = app_mob
                    .mobile_bridge()
                    .attach_stream_with_aux(ext_audio, on_media, Some(on_aux))
                    .await
                {
                    log::error!("绑定移动端音频通道失败: {err}");
                }
                if let Ok(perms) = app_mob.mobile_bridge().get_permissions().await {
                    *st_mob.mobile_permissions.lock().unwrap() = perms.clone();
                    #[cfg(target_os = "ios")]
                    {
                        let (want_pip, want_live, click_through) = {
                            let s = st_mob.settings.lock().unwrap();
                            (s.mobile_overlay_enabled, s.live_activity_enabled, s.click_through)
                        };
                        if want_pip && perms.pip_supported {
                            if app_mob
                                .mobile_bridge()
                                .set_overlay_enabled(true, click_through)
                                .await
                                .is_err()
                            {
                                st_mob.settings.lock().unwrap().mobile_overlay_enabled = false;
                                st_mob.save_settings();
                            }
                        }
                        if !want_live || perms.live_activity != "granted" {
                            // 上次被系统终止时，旧活动可能仍显示在锁屏上。
                            let _ = app_mob.mobile_bridge().set_live_activity_enabled(false).await;
                        }
                        if want_live && perms.live_activity != "granted" {
                            st_mob.settings.lock().unwrap().live_activity_enabled = false;
                            st_mob.save_settings();
                        } else if want_live {
                            match app_mob.mobile_bridge().set_live_activity_enabled(true).await {
                                Ok(true) => st_mob.live_started.notify_one(),
                                _ => {
                                    st_mob.settings.lock().unwrap().live_activity_enabled = false;
                                    st_mob.save_settings();
                                }
                            }
                        }
                    }
                    push_state(&app_mob, &st_mob);
                }
                if let Ok(native) = app_mob.mobile_bridge().collect_native_diagnostics().await {
                    if !native.trim().is_empty() && native != "{}" {
                        *st_mob.diag_native.lock().unwrap() = native.clone();
                        logging::record_diagnostic("native", &native);
                    }
                }
                let _ = restart_capture(&app_mob, st_mob.clone(), false, false).await;
            });

            // 移动端原生悬浮窗 / 画中画 / 灵动岛歌词定时同步（同时支持本机独立识曲与接收远程共享）
            let app_ov = app.handle().clone();
            let st_ov = state.clone();
            let mut rx_ov = snap_rx.clone();
            tauri::async_runtime::spawn(async move {
                let mut local_anchor_at = Instant::now();
                let mut last_sent = OverlayLyricPayload::default();
                let mut last_live_refresh: Option<Instant> = None;
                let mut ticker = tokio::time::interval(std::time::Duration::from_millis(250));
                loop {
                    tokio::select! {
                        changed = rx_ov.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            let _ = rx_ov.borrow_and_update();
                            local_anchor_at = Instant::now();
                        }
                        // 快速关开时内容可能相同，新活动仍需立即收到当前句。
                        _ = st_ov.live_started.notified() => last_live_refresh = None,
                        _ = ticker.tick() => {}
                    }
                    let (overlay_on, live_on, show_trans, layout, opacity, theme, click_through) = {
                        let s = st_ov.settings.lock().unwrap();
                        (
                            s.mobile_overlay_enabled,
                            s.live_activity_enabled,
                            s.show_translation,
                            s.layout,
                            s.opacity,
                            s.theme,
                            s.click_through,
                        )
                    };
                    if !live_on {
                        last_live_refresh = None;
                    }
                    if !overlay_on && !live_on {
                        continue;
                    }
                    let (snap, _) = st_ov.effective_snapshot_and_palette();
                    let pos = if st_ov.is_remote_active() || snap.playback_paused || snap.monitoring_paused {
                        snap.position_secs.unwrap_or(0.0)
                    } else {
                        snap.position_secs.unwrap_or(0.0)
                            + snap.rate * local_anchor_at.elapsed().as_secs_f64()
                    };
                    let mut payload = compute_overlay_payload(
                        &snap,
                        pos.max(0.0),
                        show_trans,
                        layout,
                        opacity,
                        theme,
                        click_through,
                        live_on,
                    );
                    // 长间奏和暂停时内容可能完全相同，仍需让系统知道本次活动有效。
                    // 暂停时只保留活动续期，距离系统过期仍留五秒余量。
                    let refresh_interval = if payload.playing { 6 } else { 9 };
                    let refresh = live_on && last_live_refresh.is_none_or(|t| t.elapsed().as_secs() >= refresh_interval);
                    // 跨句、暂停、换歌立即提交，仅合并同一句的进度变化。
                    if live_on && last_sent.line_id == payload.line_id && last_sent.playing == payload.playing
                        && last_live_refresh.is_some_and(|t| t.elapsed().as_millis() < 620)
                    {
                        payload.line_progress_pct = last_sent.line_progress_pct;
                    }
                    if live_on && (last_sent.line_id != payload.line_id || last_live_refresh.is_none()) {
                        let lag = snap.lyrics.as_ref().and_then(|l| l.line_at(pos).map(|i| pos - l.synced[i].time));
                        log::info!("[LIVE] line={} pos={pos:.2} lineAgeMs={:?}", payload.line_id, lag.map(|d| (d * 1000.) as i64));
                    }
                    if payload != last_sent || refresh {
                        if app_ov
                            .mobile_bridge()
                            .update_overlay_lyric(&payload)
                            .await
                            .is_ok()
                        {
                            if live_on {
                                last_live_refresh = Some(Instant::now());
                            }
                            last_sent = payload;
                        }
                    }
                }
            });
        }

        // 监听引擎快照，提取封面主色并推送给前端与已连接远程设备
        let handle = app.handle().clone();
        let st_watch = state.clone();
        let mut rx = snap_rx;
        tauri::async_runtime::spawn(async move {
            let mut last_cover: Option<String> = None;
            #[cfg(desktop)]
            let mut last_paused = false;
            let http = reqwest::Client::new();
            while rx.changed().await.is_ok() {
                let snap = rx.borrow_and_update().clone();
                #[cfg(desktop)]
                if snap.monitoring_paused != last_paused {
                    last_paused = snap.monitoring_paused;
                    let _ = rebuild_tray_menu(&handle, &st_watch);
                }
                let cover = snap.track.as_ref().and_then(|t| t.cover_url.clone());
                if cover != last_cover {
                    last_cover = cover.clone();
                    *st_watch.palette.lock().unwrap() = None;
                    if let Some(url) = cover {
                        let h2 = handle.clone();
                        let s2 = st_watch.clone();
                        let client = http.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Some(pal) = palette::extract_from_url(&client, &url).await {
                                let still_same = s2
                                    .latest
                                    .borrow()
                                    .track
                                    .as_ref()
                                    .and_then(|t| t.cover_url.clone())
                                    == Some(url);
                                if still_same {
                                    *s2.palette.lock().unwrap() = Some(pal);
                                    push_state(&h2, &s2);
                                }
                            }
                        });
                    }
                }
                push_state(&handle, &st_watch);
            }
        });

        #[cfg(desktop)]
        {
            setup_tray(app.handle(), &state)?;
            let _ = register_all_shortcuts(app.handle(), &state);

            if let Some(w) = main_window(app.handle()) {
                let _ = w.set_always_on_top(settings.always_on_top);
                apply_layout_geometry(&w, &settings, settings.layout);
                apply_desktop_backdrop(app.handle(), &state);
                if settings.click_through {
                    let _ = w.set_ignore_cursor_events(true);
                }
            }
        }

        Ok(())
    });

    #[cfg(desktop)]
    let builder = builder.on_window_event(|window, event| {
        let Some(state) = window.app_handle().try_state::<Arc<AppState>>() else {
            return;
        };
        match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                // 关闭按钮隐藏至托盘，保持后台持续识曲
                api.prevent_close();
                let _ = window.hide();
            }
            tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                if *state.modal_expanded.lock().unwrap() {
                    return;
                }
                if let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) {
                    if size.width >= 200 && size.height >= 60 {
                        let mut s = state.settings.lock().unwrap();
                        let layout = s.layout;
                        s.set_bounds_for(
                            layout,
                            WindowBounds {
                                x: pos.x,
                                y: pos.y,
                                width: size.width,
                                height: size.height,
                            },
                        );
                        drop(s);
                        state.save_settings();
                    }
                }
            }
            _ => {}
        }
    });

    builder
        .invoke_handler(tauri::generate_handler![
            get_ui_state,
            toggle_monitoring_paused,
            retry_recognition,
            adjust_offset,
            reset_offset,
            set_capture_mode,
            set_audio_device,
            refresh_audio_devices,
            set_layout,
            set_theme,
            set_appearance,
            set_lyrics_options,
            set_hold_lyrics_until_next_track,
            set_netease_recognition,
            set_always_on_top,
            set_click_through,
            set_launch_at_startup,
            update_shortcuts,
            set_modal_expanded,
            get_companion_status,
            set_companion_enabled,
            refresh_companion_token,
            set_companion_host,
            set_relay_enabled,
            refresh_relay_code,
            list_discovered_peers,
            connect_remote_peer,
            disconnect_remote_peer,
            get_mobile_permissions,
            request_mobile_permission,
            set_mobile_overlay,
            set_live_activity,
            report_client_diag,
            export_diagnostic_report,
            send_diagnostics,
            list_history,
            delete_history_item,
            clear_history,
            clear_lyrics_cache,
            open_log_folder,
            get_update_status,
            check_for_updates,
            download_update,
            cancel_update,
            apply_update,
            set_auto_check_updates,
        ])
        .run(tauri::generate_context!())
        .expect("启动 OKayLyric 失败");
}
