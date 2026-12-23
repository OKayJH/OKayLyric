# OKayLyric 系统架构设计

OKayLyric 是一款面向 Windows 10/11 的轻量级实时识曲与持续同步歌词桌面应用，基于开源项目 [Cadence](https://github.com/Hardik500/cadence) 的核心设计重构并针对 Windows 多源采集与中文曲库场景深度增强。

## 1. 总体分层与目录结构

整个应用运行于单进程原生桌面架构下：Rust 核心负责音频采集、声纹识别、同步状态机、多源歌词与本地 SQLite 持久化；Tauri v2 桌面壳负责无边框透明悬浮窗、鼠标穿透、全局快捷键、系统托盘与单实例保护；Svelte 5 前端负责 60fps 歌词动画渲染与轻量交互面板。

```text
OKayLyric/
├── ARCHITECTURE.md               # 系统架构与状态机设计说明
├── README.md                     # 功能说明、构建运行与排错指南
├── Cargo.toml                    # Rust Workspace 根配置
├── scripts/
│   └── build.ps1                 # Windows 一键编译与打包脚本
├── crates/
│   ├── audio-capture/            # 多源音频采集（WASAPI Loopback/麦克风/热插拔/SMTC/重采样）
│   ├── recognizer/               # 声纹特征提取与识别服务（复用 SongRec/Cadence Shazam 算法）
│   ├── sync-engine/              # 有限状态机、VAD 前置检测、单调时钟与漂移校准
│   └── lyrics-provider/          # 多源歌词（LRCLIB + 网易云）、逐字/双语 LRC 解析、SQLite 缓存与历史
└── app/                          # Tauri v2 桌面壳与 Svelte 5 前端界面
    ├── src/                      # 悬浮窗、歌词滚动、悬停控制条、紧凑设置与历史弹窗
    └── src-tauri/                # 托盘菜单、全局快捷键、鼠标穿透、多屏位置记忆、滚动日志
```

### 模块依赖边界

```mermaid
flowchart TD
    UI["app (Tauri v2 + Svelte 5)<br/>悬浮窗 / 悬停条 / 托盘 / 设置与历史"] --> Engine["sync-engine<br/>五态状态机 / VAD / 单调时钟 / 漂移校准"]
    UI --> Audio["audio-capture<br/>WASAPI Loopback / 麦克风 / 设备热插拔 / SMTC"]
    UI --> Lyrics["lyrics-provider<br/>LRCLIB + 网易云 / LRC-YRC 解析 / SQLite"]
    Engine --> Audio
    Engine --> Rec["recognizer<br/>SongRec FFT 声纹 / Shazam 接口 / 时长补全"]
    Engine --> Lyrics
```

- `audio-capture`：对上只暴露统一 `AudioSource` 接口（16 kHz 单声道 f32 环形缓冲区）、设备枚举/热切换控制与 `MediaSessionEvent`（SMTC 快照），隔离所有 Win32 COM 与 WinRT 细节。
- `recognizer`：对上只暴露异步 `Recognizer` 接口，接收带单调时钟截尾戳的 16 kHz 音频切片，输出曲目元数据、切片末尾时刻对应的歌曲秒数、变速倍率与候选录音偏移列表。
- `lyrics-provider`：负责多源并发歌词拉取、歌名清洗、时长差值过滤、标准/逐字/双语 LRC 解析，以及本地 SQLite 歌词缓存、设备级偏移存储和听歌历史记录。
- `sync-engine`：纯异步无界面核心，不直接触碰窗口系统，仅通过指令通道接收用户与设备控制，并以统一状态快照驱动界面刷新。
- `app`：订阅引擎快照并推送至前端；前端以 `requestAnimationFrame`（约 16ms 刷新）依据锚点时间与播放速率平滑外推歌词位置。

## 2. 有限状态机与时间同步模型

### 2.1 五态流转设计

状态机严格定义为 `Idle` → `Listening` → `Recognizing` → `Synced` ⇄ `Resyncing`，并支持手动暂停持续监听。

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Listening: 检测到有效音频活动 (VAD 超过门限)
    Idle --> Synced: 智能模式下 SMTC 报告有效正在播放曲目
    Listening --> Recognizing: 累积足量音频窗口 (默认 5s)
    Listening --> Idle: 音频持续静音或用户暂停监听
    Recognizing --> Synced: 声纹命中曲目与时间偏移
    Recognizing --> Listening: 未命中进入退避冷却或网络重试
    Recognizing --> Idle: 音频停止或用户暂停监听
    Synced --> Resyncing: 周期到达 (28s) / 静音间隙 / 能量突变
    Resyncing --> Synced: 确认同曲并平滑校准时钟，或防抖确认后无缝切歌
    Resyncing --> Listening: 连续未命中回退重识
    Synced --> Listening: 播放超过歌曲总时长末尾，准备下一首
    Synced --> Idle: 音乐持续停止超时 (30s) 或用户暂停监听
```

### 2.2 RTT 延迟补偿与时钟校准

1. **单调时钟消除网络耗时**：
   - 采集层每帧写入 16 kHz 样本时以系统单调时钟记录 `clip_end`。
   - 识曲内核对长度 `sent_secs` 的音频切片返回切片起始处偏移 `raw_offset` 与语速倍率 `rate`，统一换算为切片末尾时刻对应的歌曲进度：`recognized_offset = raw_offset + sent_secs * rate`。
   - 识别响应在 `response_at` 到达时，无论网络往返耗时 `rtt = response_at - request_sent_at` 多长，时钟锚点始终锚定在 `(t = clip_end, pos = recognized_offset)`。
   - 任意渲染时刻 `now` 的有效展示位置计算公式：
     $$\text{effective\_position}(now) = \text{recognized\_offset} + \text{rate} \cdot (now - \text{clip\_end}) - \text{output\_latency} + \text{lead} + \text{device\_offset}$$
   - 其中 `output_latency` 为内录听觉延迟补偿（有线约 30ms，蓝牙自动切至 200ms，麦克风为 0ms），`lead` 为视觉阅读提前量（150ms），`device_offset` 为按音频输出设备持久化保存的用户微调偏移。
2. **低频静默纠偏与防闪烁切换**：
   - 进入 `Synced` 后由本地时钟稳定推进；后台切入 `Resyncing` 时前端歌词保持连续滚动不重载。
   - 误差判定策略：
     - 绝对误差 `<= 400ms`：折叠进最小二乘线性回归（速率夹持在基准速率 `±2%`），无跳变平滑收敛；
     - `400ms < |误差| <= 2.0s`：平滑单步修正锚点，不重置歌词组件；
     - `|误差| > 2.0s`：判定为用户拖动进度（Seek），立即重设锚点与回归历史。
   - 换歌防抖：若静默纠偏识别到不同曲目，在无 SMTC 明确一致提示时记录为待确认曲目，待快速复核再次一致后平滑淡入切换并写入听歌历史，防止伴奏段落或串烧误切。

## 3. Windows 多源音频采集与容错

- **WASAPI Loopback 静音补帧**：采用 Windows 原生 WASAPI `IAudioCaptureClient` 与事件加 40ms 超时混合等待循环；当系统无任何音频播放、驱动不触发数据包回调时，依据单调时钟流逝自动向环形缓冲区补写对应样本数的静音零帧，彻底消除 Loopback 无帧阻塞与静音检测停滞。
- **麦克风增益归一化与底噪门限**：对麦克风输入按窗统计峰值并动态归一化至 0.8 满幅（上限 64 倍），结合能量与过零率构成的活跃度门限过滤风扇与电流底噪。
- **热插拔事件监听**：通过 COM `IMMNotificationClient` 实时监听默认设备切换、设备拔出与状态变化，并叠加流异常退避重连，插拔耳机或切换蓝牙音箱时自动重建采集流并加载对应设备的偏移配置。
- **SMTC 智能辅助**：在「智能模式」下实时监听 Windows 媒体传输控制会话，主流播放器具备有效进度时零延迟呈现并由声纹后台校对视频片头差值；在刷短视频、游戏、网页无媒体标签场景，或切换至「系统内录（纯声纹）」「麦克风监听」模式时，完全由声纹驱动。

## 4. 多源歌词与 SQLite 持久化

- **多源并发与时长过滤**：并发查询 LRCLIB 与网易云音乐公开歌词接口（可在设置中关闭中文源），检索前清洗括号标签、版本后缀、全半角与多余歌手分隔符；对候选歌词强制比对总时长，优先采用误差在 3 秒以内的同步版本，并对多份同曲上传采用中位数共识挑选时间轴最稳妥的一份。
- **逐字与双语支持**：同时解析标准 LRC（含一行多时间戳、毫秒精度、`[offset]` 偏移）、增强型逐字 `<mm:ss.xx>`、网易云逐字 YRC 与翻译 `tlyric`，按时间戳容差合并为统一行结构，前端按能力自动呈现卡拉 OK 逐字扫色或平滑逐行高亮。
- **本地 SQLite 数据库**：默认存放于 `%APPDATA%\okay\OKayLyric\okaylyric.db`（支持环境变量覆盖用于隔离运行），存储 `lyrics_cache`（歌词与未命中缓存）、`device_offsets`（按音频设备记录手动偏移）和 `recognition_history`（听歌历史）。

## 5. 对 Cadence 的复用与改进清单

| 维度 | 复用自 Cadence 的核心资产 | OKayLyric 针对 Windows 的重构与增强 |
| --- | --- | --- |
| 声纹内核 | SongRec 2048 点 FFT 峰值算法、二进制签名编码、Shazam 接口与 `timeskew` 变速跟随、多录音 `alternatives` 防跳轴 | 独立拆分为 `recognizer` crate，记录单次识别 RTT 耗时，增强超时、限流与离线结构化降级 |
| 音频采集 | 63 阶 Windowed-Sinc 7kHz 抗混叠重采样、蓝牙输出延迟识别、设备重连退避思路 | 改用原生 Windows WASAPI COM + `IMMNotificationClient` 热插拔；新增 40ms 超时静音补帧、播放/麦克风全设备枚举热切换与底噪门限 |
| 同步与状态机 | 单调时钟锚点模型、最小二乘漂移拟合、SMTC 与视频片头差值学习 | 显式化五态有限状态机（含 `Resyncing` 与暂停监听态）、按音频输出设备持久化偏移、VAD 能量加频谱活跃度检测 |
| 歌词与数据 | LRCLIB 搜索与中位数共识选优、版本标签识别 | 新增网易云音乐中文源并发查询与超时降级、逐字扫色与双语翻译解析、统一 SQLite 缓存与听歌历史存储 |
| 界面与交互 | 无边框圆角透明窗、Windows Mica、封面三主色流光暗底、40% 锚点缓动歌词与邻近句微模糊、悬停显隐与托盘主导 | 补齐默认极净悬浮态、完整悬停微控制条（切源/暂停/偏移/字号透明度/穿透）、Win32 鼠标穿透锁定、多屏高 DPI 位置记忆、深浅与透明主题、同视觉语言紧凑设置与听歌历史弹窗、开机自启与全中文克制微文案 |
