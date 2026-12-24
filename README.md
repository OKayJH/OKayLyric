# OKayLyric

OKayLyric 是一款支持 **Windows 10/11、Android 与 iPhone (iOS)** 的实时识曲与持续同步歌词软件，基于开源项目 [Cadence](https://github.com/Hardik500/cadence) 的核心算法与极简悬浮美学重构，深度增强了多源音频采集、中文曲库、移动端原生体验与桌面无线副屏能力。

无论是在电脑上播放音乐、短视频、直播或游戏配乐，还是用手机听歌或将手机放在音箱旁监听环境音乐，软件都能自动识别曲目、锁定精准秒数并平滑滚动歌词；曲目结束或切歌后自动无缝衔接下一首。

## 核心功能

### Windows 桌面端
- **多源音频采集**：
  - **智能模式（默认）**：接入 Windows 系统媒体传输控制（SMTC），主流播放器输出曲目与进度时即时同步；无媒体标签场景（短视频、直播、网页视频等）自动切入系统内录声纹识别。
  - **系统内录模式（WASAPI Loopback）**：捕获默认或指定播放设备系统声音，内置静音无帧定时补帧机制防止采集阻塞。
  - **麦克风监听模式**：支持枚举与热切换麦克风设备，内置自适应底噪门限与平滑增益归一化。
  - **热插拔容错**：实时监听插拔耳机、切换蓝牙音箱并自动重建采集流。
- **Cadence 风格桌面悬浮窗与托盘控制**：
  - 无边框透明圆角悬浮窗，提供「深色流光」「浅色磨砂」「纯净悬浮」三种风格与「多行沉浸」「双行紧凑」「单行悬浮」三种布局。
  - 默认极净态隐藏边框与按钮，鼠标悬停显现微控制条；支持鼠标穿透锁定、多屏高 DPI 位置记忆、系统托盘主导菜单、开机自启与单实例保护。
- **局域网手机扫码副屏**：
  - 在偏好设置「手机副屏」或托盘菜单「手机扫码副屏…」中开启后，生成随机配对口令与二维码。
  - Android 与 iPhone 在同一局域网扫码即可全屏同步电脑端当前歌词（支持添加到主屏幕、横屏桌面立架与防息屏），并可远程暂停监听、重新识别与微调时间偏移。

### Android 与 iPhone (iOS) 原生端
- **Android 8.0+（ARM64 APK）**：
  - 复用同一套 Rust 声纹识别、同步状态机与多源歌词引擎。
  - 支持后台麦克风持续听歌识曲、通知媒体监听直连本机音乐播放器（如 Spotify、网易云、QQ 音乐等）进度，以及 Android 10+ 系统音频内录（取决于目标应用是否允许音频捕获）。
  - 内置系统级悬浮歌词条，可在其他应用上方持续显示当前句与译文/下一句，支持自由拖动与触摸穿透锁定。
- **iPhone / iPad（iOS 15+ 未签名 IPA）**：
  - 复用同一套 Rust 声纹识别、同步状态机与多源歌词引擎。
  - 支持与音乐应用混音共存的后台麦克风持续识曲，并支持授权读取 Apple Music 当前曲目与精准秒数。
  - 内置画中画（PiP）悬浮歌词模式，切到桌面或其他应用时以系统画中画悬浮窗持续更新当前歌词。

### 通用核心能力
- **高精度时间轴与持续状态机**：五态有限状态机（`Idle` → `Listening` → `Recognizing` → `Synced` ⇄ `Resyncing`），前置 VAD 能量与频谱活跃度检测，单调时钟消除网络往返耗时，后台低频静默纠偏，并按音频输出设备独立记忆手动偏移。
- **多源时间轴歌词与本地缓存**：并发查询 LRCLIB 与网易云公开歌词源，自动清洗歌名并执行 3 秒时长差过滤，支持逐字卡拉 OK 扫色与双语翻译弱化显示，内置 SQLite 持久化歌词缓存与听歌历史。

## Windows 默认快捷键

| 快捷键 | 功能 | 说明 |
| --- | --- | --- |
| `Ctrl+Alt+L` | 显示 / 隐藏悬浮歌词窗 | 全局生效，可在偏好设置自定义 |
| `Ctrl+Alt+P` | 暂停 / 恢复持续监听 | 全局生效，暂停后停止识曲请求 |
| `Ctrl+Alt+K` | 锁定 / 解锁鼠标穿透 | 全局生效，锁定后不干扰游戏与办公 |
| `Ctrl+Alt+Left` / `[` | 歌词时间偏移 `-0.1s` | 窗口聚焦时按 `Shift+[` 为 `-0.5s` |
| `Ctrl+Alt+Right` / `]` | 歌词时间偏移 `+0.1s` | 窗口聚焦时按 `Shift+]` 为 `+0.5s` |
| `R` | 重新识别当前播放歌曲 | 窗口聚焦时生效 |

## 获取安装包与三端构建

### 方式一：通过 GitHub Actions 云构建获取三端安装包（推荐）

仓库内置 `.github/workflows/build.yml`，每次推送或手动触发后自动产出三个平台的构建产物（可在 GitHub 仓库的 **Actions → 对应构建记录 → Artifacts** 下载）：

| 产物名称 | 适用平台 | 安装与使用方式 |
| --- | --- | --- |
| `OKayLyric-windows-x64` | Windows 10/11 (x64) | 解压运行 `OKayLyric.exe` |
| `OKayLyric-android-arm64-apk` | Android 8.0+ (ARM64) | 下载 `OKayLyric-android-arm64.apk` 直接安装，按引导授予麦克风、悬浮窗与通知媒体读取权限 |
| `OKayLyric-ios-unsigned-ipa` | iOS 15+ (ARM64) | 下载 `OKayLyric-ios-unsigned.ipa`，使用 AltStore、SideStore、Sideloadly 或自有 Apple 开发者证书签名安装 |

### 方式二：手机零安装直接使用（局域网扫码副屏）

1. 在 Windows 运行 `OKayLyric.exe`。
2. 右键系统托盘选择「手机扫码副屏…」，或在主界面打开「偏好设置 → 手机副屏」，开启「开启局域网手机副屏」。
3. 确保手机与电脑处于同一 Wi-Fi，用手机相机扫描二维码即可打开全屏同步歌词；在 Safari 或 Chrome 中选择「添加到主屏幕」可获得接近原生应用的全屏观感。

### 方式三：Windows 本地源码构建

前置依赖：Rust (`stable-x86_64-pc-windows-msvc`)、Visual Studio Build Tools、Node.js 20+、WebView2 Runtime。

```powershell
# 运行全部核心模块单元测试
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1 -TestOnly

# 编译 Release 可执行文件（产出位于 target\release\OKayLyric.exe）
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1

# 编译并生成 Windows 安装程序（NSIS）
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1 -Bundle
```

## 数据与日志路径

- **Windows**：默认位于 `%APPDATA%\okay\OKayLyric\`（支持 `OKAYLYRIC_DATA_DIR` 环境变量覆盖），包含 `settings.json`、`okaylyric.db` 与 `logs\okaylyric.log`（超过 2 MB 自动轮转）。
- **Android / iOS**：保存在系统分配的应用私有数据目录中，卸载应用时随系统一并清理。

## 常见问题排查

1. **Windows 一直停留在「等待播放音乐」**：确认目标音频输出至系统默认播放设备，或在托盘「播放设备（内录）」中切换至实际发声设备。
2. **手机扫码后无法打开局域网副屏**：确认手机与电脑连接同一无线局域网（非访客隔离网络），并在 Windows 防火墙提示时允许 `OKayLyric.exe` 访问专用网络。
3. **Android 内录无法捕获某些音乐软件声音**：Android 系统允许应用主动禁止第三方录音内录；此时可在「偏好设置 → 权限与悬浮」授予「媒体会话读取」权限直连播放进度，或切换至麦克风模式识别外放音乐。
4. **iPhone 切后台后如何悬浮看歌词**：点击界面底部「画中画」或在「偏好设置 → 权限与悬浮」中开启「开启画中画悬浮歌词」，系统会以标准画中画小窗持续滚动当前歌词。
5. **蓝牙耳机歌词略快或略慢**：软件会自动识别常见蓝牙设备并补偿延迟，也可在界面或副屏上使用 `-0.1s` / `+0.1s` 微调并按设备持久化记住。

## 开源许可

本项目基于 [GPL-3.0-or-later](LICENSE) 开源许可发布。声纹特征提取算法源自 [SongRec](https://github.com/marin-m/SongRec) 与 [Cadence](https://github.com/Hardik500/cadence)。
