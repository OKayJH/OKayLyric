# OKayLyric

OKayLyric 是一款面向 Windows 10/11 的轻量级实时识曲与持续同步悬浮歌词软件，基于开源项目 [Cadence](https://github.com/Hardik500/cadence) 的核心算法与视觉理念构建，并针对 Windows 多源音频采集与中文曲库进行深度增强。

无论电脑正在播放音乐、短视频背景声、直播或游戏配乐，还是周围环境中有外放音乐响起，软件均可持续识别曲目、计算秒级时间进度并平滑滚动歌词；曲目播放结束或切歌后自动切换下一首，无需手动反复点击。

## 核心功能

- **Windows 多源音频采集**：
  - **智能模式（默认）**：接入 Windows 系统媒体传输控制（SMTC），主流播放器提供进度时即时同步；无媒体标签场景（如短视频、直播、网页视频）自动无缝切入系统内录声纹识别。
  - **系统内录模式（WASAPI Loopback）**：支持默认或指定播放设备内录，内置静音无帧定时补帧机制防止采集阻塞。
  - **麦克风监听模式**：支持枚举与热切换麦克风设备，内置自适应底噪门限与平滑增益归一化，适配外放音箱或手机播放。
  - **热插拔容错**：实时监听插拔耳机、切换蓝牙设备事件并自动重建采集流。
- **持续识曲与高精度时间轴**：
  - 严格五态状态机（`Idle` → `Listening` → `Recognizing` → `Synced` ⇄ `Resyncing`），前置 VAD 能量与频谱活跃度检测，静音不空转。
  - 全程采用单调时钟锚定切片结束时刻消除网络往返耗时（RTT），同步后由本地时钟驱动平滑滚动，后台按周期及静音间隙/能量突变低频静默纠偏。
  - 支持 `±0.1s` / `±0.5s` 偏移微调，并按音频输出设备独立持久化保存（例如单独记住蓝牙耳机偏移）。
- **多源时间轴歌词与本地缓存**：
  - 并发查询 LRCLIB 与网易云公开歌词源（可在设置中开关中文源），自动清洗歌名/歌手冗余修饰并执行 3 秒时长硬过滤。
  - 支持标准 LRC、逐字卡拉 OK 扫色与双语翻译同步弱化显示。
  - 使用本地 SQLite 持久化歌词缓存、设备级偏移与听歌识别历史。
- **Cadence 风格桌面悬浮体验**：
  - 无边框透明圆角悬浮窗，支持「深色流光」「浅色磨砂」「纯净悬浮」三种风格与「多行沉浸」「双行紧凑」「单行悬浮」三种布局。
  - 默认极净态隐藏边框与按钮，鼠标悬停浮现精简控制条；支持窗口鼠标穿透锁定、多屏高 DPI 位置记忆、系统托盘主导菜单、开机自启与单实例保护。

## 默认快捷键

| 快捷键 | 功能 | 说明 |
| --- | --- | --- |
| `Ctrl+Alt+L` | 显示 / 隐藏悬浮歌词窗 | 全局生效，可在偏好设置自定义 |
| `Ctrl+Alt+P` | 暂停 / 恢复持续监听 | 全局生效，暂停后停止识曲请求 |
| `Ctrl+Alt+K` | 锁定 / 解锁鼠标穿透 | 全局生效，锁定后不干扰游戏与办公 |
| `Ctrl+Alt+Left` / `[` | 歌词时间偏移 `-0.1s` | 窗口聚焦时按 `Shift+[` 为 `-0.5s` |
| `Ctrl+Alt+Right` / `]` | 歌词时间偏移 `+0.1s` | 窗口聚焦时按 `Shift+]` 为 `+0.5s` |
| `R` | 重新识别当前播放歌曲 | 窗口聚焦时生效 |

## 环境要求与构建步骤

### 前置依赖（Windows 10/11 x64）
- Rust 工具链（`stable-x86_64-pc-windows-msvc`）
- Visual Studio Build Tools（MSVC C++ 生成工具与 Windows 10/11 SDK）
- Node.js 20+ 与 npm
- Microsoft Edge WebView2 Runtime（Windows 11 默认自带）

### 一键构建与运行

```powershell
# 运行全部核心模块单元测试
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1 -TestOnly

# 编译 Release 可执行文件（产出位于 target\release\OKayLyric.exe）
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1

# 编译并生成 Windows 安装程序（NSIS）
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1 -Bundle
```

开发调试或直接运行已编译程序：

```powershell
.\target\release\OKayLyric.exe
```

## 数据与日志路径

- 默认数据目录：`%APPDATA%\okay\OKayLyric\`
  - 配置文件：`settings.json`
  - 歌词缓存与听歌历史：`okaylyric.db`
  - 滚动日志：`logs\okaylyric.log`（超过 2 MB 自动轮转至 `okaylyric.old.log`）
- 可通过设置环境变量 `OKAYLYRIC_DATA_DIR` 指定独立数据目录实现配置隔离。

## 常见问题排查

1. **一直停留在「等待播放音乐」**：
   - 确认目标音乐输出到了系统默认播放设备，或在系统托盘右键「播放设备（内录）」中指定实际发声设备。
2. **蓝牙耳机歌词总是略慢或略快**：
   - 软件会自动识别常见蓝牙设备并预设 200ms 延迟补偿；若仍有细微偏差，悬停悬浮窗使用 `-` / `+` 或快捷键微调，调整值会绑定当前蓝牙设备自动记住。
3. **识别出歌名但显示「暂无同步歌词」**：
   - 确认偏好设置中已开启「启用中文歌词源补充」；若全网暂未收录该版本时间轴歌词，悬浮窗会保持柔和提示并自动等待下一首切歌。
4. **锁定鼠标穿透后无法点击悬浮窗**：
   - 按全局快捷键 `Ctrl+Alt+K` 或右键系统托盘取消勾选「锁定鼠标穿透」即可立即恢复交互。

## 开源许可

本项目基于 [GPL-3.0-or-later](LICENSE) 开源许可发布。声纹特征提取算法源自 [SongRec](https://github.com/marin-m/SongRec) 与 [Cadence](https://github.com/Hardik500/cadence)。
