//! 跨端在线热更新核心模块：
//! - 双源检查（主源 okayblog.me 清单，备用源 GitHub Releases + 同名 .sha256）；
//! - 严格域名白名单（含逐跳防恶意重定向）、防降级、包体上限与流式 SHA-256 校验；
//! - Windows 桌面端方案 B 无残留原地覆盖：收敛为固定名 `OKayLyric.exe`，自动删除旧版带版本号
//!   EXE 与缓存包，同步刷新开机自启项与桌面/开始菜单快捷方式，失败自动回滚旧版，成功后重启新版；
//! - Android 端流式校验下载 APK 后交由原生 `FileProvider` 拉起系统安装器覆盖升级；
//! - iOS 端支持在线检查新版本与引导下载最新未签名侧载包。

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::redirect::Policy;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

pub const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
const DEFAULT_MANIFEST_URL: &str = "https://okayblog.me/downloads/okaylyric-latest.json";
const DEFAULT_GITHUB_API_URL: &str =
    "https://api.github.com/repos/OKayJH/OKayLyric/releases/latest";
const MAX_REDIRECTS: usize = 5;

const ALLOWED_HOSTS: &[&str] = &[
    "okayblog.me",
    "www.okayblog.me",
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// 单次发布的远端更新包元数据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub download_url: String,
    pub sha256: String,
    pub expected_bytes: u64,
    pub release_notes: String,
    /// `"win-exe"` | `"android-apk"` | `"ios-ipa"`
    pub package_kind: String,
    /// `"okayblog.me"` | `"GitHub Releases"`
    pub source_name: String,
}

/// 推向前端的实时更新状态快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// `"idle"` | `"checking"` | `"available"` | `"latest"` | `"downloading"` | `"ready"` | `"applying"` | `"error"`
    pub stage: String,
    pub current_version: String,
    pub release: Option<UpdateReleaseInfo>,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub percent: i32,
    pub downloaded_path: Option<String>,
    pub error: Option<String>,
    pub can_auto_apply: bool,
}

impl UpdateStatus {
    pub fn initial(current_version: &str, platform: &str) -> Self {
        Self {
            stage: "idle".to_string(),
            current_version: clean_version(current_version),
            release: None,
            received_bytes: 0,
            total_bytes: 0,
            percent: 0,
            downloaded_path: None,
            error: None,
            can_auto_apply: platform != "ios",
        }
    }
}

/// 去除版本号前导 `v` 与预发布后缀，保留主次修订号部分。
pub fn clean_version(raw: &str) -> String {
    let trimmed = raw.trim();
    let no_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    match no_v.find('-') {
        Some(idx) if idx > 0 => no_v[..idx].to_string(),
        _ => no_v.to_string(),
    }
}

pub fn is_valid_semver(ver: &str) -> bool {
    let parts: Vec<&str> = ver.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

pub fn is_valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa: Vec<u64> = clean_version(a)
        .split('.')
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect();
    let pb: Vec<u64> = clean_version(b)
        .split('.')
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect();
    let n = pa.len().max(pb.len());
    for i in 0..n {
        let da = pa.get(i).copied().unwrap_or(0);
        let db = pb.get(i).copied().unwrap_or(0);
        match da.cmp(&db) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    Ordering::Equal
}

pub fn is_allowed_update_url(raw: &str, allow_loopback: bool) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_lc = host.to_ascii_lowercase();
    let scheme_lc = url.scheme().to_ascii_lowercase();

    if host_lc == "127.0.0.1" || host_lc == "localhost" {
        return allow_loopback && (scheme_lc == "http" || scheme_lc == "https");
    }
    if scheme_lc != "https" {
        return false;
    }
    ALLOWED_HOSTS.contains(&host_lc.as_str())
}

pub fn parse_sha256_text(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let trimmed = token.trim();
        if is_valid_sha256_hex(trimmed) {
            return Some(trimmed.to_ascii_lowercase());
        }
    }
    None
}

fn resolve_relative_url(raw: &str, site_origin: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('/') {
        let base = site_origin.trim().trim_end_matches('/');
        let origin = if base.is_empty() {
            "https://okayblog.me"
        } else {
            base
        };
        format!("{origin}{trimmed}")
    } else {
        trimmed.to_string()
    }
}

pub fn sanitize_download_file_name(url_path: &str, version: &str, kind: &str) -> String {
    let ext = match kind {
        "win-exe" => "exe",
        "android-apk" => "apk",
        "ios-ipa" => "ipa",
        _ => "bin",
    };
    let expected_suffix = format!(".{ext}");
    let raw_name = url_path.rsplit('/').next().unwrap_or("").trim();
    let mut cleaned: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while cleaned.starts_with('.') {
        cleaned.remove(0);
    }
    if cleaned.is_empty()
        || cleaned == "."
        || cleaned == ".."
        || cleaned.contains("..")
        || !cleaned.to_ascii_lowercase().ends_with(&expected_suffix)
    {
        return format!("OKayLyric-{version}.{ext}");
    }
    cleaned
}

/// 解析 `okaylyric-latest.json` 清单。
pub fn parse_blog_manifest(
    json_bytes: &[u8],
    platform: &str,
    site_origin: &str,
) -> Result<UpdateReleaseInfo, String> {
    let root: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|_| "更新清单格式无效。".to_string())?;
    let obj = root
        .as_object()
        .ok_or_else(|| "更新清单格式无效。".to_string())?;
    let ver = clean_version(obj.get("version").and_then(|v| v.as_str()).unwrap_or(""));
    if !is_valid_semver(&ver) {
        return Err("更新清单版本号无效。".to_string());
    }
    let files = obj
        .get("files")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "更新清单缺少下载文件列表。".to_string())?;

    let (raw_url, sha, bytes, kind) = match platform {
        "windows" => {
            let u = files
                .get("windowsExeVersioned")
                .or_else(|| files.get("windowsExe"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let s = obj
                .get("windowsExeSha256")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let b = obj
                .get("windowsExeBytes")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            (u, s, b, "win-exe")
        }
        "android" => {
            let u = files
                .get("androidApkVersioned")
                .or_else(|| files.get("androidApk"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let s = obj
                .get("androidApkSha256")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let b = obj
                .get("androidApkBytes")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            (u, s, b, "android-apk")
        }
        "ios" => {
            let u = files
                .get("iosIpaVersioned")
                .or_else(|| files.get("iosIpa"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let s = obj
                .get("iosIpaSha256")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let b = obj
                .get("iosIpaBytes")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            (u, s, b, "ios-ipa")
        }
        _ => return Err("当前系统暂不支持在线更新。".to_string()),
    };

    if raw_url.is_empty() || !is_valid_sha256_hex(sha) || bytes == 0 || bytes > MAX_PACKAGE_BYTES {
        return Err("更新清单不完整或校验字段缺失。".to_string());
    }

    let notes = obj
        .get("notes")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    Ok(UpdateReleaseInfo {
        version: ver,
        download_url: resolve_relative_url(raw_url, site_origin),
        sha256: sha.to_ascii_lowercase(),
        expected_bytes: bytes,
        release_notes: notes,
        package_kind: kind.to_string(),
        source_name: "okayblog.me".to_string(),
    })
}

/// 解析 GitHub Releases API 响应并返回安装包元信息及 `.sha256` 校验文件地址。
pub fn parse_github_release(
    json_bytes: &[u8],
    platform: &str,
) -> Result<(UpdateReleaseInfo, String), String> {
    let root: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|_| "发布信息解析失败。".to_string())?;
    let obj = root
        .as_object()
        .ok_or_else(|| "发布信息解析失败。".to_string())?;
    let ver = clean_version(obj.get("tag_name").and_then(|v| v.as_str()).unwrap_or(""));
    if !is_valid_semver(&ver) {
        return Err("发布版本号格式无效。".to_string());
    }

    let (suffix, kind) = match platform {
        "windows" => ("-windows-x64.exe", "win-exe"),
        "android" => ("-android-arm64.apk", "android-apk"),
        "ios" => ("-ios-unsigned.ipa", "ios-ipa"),
        _ => return Err("当前系统暂不支持在线更新。".to_string()),
    };

    let assets = obj
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "发布信息缺少安装包列表。".to_string())?;

    let mut matched: Option<(String, String, u64)> = None;
    for asset in assets {
        let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if name.to_ascii_lowercase().ends_with(suffix) {
            let url = asset
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let size = asset.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            if !url.is_empty() && size > 0 && size <= MAX_PACKAGE_BYTES {
                matched = Some((name.to_string(), url.to_string(), size));
                break;
            }
        }
    }

    let (asset_name, download_url, expected_bytes) =
        matched.ok_or_else(|| "未在发布中找到适配当前平台的更新包。".to_string())?;

    let sha_name = format!("{asset_name}.sha256");
    let sha_url = assets
        .iter()
        .find_map(|asset| {
            let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.eq_ignore_ascii_case(&sha_name) {
                asset
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
            } else {
                None
            }
        })
        .unwrap_or_default();

    let notes = obj
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    Ok((
        UpdateReleaseInfo {
            version: ver,
            download_url,
            sha256: String::new(),
            expected_bytes,
            release_notes: notes,
            package_kind: kind.to_string(),
            source_name: "GitHub Releases".to_string(),
        },
        sha_url,
    ))
}

fn default_manifest_url() -> (String, bool) {
    if let Ok(env_url) = std::env::var("OKAYLYRIC_UPDATE_MANIFEST_URL") {
        let trimmed = env_url.trim().to_string();
        if !trimmed.is_empty() {
            return (trimmed, true);
        }
    }
    (DEFAULT_MANIFEST_URL.to_string(), false)
}

fn loopback_allowed_for_url(raw: &str, force_allow: bool) -> bool {
    if force_allow {
        return true;
    }
    if let Ok(u) = Url::parse(raw) {
        if let Some(h) = u.host_str() {
            let h_lc = h.to_ascii_lowercase();
            return h_lc == "127.0.0.1" || h_lc == "localhost";
        }
    }
    false
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent("OKayLyric-Updater")
        .build()
        .map_err(|e| format!("初始化网络客户端失败: {e}"))
}

async fn get_with_verified_redirects(
    client: &reqwest::Client,
    initial_url: &str,
    accept: Option<&str>,
    allow_loopback: bool,
) -> Result<(reqwest::Response, Url), String> {
    let mut current = Url::parse(initial_url).map_err(|_| "更新地址格式无效。".to_string())?;
    for _ in 0..=MAX_REDIRECTS {
        if !is_allowed_update_url(current.as_str(), allow_loopback) {
            return Err("更新地址不在允许的安全域名列表中。".to_string());
        }
        let mut req = client
            .get(current.clone())
            .header("Cache-Control", "no-cache");
        if let Some(acc) = accept {
            req = req.header("Accept", acc);
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                "网络请求超时，请稍后重试。".to_string()
            } else {
                "无法连接更新服务器，请检查网络连接。".to_string()
            }
        })?;

        let status = resp.status();
        if status.is_redirection() {
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err("更新重定向响应缺少目标地址。".to_string());
            };
            current = current
                .join(loc)
                .map_err(|_| "更新重定向目标格式无效。".to_string())?;
            continue;
        }
        return Ok((resp, current));
    }
    Err("检查更新失败：重定向次数过多。".to_string())
}

/// 启动时清理历史更新残留的临时目录、`.part` 文件与旧缓存安装包。
pub fn cleanup_stale_updates(updates_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(updates_dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() && name.starts_with("apply-") {
            let is_stale = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age > Duration::from_secs(30))
                .unwrap_or(true);
            if is_stale {
                let _ = std::fs::remove_dir_all(&path);
            }
        } else if path.is_file()
            && (name.ends_with(".part")
                || name.ends_with(".exe")
                || name.ends_with(".apk")
                || name.ends_with(".ipa")
                || name.ends_with(".bak"))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// 跨平台更新管理器，持有一份状态快照与活动下载取消控制柄。
pub struct UpdateManager {
    current_version: String,
    platform: String,
    updates_dir: PathBuf,
    manifest_override: Mutex<Option<String>>,
    allow_loopback: Mutex<bool>,
    status: Arc<Mutex<UpdateStatus>>,
    cancel_tx: Mutex<Option<watch::Sender<bool>>>,
}

impl UpdateManager {
    pub fn new(current_version: &str, platform: &str, updates_dir: PathBuf) -> Self {
        Self {
            current_version: clean_version(current_version),
            platform: platform.to_string(),
            updates_dir,
            manifest_override: Mutex::new(None),
            allow_loopback: Mutex::new(false),
            status: Arc::new(Mutex::new(UpdateStatus::initial(current_version, platform))),
            cancel_tx: Mutex::new(None),
        }
    }

    pub fn status(&self) -> UpdateStatus {
        self.status.lock().unwrap().clone()
    }

    #[cfg(test)]
    pub fn set_test_overrides(&self, manifest_url: String, allow_loopback: bool) {
        *self.manifest_override.lock().unwrap() = Some(manifest_url);
        *self.allow_loopback.lock().unwrap() = allow_loopback;
    }

    fn set_status(&self, mutator: impl FnOnce(&mut UpdateStatus), notify: &(dyn Fn() + Send + Sync)) {
        {
            let mut guard = self.status.lock().unwrap();
            mutator(&mut guard);
        }
        notify();
    }

    fn is_loopback_enabled(&self) -> bool {
        if *self.allow_loopback.lock().unwrap() {
            return true;
        }
        let (primary_url, is_custom) = if let Some(ov) = self.manifest_override.lock().unwrap().clone() {
            (ov, true)
        } else {
            default_manifest_url()
        };
        is_custom && loopback_allowed_for_url(&primary_url, false)
    }

    /// 取消当前进行中的下载或检查操作。
    pub fn cancel(&self, notify: &(dyn Fn() + Send + Sync)) {
        if let Some(tx) = self.cancel_tx.lock().unwrap().take() {
            let _ = tx.send(true);
        }
        self.set_status(
            |st| {
                if st.stage == "downloading" || st.stage == "checking" {
                    if st.release.is_some() {
                        st.stage = "available".to_string();
                    } else {
                        st.stage = "idle".to_string();
                    }
                    st.received_bytes = 0;
                    st.percent = 0;
                    st.error = Some("已取消更新，现有程序未做改动。".to_string());
                }
            },
            notify,
        );
    }

    /// 检查新版本（主源 okayblog.me 清单，失败自动回退 GitHub Releases）。
    pub async fn check_for_updates(
        &self,
        silent: bool,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<UpdateStatus, String> {
        {
            let st = self.status.lock().unwrap();
            if st.stage == "downloading" || st.stage == "applying" {
                return Ok(st.clone());
            }
        }

        if !silent {
            self.set_status(
                |st| {
                    if st.stage == "downloading" || st.stage == "applying" {
                        return;
                    }
                    st.stage = "checking".to_string();
                    st.error = None;
                },
                notify.as_ref(),
            );
        }

        let (primary_url, is_custom) = {
            if let Some(ov) = self.manifest_override.lock().unwrap().clone() {
                (ov, true)
            } else {
                default_manifest_url()
            }
        };
        let allow_loopback =
            *self.allow_loopback.lock().unwrap() || (is_custom && loopback_allowed_for_url(&primary_url, false));

        let client = match build_http_client(15) {
            Ok(c) => c,
            Err(err) => {
                if !silent {
                    self.set_status(
                        |st| {
                            if st.stage == "downloading" || st.stage == "applying" {
                                return;
                            }
                            st.stage = "error".to_string();
                            st.error = Some(err.clone());
                        },
                        notify.as_ref(),
                    );
                }
                return Err(err);
            }
        };

        let result = self
            .fetch_release_info(&client, &primary_url, !is_custom, allow_loopback)
            .await;

        match result {
            Ok(info) => {
                if !is_allowed_update_url(&info.download_url, allow_loopback) {
                    let msg = "更新包下载地址不在允许的安全域名列表中。".to_string();
                    if !silent {
                        self.set_status(
                            |st| {
                                if st.stage == "downloading" || st.stage == "applying" {
                                    return;
                                }
                                st.stage = "error".to_string();
                                st.error = Some(msg.clone());
                            },
                            notify.as_ref(),
                        );
                    }
                    return Err(msg);
                }

                let has_update =
                    compare_versions(&info.version, &self.current_version) == Ordering::Greater;
                self.set_status(
                    |st| {
                        if st.stage == "downloading" || st.stage == "applying" {
                            return;
                        }
                        st.error = None;
                        if has_update {
                            let same_ready = st.stage == "ready"
                                && st.release.as_ref().is_some_and(|prev| {
                                    prev.version == info.version
                                        && prev.sha256.eq_ignore_ascii_case(&info.sha256)
                                })
                                && st
                                    .downloaded_path
                                    .as_ref()
                                    .is_some_and(|p| Path::new(p).is_file());
                            st.release = Some(info.clone());
                            if !same_ready {
                                st.stage = "available".to_string();
                                st.downloaded_path = None;
                                st.received_bytes = 0;
                                st.total_bytes = info.expected_bytes;
                                st.percent = 0;
                            }
                        } else if !silent {
                            st.release = Some(info.clone());
                            st.stage = "latest".to_string();
                            st.downloaded_path = None;
                            st.received_bytes = 0;
                            st.total_bytes = 0;
                            st.percent = 0;
                        }
                    },
                    notify.as_ref(),
                );
                Ok(self.status())
            }
            Err(err) => {
                if !silent {
                    self.set_status(
                        |st| {
                            if st.stage == "downloading" || st.stage == "applying" {
                                return;
                            }
                            st.stage = "error".to_string();
                            st.error = Some(err.clone());
                        },
                        notify.as_ref(),
                    );
                }
                Err(err)
            }
        }
    }

    async fn fetch_release_info(
        &self,
        client: &reqwest::Client,
        primary_url: &str,
        allow_fallback: bool,
        allow_loopback: bool,
    ) -> Result<UpdateReleaseInfo, String> {
        let primary_res = async {
            let (resp, final_url) =
                get_with_verified_redirects(client, primary_url, None, allow_loopback).await?;
            if !resp.status().is_success() {
                return Err(format!("检查更新失败（HTTP {}）。", resp.status().as_u16()));
            }
            let body = resp
                .bytes()
                .await
                .map_err(|_| "读取更新清单内容失败。".to_string())?;
            let origin = match final_url.port() {
                Some(p) => format!(
                    "{}://{}:{}",
                    final_url.scheme(),
                    final_url.host_str().unwrap_or("okayblog.me"),
                    p
                ),
                None => format!(
                    "{}://{}",
                    final_url.scheme(),
                    final_url.host_str().unwrap_or("okayblog.me")
                ),
            };
            parse_blog_manifest(&body, &self.platform, &origin)
        }
        .await;

        match primary_res {
            Ok(info) => Ok(info),
            Err(primary_err) => {
                if !allow_fallback {
                    return Err(primary_err);
                }
                log::warn!("主更新源不可用，尝试切换备用发布源: {primary_err}");
                let (resp, _) = get_with_verified_redirects(
                    client,
                    DEFAULT_GITHUB_API_URL,
                    Some("application/vnd.github+json"),
                    allow_loopback,
                )
                .await?;
                if resp.status().as_u16() == 404 {
                    return Err("线上尚未发布正式版本。".to_string());
                }
                if !resp.status().is_success() {
                    return Err(format!("检查更新失败（HTTP {}）。", resp.status().as_u16()));
                }
                let body = resp
                    .bytes()
                    .await
                    .map_err(|_| "读取备用发布信息失败。".to_string())?;
                let (mut info, sha_url) = parse_github_release(&body, &self.platform)?;
                if compare_versions(&info.version, &self.current_version) != Ordering::Greater {
                    return Ok(info);
                }
                if sha_url.is_empty() || !is_allowed_update_url(&sha_url, allow_loopback) {
                    return Err("发布缺少完整性校验文件，已停止更新。".to_string());
                }
                let (sha_resp, _) =
                    get_with_verified_redirects(client, &sha_url, None, allow_loopback).await?;
                if !sha_resp.status().is_success() {
                    return Err("无法获取远端完整性校验文件。".to_string());
                }
                let sha_text = sha_resp
                    .text()
                    .await
                    .map_err(|_| "读取校验文件失败。".to_string())?;
                let hex = parse_sha256_text(&sha_text)
                    .ok_or_else(|| "远端完整性校验文件格式无效。".to_string())?;
                info.sha256 = hex;
                Ok(info)
            }
        }
    }

    /// 流式下载当前已发现的更新包并执行严格字节数与 SHA-256 校验。
    pub async fn download_update(
        &self,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<PathBuf, String> {
        let allow_loopback = self.is_loopback_enabled();
        let (tx, mut cancel_rx) = watch::channel(false);

        let info = {
            let mut st = self.status.lock().unwrap();
            if st.stage == "downloading" || st.stage == "applying" {
                return Err("正在处理更新任务，请稍候。".to_string());
            }
            let info = st
                .release
                .clone()
                .ok_or_else(|| "尚未发现可下载的新版本，请先检查更新。".to_string())?;
            if compare_versions(&info.version, &self.current_version) != Ordering::Greater {
                return Err("当前版本不低于目标版本，无需更新。".to_string());
            }
            if !is_valid_sha256_hex(&info.sha256)
                || info.expected_bytes == 0
                || info.expected_bytes > MAX_PACKAGE_BYTES
            {
                return Err("更新包校验信息无效或体积超出安全上限。".to_string());
            }
            if !is_allowed_update_url(&info.download_url, allow_loopback) {
                return Err("更新包下载地址不在允许的安全域名列表中。".to_string());
            }

            // 单次持锁内直接切入 downloading 并注册取消句柄，消除并发重复触发竞态
            *self.cancel_tx.lock().unwrap() = Some(tx);
            st.stage = "downloading".to_string();
            st.received_bytes = 0;
            st.total_bytes = info.expected_bytes;
            st.percent = 0;
            st.downloaded_path = None;
            st.error = None;
            info
        };
        notify();

        let part_path = self
            .updates_dir
            .join(format!("{}.part", uuid::Uuid::new_v4().simple()));
        let url_path = Url::parse(&info.download_url)
            .map(|u| u.path().to_string())
            .unwrap_or_default();
        let file_name = sanitize_download_file_name(&url_path, &info.version, &info.package_kind);
        let final_path = self.updates_dir.join(&file_name);

        let dl_result = async {
            std::fs::create_dir_all(&self.updates_dir)
                .map_err(|_| "无法创建本地更新缓存目录。".to_string())?;

            let client = build_http_client(300)?;
            let (mut resp, _) =
                get_with_verified_redirects(&client, &info.download_url, None, allow_loopback)
                    .await?;
            if !resp.status().is_success() {
                return Err(format!(
                    "下载更新包失败（HTTP {}）。",
                    resp.status().as_u16()
                ));
            }

            let mut file = tokio::fs::File::create(&part_path)
                .await
                .map_err(|_| "无法创建本地临时下载文件。".to_string())?;
            let mut hasher = Sha256::new();
            let mut received: u64 = 0;
            let mut last_pct: i32 = -1;
            let mut last_emit = Instant::now();

            loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed() => {
                        if changed.is_ok() && *cancel_rx.borrow() {
                            return Err("已取消更新，现有程序未做改动。".to_string());
                        }
                    }
                    chunk_res = resp.chunk() => {
                        let chunk_opt = chunk_res.map_err(|_| "下载连接中断，请稍后重试。".to_string())?;
                        let Some(chunk) = chunk_opt else {
                            break;
                        };
                        received = received.saturating_add(chunk.len() as u64);
                        if received > MAX_PACKAGE_BYTES || received > info.expected_bytes {
                            return Err("下载文件大小超出清单声明，已中止更新。".to_string());
                        }
                        file.write_all(&chunk)
                            .await
                            .map_err(|_| "写入本地更新缓存失败，请检查磁盘空间。".to_string())?;
                        hasher.update(&chunk);

                        let pct = ((received.saturating_mul(100)) / info.expected_bytes.max(1)).min(100) as i32;
                        if pct != last_pct && (pct == 100 || last_emit.elapsed() >= Duration::from_millis(120)) {
                            last_pct = pct;
                            last_emit = Instant::now();
                            self.set_status(
                                |st| {
                                    st.received_bytes = received;
                                    st.total_bytes = info.expected_bytes;
                                    st.percent = pct;
                                },
                                notify.as_ref(),
                            );
                        }
                    }
                }
            }

            file.flush()
                .await
                .map_err(|_| "刷新本地更新缓存失败，请检查磁盘空间。".to_string())?;
            drop(file);

            if received != info.expected_bytes {
                return Err("下载文件不完整，未启动安装。".to_string());
            }

            let digest = hasher.finalize();
            let actual_sha: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            if !actual_sha.eq_ignore_ascii_case(&info.sha256) {
                return Err("更新包完整性校验失败，未启动安装。".to_string());
            }

            // 清除旧缓存包后重命名落位
            if final_path.exists() {
                let _ = std::fs::remove_file(&final_path);
            }
            std::fs::rename(&part_path, &final_path)
                .map_err(|_| "保存已校验更新包失败。".to_string())?;

            // 清理缓存目录中的历史旧版本更新包
            if let Ok(entries) = std::fs::read_dir(&self.updates_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p != final_path
                        && p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| matches!(e, "exe" | "apk" | "ipa" | "part"))
                    {
                        let _ = std::fs::remove_file(p);
                    }
                }
            }

            Ok(final_path.clone())
        }
        .await;

        let was_cancelled = *cancel_rx.borrow();
        *self.cancel_tx.lock().unwrap() = None;

        match dl_result {
            Ok(saved) => {
                self.set_status(
                    |st| {
                        st.stage = "ready".to_string();
                        st.received_bytes = info.expected_bytes;
                        st.total_bytes = info.expected_bytes;
                        st.percent = 100;
                        st.downloaded_path = Some(saved.to_string_lossy().to_string());
                        st.error = None;
                    },
                    notify.as_ref(),
                );
                Ok(saved)
            }
            Err(err) => {
                let _ = std::fs::remove_file(&part_path);
                self.set_status(
                    |st| {
                        st.stage = if was_cancelled {
                            "available".to_string()
                        } else {
                            "error".to_string()
                        };
                        st.received_bytes = 0;
                        st.percent = 0;
                        st.downloaded_path = None;
                        st.error = Some(err.clone());
                    },
                    notify.as_ref(),
                );
                Err(err)
            }
        }
    }

    /// 单次持锁校验就绪状态并切换至 applying，防止并发重复拉起安装器或替换脚本。
    #[cfg(any(windows, target_os = "android"))]
    pub fn try_begin_apply(
        &self,
        notify: &(dyn Fn() + Send + Sync),
    ) -> Result<(UpdateReleaseInfo, PathBuf), String> {
        let out = {
            let mut st = self.status.lock().unwrap();
            if st.stage == "applying" {
                return Err("正在应用更新，请稍候。".to_string());
            }
            if st.stage != "ready" {
                return Err("更新安装包尚未就绪，请先下载更新。".to_string());
            }
            let release = st
                .release
                .clone()
                .ok_or_else(|| "尚未发现可安装的更新版本。".to_string())?;
            let path_str = st
                .downloaded_path
                .clone()
                .ok_or_else(|| "尚未下载更新安装包，请先下载更新。".to_string())?;
            let pkg_path = PathBuf::from(&path_str);
            if !pkg_path.is_file() {
                st.stage = "available".to_string();
                st.downloaded_path = None;
                st.error = Some("已下载的更新安装包不存在，请重新下载。".to_string());
                drop(st);
                notify();
                return Err("已下载的更新安装包不存在，请重新下载。".to_string());
            }
            st.stage = "applying".to_string();
            st.error = None;
            (release, pkg_path)
        };
        notify();
        Ok(out)
    }

    #[cfg(any(windows, target_os = "android"))]
    pub fn mark_apply_error(&self, msg: String, notify: &(dyn Fn() + Send + Sync)) {
        self.set_status(
            |st| {
                st.stage = "ready".to_string();
                st.error = Some(msg);
            },
            notify,
        );
    }

    #[cfg(target_os = "android")]
    pub fn mark_ready(&self, notify: &(dyn Fn() + Send + Sync)) {
        self.set_status(
            |st| {
                st.stage = "ready".to_string();
                st.error = None;
            },
            notify,
        );
    }
}

#[cfg(windows)]
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest.as_bytes().get(1) == Some(&b':') {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// Windows 方案 B 原地无残留热更新参数。
#[cfg(windows)]
#[derive(Clone, Debug)]
pub struct WindowsApplyConfig {
    pub old_pid: u32,
    pub old_exe: PathBuf,
    pub target_dir: PathBuf,
    pub downloaded_exe: PathBuf,
    pub expected_sha256: String,
    pub updates_dir: PathBuf,
    pub launch_new_exe: bool,
    pub sync_shortcuts_and_autostart: bool,
}

#[cfg(windows)]
fn is_directory_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".okaylyric-write-probe-{}.tmp", uuid::Uuid::new_v4().simple()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(windows)]
fn escape_ps_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(windows)]
fn write_utf8_bom_file(path: &Path, content: &str) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(3 + content.len());
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(content.as_bytes());
    std::fs::write(path, bytes)
}

/// 生成 Windows 方案 B 无残留热更新 PowerShell 5.1 脚本：
/// - 无论原文件是否带版本号，统一收敛至同目录固定名 `OKayLyric.exe`；
/// - 替换前备份原文件，失败自动回滚并重启旧版；
/// - 成功后删除旧原文件、同目录历史 `OKayLyric-*-windows-x64.exe(.sha256)` 及缓存更新包；
/// - 同步刷新开机自启项与桌面/开始菜单中指向旧版的快捷方式；
/// - 拉起新版 `OKayLyric.exe` 并延迟自毁临时脚本目录。
#[cfg(windows)]
pub fn build_windows_apply_script(cfg: &WindowsApplyConfig, work_dir: &Path) -> String {
    let target_exe = cfg.target_dir.join("OKayLyric.exe");
    let log_path = cfg.updates_dir.join("update.log");
    let launch_flag = if cfg.launch_new_exe { "$true" } else { "$false" };
    let sync_flag = if cfg.sync_shortcuts_and_autostart {
        "$true"
    } else {
        "$false"
    };

    format!(
        r#"$ErrorActionPreference = 'Stop'
$oldPid = {old_pid}
$oldExe = '{old_exe}'
$targetDir = '{target_dir}'
$targetExe = '{target_exe}'
$newPkg = '{new_pkg}'
$expectedSha = '{expected_sha}'
$workDir = '{work_dir}'
$logPath = '{log_path}'
$launchNew = {launch_flag}
$syncLinks = {sync_flag}

function Log([string]$msg) {{
    try {{
        $line = '[' + (Get-Date -Format 'o') + '] ' + $msg
        Add-Content -LiteralPath $logPath -Value $line -Encoding UTF8
    }} catch {{}}
}}

function RemoveWithRetry([string]$path) {{
    if (-not (Test-Path -LiteralPath $path)) {{ return $true }}
    for ($i = 0; $i -lt 12; $i++) {{
        try {{
            Remove-Item -LiteralPath $path -Force
            return $true
        }} catch {{
            Start-Sleep -Milliseconds 300
        }}
    }}
    return $false
}}

function MoveWithRetry([string]$src, [string]$dst) {{
    for ($i = 0; $i -lt 12; $i++) {{
        try {{
            Move-Item -LiteralPath $src -Destination $dst -Force
            return
        }} catch {{
            if ($i -eq 11) {{ throw }}
            Start-Sleep -Milliseconds 300
        }}
    }}
}}

$backupExe = Join-Path $targetDir 'OKayLyric.exe.bak'
$stagedNew = Join-Path $targetDir 'OKayLyric.exe.updating'
$hadTargetBackup = $false

try {{
    Log 'OKayLyric 原地更新开始'
    if ($oldPid -gt 0) {{
        for ($i = 0; $i -lt 60; $i++) {{
            if (-not (Get-Process -Id $oldPid -ErrorAction SilentlyContinue)) {{ break }}
            Start-Sleep -Milliseconds 250
        }}
        Start-Sleep -Milliseconds 350
    }}

    if (-not (Test-Path -LiteralPath $newPkg -PathType Leaf)) {{
        throw '找不到已下载的更新安装包'
    }}

    if (Test-Path -LiteralPath $stagedNew) {{
        [void](RemoveWithRetry $stagedNew)
    }}
    Copy-Item -LiteralPath $newPkg -Destination $stagedNew -Force

    # 对同目录暂存新文件执行二次 SHA-256 校验（直接调用 .NET 类，不依赖可能受 PSModulePath 影响的外部模块）
    $shaObj = [System.Security.Cryptography.SHA256]::Create()
    $fs = [System.IO.File]::OpenRead($stagedNew)
    try {{
        $actualSha = ([System.BitConverter]::ToString($shaObj.ComputeHash($fs))).Replace('-', '').ToLowerInvariant()
    }} finally {{
        $fs.Dispose()
        $shaObj.Dispose()
    }}
    if ($actualSha -ne $expectedSha.ToLowerInvariant()) {{
        throw '更新安装包二次校验未通过'
    }}

    if (Test-Path -LiteralPath $backupExe) {{
        [void](RemoveWithRetry $backupExe)
    }}
    if (Test-Path -LiteralPath $targetExe -PathType Leaf) {{
        MoveWithRetry $targetExe $backupExe
        $hadTargetBackup = $true
    }}

    MoveWithRetry $stagedNew $targetExe
    Log ('已覆盖固定路径: ' + $targetExe)

    # 清理旧版本原可执行文件（方案 B：收敛为固定名 OKayLyric.exe）
    $oldFull = [System.IO.Path]::GetFullPath($oldExe)
    $targetFull = [System.IO.Path]::GetFullPath($targetExe)
    if ($oldFull -ine $targetFull -and (Test-Path -LiteralPath $oldFull -PathType Leaf)) {{
        if (RemoveWithRetry $oldFull) {{
            Log ('已删除旧版本可执行文件: ' + $oldFull)
        }}
    }}

    # 清理同目录历史带版本号的 OKayLyric 安装单文件及对应校验文件
    $legacyPattern = '^OKayLyric-\d+\.\d+\.\d+.*-windows-x64\.exe(\.sha256)?$'
    foreach ($item in @(Get-ChildItem -LiteralPath $targetDir -File -ErrorAction SilentlyContinue)) {{
        if ($item.FullName -ieq $targetFull) {{ continue }}
        if ($item.Name -imatch $legacyPattern) {{
            if (RemoveWithRetry $item.FullName) {{
                Log ('已清理历史版本文件: ' + $item.Name)
            }}
        }}
    }}

    if ($syncLinks) {{
        # 若已启用开机自启，自动刷新注册表指向最新固定路径 OKayLyric.exe
        try {{
            $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
            $curVal = (Get-ItemProperty -Path $runKey -Name 'OKayLyric' -ErrorAction SilentlyContinue).OKayLyric
            if ($curVal) {{
                Set-ItemProperty -Path $runKey -Name 'OKayLyric' -Value ('"' + $targetFull + '"')
                Log '已同步更新开机自启项路径'
            }}
        }} catch {{}}

        # 同步更新桌面与开始菜单中指向旧版 OKayLyric 的快捷方式
        try {{
            $wsh = New-Object -ComObject WScript.Shell
            $lnkRoots = @(
                [Environment]::GetFolderPath('Desktop'),
                [Environment]::GetFolderPath('Programs')
            ) | Where-Object {{ $_ -and (Test-Path -LiteralPath $_) }}
            foreach ($root in $lnkRoots) {{
                foreach ($lnk in @(Get-ChildItem -LiteralPath $root -Filter '*.lnk' -Recurse -ErrorAction SilentlyContinue)) {{
                    try {{
                        $sc = $wsh.CreateShortcut($lnk.FullName)
                        $tp = $sc.TargetPath
                        if (-not $tp) {{ continue }}
                        $tpFull = [System.IO.Path]::GetFullPath($tp)
                        if ($tpFull -ieq $targetFull) {{ continue }}
                        $tpDir = Split-Path -Parent $tpFull
                        $tpName = Split-Path -Leaf $tpFull
                        if (($tpFull -ieq $oldFull) -or ($tpDir -ieq [System.IO.Path]::GetFullPath($targetDir) -and $tpName -imatch '^OKayLyric-\d+\.\d+\.\d+.*\.exe$')) {{
                            $sc.TargetPath = $targetFull
                            $sc.WorkingDirectory = $targetDir
                            $sc.IconLocation = $targetFull + ',0'
                            $sc.Save()
                            Log ('已更新快捷方式: ' + $lnk.FullName)
                        }}
                    }} catch {{}}
                }}
            }}
        }} catch {{}}
    }}

    # 清理已消费的缓存安装包与临时备份
    [void](RemoveWithRetry $newPkg)
    if ($hadTargetBackup) {{
        [void](RemoveWithRetry $backupExe)
    }}

    if ($launchNew -and (Test-Path -LiteralPath $targetFull -PathType Leaf)) {{
        Start-Process -FilePath $targetFull -WorkingDirectory $targetDir
        Log '已启动新版本 OKayLyric'
    }}
}} catch {{
    Log ('更新失败，正在回滚: ' + $_.Exception.Message)
    try {{
        if (Test-Path -LiteralPath $stagedNew) {{ Remove-Item -LiteralPath $stagedNew -Force -ErrorAction SilentlyContinue }}
        if ($hadTargetBackup -and (Test-Path -LiteralPath $backupExe) -and -not (Test-Path -LiteralPath $targetExe)) {{
            Move-Item -LiteralPath $backupExe -Destination $targetExe -Force
        }}
        if ($launchNew) {{
            if (Test-Path -LiteralPath $oldExe -PathType Leaf) {{
                Start-Process -FilePath $oldExe -WorkingDirectory $targetDir
            }} elseif (Test-Path -LiteralPath $targetExe -PathType Leaf) {{
                Start-Process -FilePath $targetExe -WorkingDirectory $targetDir
            }}
        }}
    }} catch {{}}
    exit 1
}} finally {{
    if ($launchNew) {{
        try {{
            $psExe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
            $escapedDir = [regex]::Replace($workDir, "['\u2018\u2019\u201A\u201B]", '$0$0')
            $cleanupScript = "Start-Sleep -Seconds 3; Remove-Item -LiteralPath '" + $escapedDir + "' -Recurse -Force -ErrorAction SilentlyContinue"
            $encodedCmd = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($cleanupScript))
            Start-Process -FilePath $psExe -WorkingDirectory $env:TEMP -ArgumentList @('-NoProfile', '-NonInteractive', '-WindowStyle', 'Hidden', '-EncodedCommand', $encodedCmd) -WindowStyle Hidden | Out-Null
        }} catch {{}}
    }}
}}
"#,
        old_pid = cfg.old_pid,
        old_exe = escape_ps_single_quote(&strip_verbatim_prefix(&cfg.old_exe).to_string_lossy()),
        target_dir = escape_ps_single_quote(&strip_verbatim_prefix(&cfg.target_dir).to_string_lossy()),
        target_exe = escape_ps_single_quote(&strip_verbatim_prefix(&target_exe).to_string_lossy()),
        new_pkg = escape_ps_single_quote(&strip_verbatim_prefix(&cfg.downloaded_exe).to_string_lossy()),
        expected_sha = escape_ps_single_quote(&cfg.expected_sha256),
        work_dir = escape_ps_single_quote(&strip_verbatim_prefix(work_dir).to_string_lossy()),
        log_path = escape_ps_single_quote(&strip_verbatim_prefix(&log_path).to_string_lossy()),
        launch_flag = launch_flag,
        sync_flag = sync_flag,
    )
}

/// 校验可写性并在后台静默拉起 Windows 原地更新脚本（无控制台窗口、不依赖 WSH）。
#[cfg(windows)]
pub fn launch_windows_apply_update(cfg: &WindowsApplyConfig) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if !cfg.downloaded_exe.is_file() {
        return Err("已下载的更新安装包不存在，请重新下载。".to_string());
    }
    if !is_valid_sha256_hex(&cfg.expected_sha256) {
        return Err("缺少有效的更新包校验值。".to_string());
    }
    if !is_directory_writable(&cfg.target_dir) {
        return Err(format!(
            "当前程序目录缺少写入权限（{}），无法自动覆盖更新。请将 OKayLyric 移至可写目录后重试。",
            cfg.target_dir.display()
        ));
    }

    let work_dir = strip_verbatim_prefix(
        &cfg.updates_dir
            .join(format!("apply-{}", uuid::Uuid::new_v4().simple())),
    );
    std::fs::create_dir_all(&work_dir).map_err(|_| "无法创建临时更新工作目录。".to_string())?;

    let ps_path = work_dir.join("apply-update.ps1");
    let script = build_windows_apply_script(cfg, &work_dir);
    write_utf8_bom_file(&ps_path, &script).map_err(|_| "无法写入更新脚本。".to_string())?;

    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let ps_exe = PathBuf::from(&sys_root)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");

    std::process::Command::new(&ps_exe)
        .env_remove("PSModulePath")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&ps_path)
        .current_dir(&work_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|_| "无法启动后台更新程序。".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn compares_versions_and_validates_urls() {
        assert_eq!(compare_versions("0.3.0", "0.2.2"), Ordering::Greater);
        assert_eq!(compare_versions("v0.2.2", "0.2.2"), Ordering::Equal);
        assert_eq!(compare_versions("0.2.1", "0.2.2"), Ordering::Less);
        assert_eq!(compare_versions("1.0.0", "0.99.99"), Ordering::Greater);
        assert_eq!(compare_versions("0.3.0-rc.1", "0.3.0"), Ordering::Equal);

        assert!(is_allowed_update_url(
            "https://okayblog.me/downloads/okaylyric-latest.json",
            false
        ));
        assert!(is_allowed_update_url(
            "https://github.com/OKayJH/OKayLyric/releases/download/v0.3.0/OKayLyric-0.3.0-windows-x64.exe",
            false
        ));
        assert!(!is_allowed_update_url(
            "http://okayblog.me/downloads/okaylyric-latest.json",
            false
        ));
        assert!(!is_allowed_update_url(
            "https://evil.example.com/a.exe",
            false
        ));
        assert!(!is_allowed_update_url(
            "http://127.0.0.1:18888/latest.json",
            false
        ));
        assert!(is_allowed_update_url(
            "http://127.0.0.1:18888/latest.json",
            true
        ));
    }

    #[test]
    fn parses_blog_manifest_and_github_release_for_all_platforms() {
        let sha = "a".repeat(64);
        let manifest = serde_json::json!({
            "version": "0.3.0",
            "notes": "支持在线热更新",
            "files": {
                "windowsExeVersioned": "/downloads/OKayLyric-0.3.0-windows-x64.exe",
                "androidApkVersioned": "/downloads/OKayLyric-0.3.0-android-arm64.apk",
                "iosIpaVersioned": "/downloads/OKayLyric-0.3.0-ios-unsigned.ipa"
            },
            "windowsExeSha256": sha,
            "windowsExeBytes": 20_000_000u64,
            "androidApkSha256": sha,
            "androidApkBytes": 24_000_000u64,
            "iosIpaSha256": sha,
            "iosIpaBytes": 6_000_000u64,
        });
        let raw = serde_json::to_vec(&manifest).unwrap();

        let win = parse_blog_manifest(&raw, "windows", "https://okayblog.me").unwrap();
        assert_eq!(win.package_kind, "win-exe");
        assert_eq!(
            win.download_url,
            "https://okayblog.me/downloads/OKayLyric-0.3.0-windows-x64.exe"
        );

        let andr = parse_blog_manifest(&raw, "android", "https://okayblog.me").unwrap();
        assert_eq!(andr.package_kind, "android-apk");
        assert!(andr.download_url.ends_with(".apk"));

        let ios = parse_blog_manifest(&raw, "ios", "https://okayblog.me").unwrap();
        assert_eq!(ios.package_kind, "ios-ipa");
        assert!(ios.download_url.ends_with(".ipa"));

        let gh = serde_json::json!({
            "tag_name": "v0.3.0",
            "body": "release notes",
            "assets": [
                {
                    "name": "OKayLyric-0.3.0-android-arm64.apk",
                    "browser_download_url": "https://github.com/OKayJH/OKayLyric/releases/download/v0.3.0/OKayLyric-0.3.0-android-arm64.apk",
                    "size": 24_000_000u64
                },
                {
                    "name": "OKayLyric-0.3.0-android-arm64.apk.sha256",
                    "browser_download_url": "https://github.com/OKayJH/OKayLyric/releases/download/v0.3.0/OKayLyric-0.3.0-android-arm64.apk.sha256",
                    "size": 100u64
                }
            ]
        });
        let (gh_info, sha_url) =
            parse_github_release(&serde_json::to_vec(&gh).unwrap(), "android").unwrap();
        assert_eq!(gh_info.version, "0.3.0");
        assert!(sha_url.ends_with(".sha256"));
        assert_eq!(
            parse_sha256_text(&format!("{}  OKayLyric-0.3.0-android-arm64.apk\n", "F".repeat(64))),
            Some("f".repeat(64))
        );
    }

    async fn spawn_mock_server(
        routes: std::collections::HashMap<String, (u16, Vec<u8>, Option<String>)>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = Arc::new(routes);
        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    if let Some((code, body, loc)) = routes.get(&path) {
                        let mut hdr = format!("HTTP/1.1 {code} OK\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                        if let Some(l) = loc {
                            hdr.push_str(&format!("Location: {l}\r\n"));
                        }
                        hdr.push_str("\r\n");
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[tokio::test]
    async fn loopback_check_download_verify_tamper_and_redirect_rejection() {
        let payload = b"OKayLyric-0.3.0-mock-binary-payload-".repeat(512);
        let digest = Sha256::digest(&payload);
        let good_sha: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let mut tampered = payload.clone();
        tampered[42] ^= 0x5A;

        let manifest = serde_json::json!({
            "version": "0.3.0",
            "notes": "热更新测试版",
            "files": { "windowsExeVersioned": "/downloads/OKayLyric-0.3.0-windows-x64.exe" },
            "windowsExeSha256": good_sha,
            "windowsExeBytes": payload.len() as u64,
        });
        let tampered_manifest = serde_json::json!({
            "version": "0.3.1",
            "notes": "篡改包测试",
            "files": { "windowsExeVersioned": "/downloads/tampered.exe" },
            "windowsExeSha256": good_sha,
            "windowsExeBytes": tampered.len() as u64,
        });
        let older_manifest = serde_json::json!({
            "version": "0.2.0",
            "notes": "旧版防降级测试",
            "files": { "windowsExeVersioned": "/downloads/OKayLyric-0.3.0-windows-x64.exe" },
            "windowsExeSha256": good_sha,
            "windowsExeBytes": payload.len() as u64,
        });

        let mut routes = std::collections::HashMap::new();
        routes.insert(
            "/downloads/okaylyric-latest.json".to_string(),
            (200, serde_json::to_vec(&manifest).unwrap(), None),
        );
        routes.insert(
            "/downloads/tampered-latest.json".to_string(),
            (200, serde_json::to_vec(&tampered_manifest).unwrap(), None),
        );
        routes.insert(
            "/downloads/older-latest.json".to_string(),
            (200, serde_json::to_vec(&older_manifest).unwrap(), None),
        );
        routes.insert(
            "/downloads/evil-redirect.json".to_string(),
            (302, Vec::new(), Some("https://evil.example.com/latest.json".to_string())),
        );
        routes.insert(
            "/downloads/OKayLyric-0.3.0-windows-x64.exe".to_string(),
            (200, payload.clone(), None),
        );
        routes.insert(
            "/downloads/tampered.exe".to_string(),
            (200, tampered, None),
        );

        let (origin, srv_handle) = spawn_mock_server(routes).await;
        let tmp_dir = std::env::temp_dir().join(format!(
            "okaylyric-updater-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let updates_dir = tmp_dir.join("updates");
        let mgr = UpdateManager::new("0.2.2", "windows", updates_dir.clone());
        let noop: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});

        // 1. 正常发现 0.3.0 并完成流式下载与 SHA-256 校验
        mgr.set_test_overrides(format!("{origin}/downloads/okaylyric-latest.json"), true);
        let st = mgr.check_for_updates(false, noop.clone()).await.unwrap();
        assert_eq!(st.stage, "available");
        assert_eq!(st.release.as_ref().unwrap().version, "0.3.0");

        let saved = mgr.download_update(noop.clone()).await.unwrap();
        assert!(saved.is_file());
        assert_eq!(std::fs::read(&saved).unwrap(), payload);
        assert_eq!(mgr.status().stage, "ready");

        // 2. 篡改载荷必须被 SHA-256 拒绝并清理 .part
        mgr.set_test_overrides(format!("{origin}/downloads/tampered-latest.json"), true);
        let _ = mgr.check_for_updates(false, noop.clone()).await.unwrap();
        let err = mgr.download_update(noop.clone()).await.unwrap_err();
        assert!(err.contains("校验失败"));
        let has_part = std::fs::read_dir(&updates_dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".part"));
        assert!(!has_part);

        // 3. 非法重定向至非白名单域名必须被拒绝
        mgr.set_test_overrides(format!("{origin}/downloads/evil-redirect.json"), true);
        assert!(mgr.check_for_updates(false, noop.clone()).await.is_err());

        // 4. 远端版本低于当前版本不报告更新（防降级）
        mgr.set_test_overrides(format!("{origin}/downloads/older-latest.json"), true);
        let latest = mgr.check_for_updates(false, noop).await.unwrap();
        assert_eq!(latest.stage, "latest");

        srv_handle.abort();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_plan_b_script_converges_to_fixed_exe_and_deletes_legacy_versions() {
        let root = std::env::temp_dir().join(format!(
            "okaylyric-planb-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let target_dir = root.join("app_dir");
        let updates_dir = root.join("updates");
        let work_dir = updates_dir.join("apply-test");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();

        // 模拟用户目录里放着旧版本带版本号的 EXE 和更早的历史版本
        let old_exe = target_dir.join("OKayLyric-0.2.2-windows-x64.exe");
        let ancient_exe = target_dir.join("OKayLyric-0.2.1-windows-x64.exe");
        let ancient_sha = target_dir.join("OKayLyric-0.2.1-windows-x64.exe.sha256");
        let unrelated = target_dir.join("notes.txt");
        std::fs::write(&old_exe, b"old-binary-0.2.2").unwrap();
        std::fs::write(&ancient_exe, b"old-binary-0.2.1").unwrap();
        std::fs::write(&ancient_sha, b"old-sha").unwrap();
        std::fs::write(&unrelated, b"keep-me").unwrap();

        let new_bytes = b"NEW-OKAYLYRIC-0.3.0-BINARY-CONTENT".to_vec();
        let digest = Sha256::digest(&new_bytes);
        let expected_sha: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let downloaded = updates_dir.join("OKayLyric-0.3.0-windows-x64.exe");
        std::fs::write(&downloaded, &new_bytes).unwrap();

        let cfg = WindowsApplyConfig {
            old_pid: 0,
            old_exe: old_exe.clone(),
            target_dir: target_dir.clone(),
            downloaded_exe: downloaded.clone(),
            expected_sha256: expected_sha,
            updates_dir: updates_dir.clone(),
            launch_new_exe: false,
            sync_shortcuts_and_autostart: false,
        };
        let ps_path = work_dir.join("apply-update.ps1");
        write_utf8_bom_file(&ps_path, &build_windows_apply_script(&cfg, &work_dir)).unwrap();

        let output = std::process::Command::new("powershell.exe")
            .env_remove("PSModulePath")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&ps_path)
            .output()
            .unwrap();
        let log_body = std::fs::read_to_string(updates_dir.join("update.log")).unwrap_or_default();
        assert!(
            output.status.success(),
            "PowerShell 方案 B 更新脚本执行失败 (code={:?})\nstdout: {}\nstderr: {}\nlog: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            log_body,
        );

        let fixed_exe = target_dir.join("OKayLyric.exe");
        assert!(fixed_exe.is_file(), "未生成固定名 OKayLyric.exe");
        assert_eq!(std::fs::read(&fixed_exe).unwrap(), new_bytes);
        assert!(!old_exe.exists(), "旧版本 0.2.2 EXE 应被删除");
        assert!(!ancient_exe.exists(), "历史版本 0.2.1 EXE 应被清理");
        assert!(!ancient_sha.exists(), "历史校验文件应被清理");
        assert!(!downloaded.exists(), "已消费更新缓存包应被清理");
        assert!(unrelated.is_file(), "同目录用户无关文件不得误删");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_plan_b_script_rolls_back_on_hash_mismatch() {
        let root = std::env::temp_dir().join(format!(
            "okaylyric-planb-rollback-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let target_dir = root.join("app_dir");
        let updates_dir = root.join("updates");
        let work_dir = updates_dir.join("apply-rollback");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();

        let existing_exe = target_dir.join("OKayLyric.exe");
        std::fs::write(&existing_exe, b"ORIGINAL-GOOD-BINARY").unwrap();
        let bad_pkg = updates_dir.join("OKayLyric-0.3.0-windows-x64.exe");
        std::fs::write(&bad_pkg, b"CORRUPTED-PAYLOAD").unwrap();

        let cfg = WindowsApplyConfig {
            old_pid: 0,
            old_exe: existing_exe.clone(),
            target_dir: target_dir.clone(),
            downloaded_exe: bad_pkg,
            expected_sha256: "0".repeat(64),
            updates_dir: updates_dir.clone(),
            launch_new_exe: false,
            sync_shortcuts_and_autostart: false,
        };
        let ps_path = work_dir.join("apply-update.ps1");
        write_utf8_bom_file(&ps_path, &build_windows_apply_script(&cfg, &work_dir)).unwrap();

        let output = std::process::Command::new("powershell.exe")
            .env_remove("PSModulePath")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&ps_path)
            .output()
            .unwrap();
        let log_body = std::fs::read_to_string(updates_dir.join("update.log")).unwrap_or_default();
        assert!(!output.status.success(), "校验不匹配时脚本应失败退出");
        assert!(
            log_body.contains("更新安装包二次校验未通过"),
            "回滚测试应命中校验失败分支而非脚本异常: stderr={}, log={}",
            String::from_utf8_lossy(&output.stderr),
            log_body,
        );
        assert_eq!(
            std::fs::read(&existing_exe).unwrap(),
            b"ORIGINAL-GOOD-BINARY",
            "失败后原有 OKayLyric.exe 必须完好保留"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn download_rejects_loopback_when_loopback_not_explicitly_enabled() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "okaylyric-loopback-reject-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mgr = UpdateManager::new("0.2.2", "windows", tmp_dir.join("updates"));
        {
            let mut st = mgr.status.lock().unwrap();
            st.stage = "available".to_string();
            st.release = Some(UpdateReleaseInfo {
                version: "0.3.0".to_string(),
                download_url: "http://127.0.0.1:19999/OKayLyric.exe".to_string(),
                sha256: "a".repeat(64),
                expected_bytes: 1024,
                release_notes: String::new(),
                package_kind: "win-exe".to_string(),
                source_name: "okayblog.me".to_string(),
            });
        }
        let noop: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let err = mgr.download_update(noop).await.unwrap_err();
        assert!(err.contains("安全域名"));
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
