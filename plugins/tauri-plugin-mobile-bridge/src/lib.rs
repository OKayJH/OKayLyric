//! OKayLyric 移动端原生桥接插件。
//!
//! 统一封装 Android（AudioRecord / AudioPlaybackCapture / MediaSession / 系统悬浮窗）与
//! iOS（AVAudioEngine / Apple Music 媒体读取 / 画中画悬浮歌词）原生能力，
//! 通过 Tauri `Channel` 将 PCM 音频流与媒体会话送入共享 Rust 核心。

use std::sync::Arc;
use std::time::Instant;

use audio_capture::{ExternalAudioHandle, MediaSessionInfo};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{Manager, Runtime};

#[cfg(mobile)]
use tauri::ipc::{Channel, InvokeResponseBody};
#[cfg(mobile)]
use tauri::plugin::PluginHandle;

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "com.okayjh.okaylyric.mobilebridge";
#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_mobile_bridge);

/// 移动端权限与平台能力快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MobilePermissions {
    /// "granted" | "denied" | "prompt" | "unsupported"
    pub microphone: String,
    pub overlay: String,
    pub media_listener: String,
    pub apple_music: String,
    pub playback_capture_supported: bool,
    pub playback_capture_granted: bool,
    pub pip_supported: bool,
    pub live_activity: String,
}

/// Android 原生拉起系统 APK 安装器结果。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InstallApkResult {
    pub started: bool,
    pub needs_permission: bool,
}

fn default_overlay_layout() -> String {
    "multi".to_string()
}

fn default_overlay_opacity_pct() -> u8 {
    88
}

fn default_overlay_theme() -> String {
    "frost-light".to_string()
}

/// 推送给移动端原生悬浮窗或画中画画面的歌词快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayLyricPayload {
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub cover_url: String,
    #[serde(default)]
    pub prev_line: String,
    pub current_line: String,
    pub next_line: String,
    pub translation: String,
    #[serde(default)]
    pub line_id: u32,
    #[serde(default)]
    pub line_progress_pct: u8,
    pub playing: bool,
    pub state: String,
    #[serde(default = "default_overlay_layout")]
    pub layout: String,
    #[serde(default = "default_overlay_opacity_pct")]
    pub opacity_pct: u8,
    #[serde(default = "default_overlay_theme")]
    pub theme: String,
    #[serde(default)]
    pub click_through: bool,
}

impl Default for OverlayLyricPayload {
    fn default() -> Self {
        Self {
            title: String::new(),
            artist: String::new(),
            cover_url: String::new(),
            prev_line: String::new(),
            current_line: String::new(),
            next_line: String::new(),
            translation: String::new(),
            line_id: 0,
            line_progress_pct: 0,
            playing: false,
            state: String::new(),
            layout: default_overlay_layout(),
            opacity_pct: default_overlay_opacity_pct(),
            theme: default_overlay_theme(),
            click_through: false,
        }
    }
}

/// 移动端原生侧通过 `Channel` 上报的事件格式。
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum MobileNativeEvent {
    #[serde(rename_all = "camelCase")]
    AudioChunk {
        encoding: String,
        data: String,
        sample_rate: u32,
        channels: u16,
        #[serde(default = "default_true")]
        is_microphone: bool,
    },
    #[serde(rename_all = "camelCase")]
    MediaSession {
        active: bool,
        #[serde(default)]
        title: String,
        #[serde(default)]
        artist: String,
        #[serde(default)]
        album: Option<String>,
        #[serde(default)]
        app_id: String,
        #[serde(default)]
        duration_secs: Option<f64>,
        #[serde(default)]
        position_secs: Option<f64>,
        #[serde(default)]
        playing: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    CaptureStatus {
        running: bool,
        #[serde(default)]
        mode: String,
        #[serde(default)]
        device_name: String,
        #[serde(default)]
        error: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    OverlayState {
        active: bool,
        #[serde(default)]
        reason: String,
    },
    #[serde(rename_all = "camelCase")]
    OverlayAction {
        action: String,
        #[serde(default)]
        delta_ms: i64,
    },
    #[serde(rename_all = "camelCase")]
    Diagnostic {
        #[serde(default)]
        category: String,
        #[serde(default)]
        message: String,
    },
}

/// 移动端原生侧除音频与媒体会话外的扩展回调事件（悬浮窗状态同步、悬浮工具栏操作、真机诊断日志）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MobileAuxEvent {
    OverlayState { active: bool, reason: String },
    OverlayAction { action: String, delta_ms: i64 },
    Diagnostic { category: String, message: String },
}

fn default_true() -> bool {
    true
}

/// 解码原生层上报的 Base64 PCM 音频块并写入跨平台外部采集缓冲区。
pub fn decode_and_push_pcm(
    audio: &ExternalAudioHandle,
    encoding: &str,
    data_b64: &str,
    sample_rate: u32,
    channels: u16,
    is_microphone: bool,
) -> Result<usize, String> {
    let raw = BASE64
        .decode(data_b64.as_bytes())
        .map_err(|err| format!("音频块解码失败: {err}"))?;
    match encoding {
        "pcm16" => {
            let (chunks, _) = raw.as_chunks::<2>();
            let samples: Vec<i16> = chunks
                .iter()
                .map(|pair| i16::from_le_bytes(*pair))
                .collect();
            let count = samples.len();
            audio.push_pcm_i16(&samples, sample_rate, channels, is_microphone);
            Ok(count)
        }
        "f32" => {
            let (chunks, _) = raw.as_chunks::<4>();
            let samples: Vec<f32> = chunks
                .iter()
                .map(|quad| f32::from_le_bytes(*quad))
                .collect();
            let count = samples.len();
            audio.push_pcm_f32(&samples, sample_rate, channels, is_microphone);
            Ok(count)
        }
        other => Err(format!("不支持的音频编码格式: {other}")),
    }
}

/// 将单条移动端原生事件路由到外部音频缓冲或媒体会话回调。
pub fn dispatch_native_event(
    event: MobileNativeEvent,
    audio: &ExternalAudioHandle,
    on_media: &(dyn Fn(Option<MediaSessionInfo>) + Send + Sync),
) {
    dispatch_native_event_with_aux(event, audio, on_media, None);
}

/// 将单条移动端原生事件路由到音频缓冲、媒体会话以及扩展悬浮窗/诊断回调。
pub fn dispatch_native_event_with_aux(
    event: MobileNativeEvent,
    audio: &ExternalAudioHandle,
    on_media: &(dyn Fn(Option<MediaSessionInfo>) + Send + Sync),
    on_aux: Option<&(dyn Fn(MobileAuxEvent) + Send + Sync)>,
) {
    match event {
        MobileNativeEvent::AudioChunk {
            encoding,
            data,
            sample_rate,
            channels,
            is_microphone,
        } => {
            if let Err(err) =
                decode_and_push_pcm(audio, &encoding, &data, sample_rate, channels, is_microphone)
            {
                log::warn!("处理移动端音频块失败: {err}");
            }
        }
        MobileNativeEvent::MediaSession {
            active,
            title,
            artist,
            album,
            app_id,
            duration_secs,
            position_secs,
            playing,
        } => {
            if !active || title.trim().is_empty() {
                on_media(None);
            } else {
                on_media(Some(MediaSessionInfo {
                    title,
                    artist,
                    album: album.filter(|s| !s.trim().is_empty()),
                    app_id,
                    duration_secs,
                    position_secs,
                    playing,
                    sampled_at: Instant::now(),
                }));
            }
        }
        MobileNativeEvent::CaptureStatus {
            running,
            mode,
            device_name,
            error,
        } => {
            let is_mic = mode != "system-loopback";
            if !device_name.trim().is_empty() {
                let dev_id = if is_mic {
                    "mobile-mic".to_string()
                } else {
                    "mobile-playback".to_string()
                };
                audio.set_device_meta(dev_id, device_name, false, is_mic);
            }
            if let Some(err_msg) = error.filter(|s| !s.trim().is_empty()) {
                audio.set_error(err_msg);
            } else if running {
                audio.clear_error();
            }
        }
        MobileNativeEvent::OverlayState { active, reason } => {
            if let Some(cb) = on_aux {
                cb(MobileAuxEvent::OverlayState { active, reason });
            }
        }
        MobileNativeEvent::OverlayAction { action, delta_ms } => {
            if let Some(cb) = on_aux {
                cb(MobileAuxEvent::OverlayAction { action, delta_ms });
            }
        }
        MobileNativeEvent::Diagnostic { category, message } => {
            if let Some(cb) = on_aux {
                cb(MobileAuxEvent::Diagnostic { category, message });
            }
        }
    }
}

/// 移动端桥接插件句柄，由插件初始化时注册为 Tauri 全局状态。
pub struct MobileBridge<R: Runtime> {
    #[cfg(not(mobile))]
    marker: std::marker::PhantomData<fn() -> R>,
    #[cfg(mobile)]
    handle: PluginHandle<R>,
}

impl<R: Runtime> MobileBridge<R> {
    /// 绑定音频流、媒体会话与悬浮窗/诊断扩展事件通道（仅移动端有效）。
    #[cfg(mobile)]
    pub async fn attach_stream_with_aux(
        &self,
        audio: ExternalAudioHandle,
        on_media: Arc<dyn Fn(Option<MediaSessionInfo>) + Send + Sync>,
        on_aux: Option<Arc<dyn Fn(MobileAuxEvent) + Send + Sync>>,
    ) -> Result<(), String> {
        let channel = Channel::<serde_json::Value>::new(move |body| {
            if let InvokeResponseBody::Json(raw) = body {
                match serde_json::from_str::<MobileNativeEvent>(&raw) {
                    Ok(ev) => dispatch_native_event_with_aux(
                        ev,
                        &audio,
                        on_media.as_ref(),
                        on_aux.as_deref(),
                    ),
                    Err(err) => log::debug!("忽略无法解析的移动端事件: {err}"),
                }
            }
            Ok(())
        });

        let payload = serde_json::json!({ "handler": channel });
        let _: serde_json::Value = self
            .handle
            .run_mobile_plugin_async("registerEventChannel", payload)
            .await
            .map_err(|err| format!("注册移动端音频通道失败: {err}"))?;
        Ok(())
    }

    #[cfg(not(mobile))]
    pub async fn attach_stream_with_aux(
        &self,
        audio: ExternalAudioHandle,
        on_media: Arc<dyn Fn(Option<MediaSessionInfo>) + Send + Sync>,
        on_aux: Option<Arc<dyn Fn(MobileAuxEvent) + Send + Sync>>,
    ) -> Result<(), String> {
        let _ = (audio, on_media, on_aux);
        Ok(())
    }

    /// 绑定音频流与媒体会话事件通道（仅移动端有效）。
    pub async fn attach_stream(
        &self,
        audio: ExternalAudioHandle,
        on_media: Arc<dyn Fn(Option<MediaSessionInfo>) + Send + Sync>,
    ) -> Result<(), String> {
        self.attach_stream_with_aux(audio, on_media, None).await
    }

    /// 启动移动端音频采集（`auto` / `system-loopback` / `microphone`）。
    #[cfg(mobile)]
    pub async fn start_capture(&self, mode: &str) -> Result<(), String> {
        let _: serde_json::Value = self
            .handle
            .run_mobile_plugin_async("startCapture", serde_json::json!({ "mode": mode }))
            .await
            .map_err(|err| format!("启动移动端采集失败: {err}"))?;
        Ok(())
    }

    #[cfg(not(mobile))]
    pub async fn start_capture(&self, mode: &str) -> Result<(), String> {
        let _ = mode;
        Ok(())
    }

    /// 停止移动端音频采集与后台通知服务。
    #[cfg(mobile)]
    pub async fn stop_capture(&self) -> Result<(), String> {
        let _: serde_json::Value = self
            .handle
            .run_mobile_plugin_async("stopCapture", serde_json::json!({}))
            .await
            .map_err(|err| format!("停止移动端采集失败: {err}"))?;
        Ok(())
    }

    #[cfg(not(mobile))]
    pub async fn stop_capture(&self) -> Result<(), String> {
        Ok(())
    }

    /// 开启或关闭移动端系统悬浮窗（Android）或画中画悬浮歌词（iOS）。
    #[cfg(mobile)]
    pub async fn set_overlay_enabled(
        &self,
        enabled: bool,
        click_through: bool,
    ) -> Result<(), String> {
        let _: serde_json::Value = self
            .handle
            .run_mobile_plugin_async(
                "setOverlayEnabled",
                serde_json::json!({ "enabled": enabled, "clickThrough": click_through }),
            )
            .await
            .map_err(|err| format!("切换悬浮歌词失败: {err}"))?;
        Ok(())
    }

    #[cfg(not(mobile))]
    pub async fn set_overlay_enabled(
        &self,
        enabled: bool,
        click_through: bool,
    ) -> Result<(), String> {
        let _ = (enabled, click_through);
        Ok(())
    }

    /// 更新原生悬浮窗 / 画中画歌词文本。
    #[cfg(mobile)]
    pub async fn update_overlay_lyric(&self, payload: &OverlayLyricPayload) -> Result<(), String> {
        let _: serde_json::Value = self
            .handle
            .run_mobile_plugin_async("updateOverlayLyric", payload)
            .await
            .map_err(|err| format!("刷新悬浮歌词失败: {err}"))?;
        Ok(())
    }

    #[cfg(not(mobile))]
    pub async fn update_overlay_lyric(&self, payload: &OverlayLyricPayload) -> Result<(), String> {
        let _ = payload;
        Ok(())
    }

    /// 开启或关闭 iOS 灵动岛与锁屏实时活动歌词（仅 iOS 16.2+ 有效）。
    #[cfg(target_os = "ios")]
    pub async fn set_live_activity_enabled(&self, enabled: bool) -> Result<bool, String> {
        let val: serde_json::Value = self
            .handle
            .run_mobile_plugin_async(
                "setLiveActivityEnabled",
                serde_json::json!({ "enabled": enabled }),
            )
            .await
            .map_err(|err| format!("切换灵动岛实时歌词失败: {err}"))?;
        Ok(val
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(enabled))
    }

    #[cfg(not(target_os = "ios"))]
    pub async fn set_live_activity_enabled(&self, enabled: bool) -> Result<bool, String> {
        let _ = enabled;
        Ok(false)
    }

    #[cfg(target_os = "ios")]
    pub async fn send_diagnostics(&self, text: &str, share: bool) -> Result<bool, String> {
        let result: serde_json::Value = self.handle
            .run_mobile_plugin_async("sendDiagnostics", serde_json::json!({ "text": text, "share": share }))
            .await
            .map_err(|err| err.to_string())?;
        result.get("sent").and_then(|v| v.as_bool()).ok_or_else(|| "日志操作未完成".into())
    }

    /// 采集移动端原生窗口尺寸、安全区与音频会话实时诊断信息。
    #[cfg(mobile)]
    pub async fn collect_native_diagnostics(&self) -> Result<String, String> {
        let val: serde_json::Value = self
            .handle
            .run_mobile_plugin_async("collectDiagnostics", serde_json::json!({}))
            .await
            .map_err(|err| format!("采集移动端诊断信息失败: {err}"))?;
        Ok(val.to_string())
    }

    #[cfg(not(mobile))]
    pub async fn collect_native_diagnostics(&self) -> Result<String, String> {
        Ok("{}".to_string())
    }

    /// 查询移动端各项系统权限状态。
    #[cfg(mobile)]
    pub async fn get_permissions(&self) -> Result<MobilePermissions, String> {
        self.handle
            .run_mobile_plugin_async("getPermissions", serde_json::json!({}))
            .await
            .map_err(|err| format!("查询移动端权限失败: {err}"))
    }

    #[cfg(not(mobile))]
    pub async fn get_permissions(&self) -> Result<MobilePermissions, String> {
        Ok(MobilePermissions {
            microphone: "unsupported".to_string(),
            overlay: "unsupported".to_string(),
            media_listener: "unsupported".to_string(),
            apple_music: "unsupported".to_string(),
            playback_capture_supported: false,
            playback_capture_granted: false,
            pip_supported: false,
            live_activity: "unsupported".to_string(),
        })
    }

    /// 触发移动端单项系统权限申请或跳转对应系统设置页。
    #[cfg(mobile)]
    pub async fn request_permission(&self, kind: &str) -> Result<MobilePermissions, String> {
        self.handle
            .run_mobile_plugin_async("requestPermission", serde_json::json!({ "kind": kind }))
            .await
            .map_err(|err| format!("申请移动端权限失败: {err}"))
    }

    #[cfg(not(mobile))]
    pub async fn request_permission(&self, kind: &str) -> Result<MobilePermissions, String> {
        let _ = kind;
        self.get_permissions().await
    }

    /// 调起 Android 系统安装器覆盖安装本地已校验的 APK 更新包。
    #[cfg(target_os = "android")]
    pub async fn install_apk(&self, path: &str) -> Result<InstallApkResult, String> {
        self.handle
            .run_mobile_plugin_async("installApk", serde_json::json!({ "path": path }))
            .await
            .map_err(|err| format!("调起系统安装器失败: {err}"))
    }

    #[cfg(not(target_os = "android"))]
    pub async fn install_apk(&self, path: &str) -> Result<InstallApkResult, String> {
        let _ = path;
        Err("当前系统不支持应用内安装 APK".to_string())
    }
}

/// 便捷扩展接口，允许任意 `AppHandle` / `App` 直接读取 `MobileBridge`。
pub trait MobileBridgeExt<R: Runtime> {
    fn mobile_bridge(&self) -> &MobileBridge<R>;
}

impl<R: Runtime, T: Manager<R>> MobileBridgeExt<R> for T {
    fn mobile_bridge(&self) -> &MobileBridge<R> {
        self.state::<MobileBridge<R>>().inner()
    }
}

/// 初始化移动端桥接插件。
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("mobile-bridge")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "MobileBridgePlugin")?;
            #[cfg(target_os = "ios")]
            let handle = api.register_ios_plugin(init_plugin_mobile_bridge)?;
            #[cfg(not(mobile))]
            let _ = api;

            app.manage(MobileBridge::<R> {
                #[cfg(not(mobile))]
                marker: std::marker::PhantomData,
                #[cfg(mobile)]
                handle,
            });
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn decodes_base64_pcm16_and_f32_into_external_audio() {
        let audio = ExternalAudioHandle::new(16_000, 1, true);
        let mut bytes = Vec::with_capacity(1600 * 2);
        for idx in 0..1600usize {
            let val =
                ((2.0 * std::f32::consts::PI * 440.0 * idx as f32 / 16_000.0).sin() * 14000.0)
                    as i16;
            bytes.extend_from_slice(&val.to_le_bytes());
        }
        let encoded = BASE64.encode(&bytes);
        let written = decode_and_push_pcm(&audio, "pcm16", &encoded, 16_000, 1, true).unwrap();
        assert_eq!(written, 1600);
        let clip = audio.source().latest(0.1).unwrap();
        assert!(clip.rms() > 0.05);

        let mut f32_bytes = Vec::with_capacity(800 * 4);
        for idx in 0..800usize {
            let val = (2.0 * std::f32::consts::PI * 880.0 * idx as f32 / 16_000.0).sin() * 0.4;
            f32_bytes.extend_from_slice(&val.to_le_bytes());
        }
        let encoded_f32 = BASE64.encode(&f32_bytes);
        let written_f32 =
            decode_and_push_pcm(&audio, "f32", &encoded_f32, 16_000, 1, false).unwrap();
        assert_eq!(written_f32, 800);
    }

    #[test]
    fn dispatches_media_session_and_status_events() {
        let audio = ExternalAudioHandle::new(16_000, 1, true);
        let captured = Arc::new(Mutex::new(None::<MediaSessionInfo>));
        let captured_clone = captured.clone();
        let on_media = move |info: Option<MediaSessionInfo>| {
            *captured_clone.lock().unwrap() = info;
        };

        let media_json = r#"{
            "type": "mediaSession",
            "active": true,
            "title": "晴天",
            "artist": "周杰伦",
            "album": "叶惠美",
            "appId": "com.netease.cloudmusic",
            "durationSecs": 269.0,
            "positionSecs": 42.5,
            "playing": true
        }"#;
        let ev: MobileNativeEvent = serde_json::from_str(media_json).unwrap();
        dispatch_native_event(ev, &audio, &on_media);
        let guard = captured.lock().unwrap();
        let info = guard.as_ref().expect("media session parsed");
        assert_eq!(info.title, "晴天");
        assert_eq!(info.artist, "周杰伦");
        assert_eq!(info.position_secs, Some(42.5));
        drop(guard);

        let status_json = r#"{
            "type": "captureStatus",
            "running": false,
            "mode": "microphone",
            "deviceName": "手机麦克风",
            "error": "请先授予麦克风权限"
        }"#;
        let status_ev: MobileNativeEvent = serde_json::from_str(status_json).unwrap();
        dispatch_native_event(status_ev, &audio, &on_media);
        assert_eq!(
            audio.source().error().as_deref(),
            Some("请先授予麦克风权限")
        );

        let aux_seen = Arc::new(Mutex::new(Vec::<MobileAuxEvent>::new()));
        let aux_clone = aux_seen.clone();
        let on_aux = move |ev: MobileAuxEvent| {
            aux_clone.lock().unwrap().push(ev);
        };
        let ov_ev: MobileNativeEvent = serde_json::from_str(
            r#"{"type":"overlayState","active":false,"reason":"pip_stopped"}"#,
        )
        .unwrap();
        dispatch_native_event_with_aux(ov_ev, &audio, &on_media, Some(&on_aux));
        let act_ev: MobileNativeEvent = serde_json::from_str(
            r#"{"type":"overlayAction","action":"adjustOffset","deltaMs":-100}"#,
        )
        .unwrap();
        dispatch_native_event_with_aux(act_ev, &audio, &on_media, Some(&on_aux));
        let diag_ev: MobileNativeEvent = serde_json::from_str(
            r#"{"type":"diagnostic","category":"layout","message":"webview=393x852"}"#,
        )
        .unwrap();
        dispatch_native_event_with_aux(diag_ev, &audio, &on_media, Some(&on_aux));

        let seen = aux_seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(
            seen[0],
            MobileAuxEvent::OverlayState {
                active: false,
                reason: "pip_stopped".into()
            }
        );
        assert_eq!(
            seen[1],
            MobileAuxEvent::OverlayAction {
                action: "adjustOffset".into(),
                delta_ms: -100
            }
        );
    }
}
