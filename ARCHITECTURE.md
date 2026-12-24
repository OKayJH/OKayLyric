# OKayLyric 系统架构设计

OKayLyric 是一款面向 Windows 10/11、Android 与 iOS 的实时识曲与持续同步歌词应用，基于开源项目 [Cadence](https://github.com/Hardik500/cadence) 的核心算法与视觉体系重构。Windows、Android 与 iPhone 三端默认各自独立完成本地识曲与歌词同步，同时内置跨端双向设备共享机制，支持同一局域网直连与 6 位共享码跨网段同步。

## 1. 总体分层与目录结构

整个项目共享同一套 Rust 核心模块（音频缓冲与重采样、声纹识别、同步状态机、多源歌词与本地 SQLite 缓存），针对桌面端与移动端按平台特性装配外壳与原生音频通道：

```text
OKayLyric/
├── ARCHITECTURE.md                     # 系统架构与跨端设计说明
├── README.md                           # 功能说明、构建运行、移动端安装与排错指南
├── Cargo.toml                          # Rust Workspace 根配置
├── .github/workflows/build.yml         # Windows / Android APK / iOS IPA 三端云构建工作流
├── scripts/
│   └── build.ps1                       # Windows 本地编译与打包脚本
├── crates/
│   ├── audio-capture/                  # 多源音频采集（Windows WASAPI/SMTC + 跨平台 ExternalAudioHandle 与重采样）
│   ├── recognizer/                     # 声纹特征提取与识别服务（复用 SongRec/Cadence 算法）
│   ├── sync-engine/                    # 有限状态机、VAD 前置检测、单调时钟与漂移校准
│   └── lyrics-provider/                # 三源并发歌词（LRCLIB + 网易云 + 酷狗）、繁简归并与严格匹配、逐字/双语 LRC 解析、SQLite 缓存与历史
├── plugins/
│   └── tauri-plugin-mobile-bridge/     # Android(Kotlin) / iOS(Swift) 原生音频采集、媒体会话与悬浮歌词桥接插件
└── app/                                # Tauri v2 跨端外壳与 Svelte 5 前端界面
    ├── src/                            # 桌面悬浮窗、移动端触控布局、设置（含双向设备共享与权限悬浮）与历史弹窗
    └── src-tauri/                      # 三端局域网共享服务与设备发现、远程订阅客户端、桌面托盘/快捷键与移动端调度
```

### 模块依赖边界

```mermaid
flowchart TD
    UI["app (Tauri v2 + Svelte 5)<br/>桌面悬浮窗与扫码副屏 / 移动端触控界面"] --> Engine["sync-engine<br/>五态状态机 / VAD / 单调时钟 / 漂移校准"]
    UI --> Audio["audio-capture<br/>Windows WASAPI+SMTC / ExternalAudioHandle"]
    UI --> Bridge["tauri-plugin-mobile-bridge<br/>Android Kotlin / iOS Swift 原生能力"]
    UI --> Lyrics["lyrics-provider<br/>LRCLIB + 网易云 + 酷狗 / 严格匹配 / SQLite"]
    Bridge --> Audio
    Engine --> Audio
    Engine --> Rec["recognizer<br/>SongRec FFT 声纹 / Shazam 接口 / 误识过滤"]
    Engine --> Lyrics
```

- `audio-capture`：对上暴露统一 `AudioSource` 接口（16 kHz 单声道 f32 环形缓冲区）与 `MediaSessionInfo`。在 Windows 上运行原生 WASAPI 与 SMTC 监听；在 Android 与 iOS 上通过 `ExternalAudioHandle` 接收原生采集层注入的 PCM 音频块，自动重采样、降噪并送入环形缓冲区。
- `recognizer`：异步识别 16 kHz 音频切片，过滤频偏与速偏矛盾的低置信误匹配，命中后立即返回曲目元数据、切片末尾时刻对应的歌曲秒数、变速倍率与候选录音偏移列表，并记录网络往返耗时（RTT）。
- `lyrics-provider`：并发拉取 LRCLIB、网易云与酷狗公开歌词源，执行全半角与常见繁简归一化、严格歌名校验、翻唱/伴奏/童声/钢琴版隔离与时长比对，解析标准/逐字/双语 LRC，并通过内置编译的 SQLite 持久化缓存、设备级偏移与听歌历史（无需系统外部动态库，支持 Android 与 iOS 交叉编译）。
- `sync-engine`：纯异步无界面核心，不直接接触窗口系统，仅通过指令通道接收音频切换、媒体会话与偏移控制，向外广播状态快照。
- `plugins/tauri-plugin-mobile-bridge`：封装移动端平台专属能力并通过 Tauri 原生 `Channel` 将 PCM 音频流与系统媒体会话推送给 Rust 核心。
- `app`：在桌面端提供无边框透明悬浮窗、托盘菜单、全局快捷键、鼠标穿透与局域网无线副屏；在移动端提供安全区适配、触控控制条与原生悬浮歌词入口。

## 2. 有限状态机与时间同步模型

### 2.1 五态流转设计

状态机定义为 `Idle` → `Listening` → `Recognizing` → `Synced` ⇄ `Resyncing`，支持手动暂停与恢复持续监听。

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Listening: 检测到有效音频活动 (VAD 超过门限)
    Idle --> Synced: 智能模式下系统媒体会话报告正在播放曲目
    Listening --> Recognizing: 累积足量音频窗口 (默认 3s 快速首识)
    Listening --> Idle: 音频持续静音或用户暂停监听
    Recognizing --> Synced: 声纹命中曲目与时间偏移 (短切片 4s 后自动 6s 长切片静默复核)
    Recognizing --> Listening: 未命中进入快速递进重试 (1.5s / 2.5s / 4.0s) 或冷却
    Recognizing --> Idle: 音频停止或用户暂停监听
    Synced --> Resyncing: 周期到达 (28s) / 静音间隙 / 显著能量突变
    Resyncing --> Synced: 确认同曲平滑校准，或连续两次新曲命中且进度递增后切歌
    Resyncing --> Listening: 关闭保持模式时连续未命中回退重识
    Synced --> Listening: 关闭保持模式时曲目播完或静音超时退回待机 (保持模式默认停留直至下一首)
```

### 2.2 RTT 延迟补偿与时钟校准

1. **单调时钟消除网络耗时**：
   - 采集层每帧写入 16 kHz 样本时以单调时钟记录 `clip_end`。
   - 识曲内核返回切片起始处偏移 `raw_offset` 与速率 `rate`，换算为切片末尾对应的歌曲进度：`recognized_offset = raw_offset + sent_secs * rate`。
   - 无论网络往返耗时多长，时钟锚点始终固定于 `(t = clip_end, pos = recognized_offset)`。
   - 渲染时刻 `now` 的有效展示位置公式：
     $$\text{effective\_position}(now) = \text{recognized\_offset} + \text{rate} \cdot (now - \text{clip\_end}) - \text{output\_latency} + \text{lead} + \text{device\_offset}$$
2. **低频静默纠偏与防闪烁切换**：
   - 绝对误差不超过 400ms 时折叠进最小二乘线性回归（速率夹持在基准速率 `±2%`），无跳变平滑收敛。
   - 误差介于 400ms 与 2.0s 之间时单步修正锚点，不重置歌词界面。
   - 误差超过 2.0s 时判定为用户拖动进度，立即重设锚点与回归历史。
   - 静默纠偏命中不同曲目时经防抖复核再平滑淡入切歌，防止伴奏段误切。

## 3. 多平台音频采集与悬浮方案

| 平台 | 音频采集方式 | 媒体会话直连 | 跨应用悬浮歌词 | 平台系统限制 |
| --- | --- | --- | --- | --- |
| Windows 10/11 | 原生 WASAPI Loopback（40ms 超时静音补帧）+ 麦克风 + `IMMNotificationClient` 热插拔 | Windows SMTC | 无边框透明置顶窗 + 鼠标穿透锁定 | 无额外限制 |
| Android 8.0+ (API 26+) | 前台服务 `AudioRecord` 麦克风采集 + Android 10+ `AudioPlaybackCapture` 系统内录 | `NotificationListenerService` + `MediaSessionManager` | `TYPE_APPLICATION_OVERLAY` 原生悬浮歌词条（支持拖动与触摸穿透） | 部分音乐软件会主动禁止第三方内录，此时自动使用媒体会话直连或麦克风识曲 |
| iOS 15+ | `AVAudioSession`（`.playAndRecord` + `.mixWithOthers`）+ `AVAudioEngine` 后台音频采集 | `MPMusicPlayerController` 读取系统音乐 | `AVPictureInPictureController` + `AVSampleBufferDisplayLayer` 画中画悬浮歌词 | 系统禁止应用级全局悬浮窗与读取第三方音乐软件进度，跨应用展示采用标准画中画形态 |
| 跨端双向共享（局域网 / 跨网段） | 任意端（Windows / Android / iOS）均可选择局域网直连或 6 位码跨网段共享，亦支持浏览器扫码直连 | 复用共享源实时结果 | 接收端保持原生悬浮窗、画中画或全屏浏览体验，并反向转发暂停、重识与偏移微调 | 局域网直连需同一网段；跨网段共享支持不同无线网络与移动数据 |

### 跨端双向共享机制

- **默认完全独立**：Windows、Android 与 iPhone 安装后均在本地独立运行音频采集、声纹识别、状态机与多源歌词，不依赖其他设备。
- **局域网直连模式**：在「偏好设置 → 设备共享」选择「局域网直连」并开启共享后，绑定局域网端口（默认 `18765`），自动过滤代理虚拟网卡并支持手动切换真实物理网卡，生成 6 位数字配对码与矢量二维码，同时通过局域网广播（端口 `18766`）公布设备名与在播曲目（绝不广播配对码）。
- **跨网段共享模式**：选择「跨网段共享」并开启后，通过博客轻量内存中转生成 6 位数字跨网段共享码与外网二维码（`https://okayblog.me/lyric-sync/?code=XXXXXX`）；房间仅驻留内存并在闲置 15 分钟后自动销毁，主机仅在歌词或状态实质变化与低频校时时推送，另一台电脑或手机直接输入 6 位共享码即可跨越不同网段或移动网络实时同步并远程控制。
- **循环防护与浏览器访问**：接收端自动暂停本机采集并关闭本机共享以防循环转发；未安装原生客户端的手机或平板同样可直接扫码在浏览器全屏同步当前歌词。

## 4. 对 Cadence 的复用与改进清单

| 维度 | 复用自 Cadence 的核心资产 | OKayLyric 的重构与扩展 |
| --- | --- | --- |
| 声纹内核 | SongRec 2048 点 FFT 峰值算法、二进制签名编码、Shazam 接口与 `timeskew` 变速跟随、多录音 `alternatives` 防跳轴 | 独立拆分为 `recognizer` crate，记录 RTT 耗时，增强超时、限流与离线结构化降级 |
| 音频采集 | 63 阶 Windowed-Sinc 7kHz 抗混叠重采样、蓝牙输出延迟识别、设备重连退避思路 | 新增 Windows 原生 WASAPI 40ms 超时静音补帧与热插拔、Android 前台录音与系统内录、iOS `AVAudioEngine` 混音采集与统一 `ExternalAudioHandle` |
| 同步与状态机 | 单调时钟锚点模型、最小二乘漂移拟合、媒体会话与片头差值学习 | 显式化五态有限状态机、按输出设备持久化偏移、VAD 能量加频谱活跃度检测、移动端离线悬浮歌词定时推送 |
| 歌词与数据 | LRCLIB 搜索与中位数共识选优、版本标签识别 | 新增网易云中文源并发查询与超时降级、逐字扫色与双语翻译解析、内置编译 SQLite 跨端本地缓存与听歌历史 |
| 界面与交互 | 无边框圆角透明窗、封面三主色流光暗底、40% 锚点缓动歌词与邻近句微模糊、悬停显隐与托盘主导 | 补齐桌面极净悬浮态、悬停微控制条、鼠标穿透、多屏位置记忆、紧凑设置与历史弹窗、局域网扫码副屏以及 Android/iOS 触控与原生悬浮窗/画中画体验 |
