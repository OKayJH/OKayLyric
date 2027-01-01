//! 应用偏好设置、多屏窗口位置与自定义快捷键持久化。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sync_engine::CaptureMode;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutMode {
    Single,
    Compact,
    #[default]
    Multi,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeMode {
    /// 深色封面流光磨砂底。
    Ambient,
    /// 浅色磨砂玻璃（默认），适配浅色壁纸与文档场景。
    #[default]
    FrostLight,
    /// 极净无底悬浮歌词（悬停才显现控制底板）。
    Minimal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShortcutSettings {
    pub toggle_window: String,
    pub toggle_pause: String,
    pub toggle_click_through: String,
    pub offset_minus: String,
    pub offset_plus: String,
}

impl Default for ShortcutSettings {
    fn default() -> Self {
        Self {
            toggle_window: "Ctrl+Alt+L".to_string(),
            toggle_pause: "Ctrl+Alt+P".to_string(),
            toggle_click_through: "Ctrl+Alt+K".to_string(),
            offset_minus: "Ctrl+Alt+Left".to_string(),
            offset_plus: "Ctrl+Alt+Right".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    pub audio_mode: CaptureMode,
    pub playback_device_id: Option<String>,
    pub microphone_device_id: Option<String>,
    pub layout: LayoutMode,
    pub theme: ThemeMode,
    /// 标记用户是否主动选择过主题；旧版默认写入的深色主题在升级时将一次性迁移为默认浅色磨砂。
    pub theme_customized: bool,
    pub font_family: String,
    pub font_size: u32,
    pub opacity: f32,
    pub show_translation: bool,
    pub auto_translate_missing: bool,
    pub chinese_lyrics_enabled: bool,
    pub netease_recognition_enabled: bool,
    pub hold_lyrics_until_next_track: bool,
    pub always_on_top: bool,
    pub click_through: bool,
    pub launch_at_startup: bool,
    pub auto_check_updates: bool,
    pub companion_enabled: bool,
    pub companion_port: u16,
    pub companion_host: Option<String>,
    pub relay_enabled: bool,
    pub device_name: Option<String>,
    pub mobile_overlay_enabled: bool,
    pub live_activity_enabled: bool,
    pub shortcuts: ShortcutSettings,
    pub multi_bounds: Option<WindowBounds>,
    pub compact_bounds: Option<WindowBounds>,
    pub single_bounds: Option<WindowBounds>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            audio_mode: CaptureMode::Auto,
            playback_device_id: None,
            microphone_device_id: None,
            layout: LayoutMode::Multi,
            theme: ThemeMode::FrostLight,
            theme_customized: false,
            font_family: "default".to_string(),
            font_size: 26,
            opacity: 0.88,
            show_translation: true,
            auto_translate_missing: true,
            chinese_lyrics_enabled: true,
            netease_recognition_enabled: false,
            hold_lyrics_until_next_track: true,
            always_on_top: true,
            click_through: false,
            launch_at_startup: false,
            auto_check_updates: true,
            companion_enabled: false,
            companion_port: 18765,
            companion_host: None,
            relay_enabled: false,
            device_name: None,
            mobile_overlay_enabled: false,
            live_activity_enabled: false,
            shortcuts: ShortcutSettings::default(),
            multi_bounds: None,
            compact_bounds: None,
            single_bounds: None,
        }
    }
}

pub struct AppPaths {
    pub settings_file: PathBuf,
    pub db_file: PathBuf,
    #[cfg_attr(mobile, allow(dead_code))]
    pub log_dir: PathBuf,
    pub log_file: PathBuf,
    pub updates_dir: PathBuf,
}

impl AppPaths {
    /// 解析数据存储目录：桌面端默认 `%APPDATA%\okay\OKayLyric`，移动端使用沙盒应用目录，
    /// 并支持 `OKAYLYRIC_DATA_DIR` 覆盖用于隔离验证。
    /// Android 更新缓存固定落盘在系统 `cacheDir/updates` 下以匹配 `UpdateFileProvider` 授权范围。
    pub fn resolve(app_data_dir: Option<PathBuf>, app_cache_dir: Option<PathBuf>) -> Self {
        let custom_dir = std::env::var("OKAYLYRIC_DATA_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let data_dir = custom_dir
            .clone()
            .unwrap_or_else(|| default_data_dir(app_data_dir));

        let log_dir = data_dir.join("logs");
        #[cfg(target_os = "android")]
        let updates_dir = if custom_dir.is_none() {
            app_cache_dir
                .map(|c| c.join("updates"))
                .unwrap_or_else(|| data_dir.join("files").join("updates"))
        } else {
            data_dir.join("updates")
        };
        #[cfg(not(target_os = "android"))]
        let updates_dir = {
            let _ = app_cache_dir;
            data_dir.join("updates")
        };

        Self {
            settings_file: data_dir.join("settings.json"),
            db_file: data_dir.join("okaylyric.db"),
            log_file: log_dir.join("okaylyric.log"),
            log_dir,
            updates_dir,
        }
    }
}

fn default_data_dir(app_data_dir: Option<PathBuf>) -> PathBuf {
    #[cfg(mobile)]
    {
        if let Some(dir) = app_data_dir {
            return dir;
        }
    }
    #[cfg(not(mobile))]
    {
        let _ = app_data_dir;
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("okay").join("OKayLyric");
        }
    }
    std::env::temp_dir().join("OKayLyric")
}

impl AppSettings {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<AppSettings>(raw.trim_start_matches('\u{feff}')) {
            Ok(mut s) => {
                s.font_size = s.font_size.clamp(16, 44);
                s.opacity = s.opacity.clamp(0.0, 1.0);
                if !s.theme_customized && s.theme == ThemeMode::Ambient {
                    s.theme = ThemeMode::FrostLight;
                }
                s
            }
            Err(err) => {
                log::warn!("读取配置文件失败，已恢复默认值: {err}");
                Self::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, body)?;
        let _ = std::fs::remove_file(path);
        std::fs::rename(tmp, path)
    }

    #[cfg(desktop)]
    pub fn bounds_for(&self, layout: LayoutMode) -> Option<&WindowBounds> {
        match layout {
            LayoutMode::Multi => self.multi_bounds.as_ref(),
            LayoutMode::Compact => self.compact_bounds.as_ref(),
            LayoutMode::Single => self.single_bounds.as_ref(),
        }
    }

    #[cfg(desktop)]
    pub fn set_bounds_for(&mut self, layout: LayoutMode, bounds: WindowBounds) {
        match layout {
            LayoutMode::Multi => self.multi_bounds = Some(bounds),
            LayoutMode::Compact => self.compact_bounds = Some(bounds),
            LayoutMode::Single => self.single_bounds = Some(bounds),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognition_is_opt_in_and_survives_restart() {
        let old: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            serde_json::to_value(old).unwrap()["neteaseRecognitionEnabled"],
            false
        );
        let enabled: AppSettings =
            serde_json::from_str(r#"{"neteaseRecognitionEnabled":true,"chineseLyricsEnabled":false}"#)
                .unwrap();
        let saved = serde_json::to_value(enabled).unwrap();
        assert_eq!(saved["neteaseRecognitionEnabled"], true);
        assert_eq!(saved["chineseLyricsEnabled"], false);
    }

    #[test]
    fn defaults_to_frost_light_and_preserves_zero_opacity_and_legacy_json() {
        let def = AppSettings::default();
        assert_eq!(def.theme, ThemeMode::FrostLight);
        assert!(def.show_translation);
        assert!(def.auto_translate_missing);

        let dir = std::env::temp_dir().join(format!("okaylyric-settings-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");

        // 模拟旧版 0.3.0 配置文件（无 themeCustomized 与 autoTranslateMissing，含 0% 透明度与旧默认 ambient）
        std::fs::write(&file, r#"{"opacity": 0.0, "theme": "ambient"}"#).unwrap();
        let loaded = AppSettings::load(&file);
        assert_eq!(loaded.opacity, 0.0);
        assert_eq!(loaded.theme, ThemeMode::FrostLight);
        assert!(loaded.auto_translate_missing);

        // 用户主动切换深色主题后，必须完整保留用户选择
        std::fs::write(
            &file,
            r#"{"opacity": 0.7, "theme": "ambient", "themeCustomized": true}"#,
        )
        .unwrap();
        let custom = AppSettings::load(&file);
        assert_eq!(custom.theme, ThemeMode::Ambient);
        assert!(custom.theme_customized);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
