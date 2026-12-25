//! Windows 原生 WASAPI 采集实现：
//! - 支持系统内录（WASAPI Loopback）与麦克风采集；
//! - 支持按指定设备 ID 或系统默认设备打开与热切换；
//! - 显式处理 WASAPI Loopback 系统静音无帧阻塞（超时定时补写静音帧）；
//! - 注册 COM `IMMNotificationClient` 监听设备热插拔与默认设备变更并平滑重建流。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::resample::Resampler;
use crate::ring::{AudioSource, MicHighPass, MicProcessor, RingBuffer, SAMPLE_RATE};

/// 环形缓冲区保留时长（秒），满足 Shazam 最长 12 秒指纹窗口及重采样余量。
pub const RING_SECONDS: f64 = 15.0;

/// 采集来源类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioInputKind {
    SystemLoopback,
    Microphone,
}

/// 枚举出的音频端点信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub kind: AudioInputKind,
    pub is_default: bool,
    pub is_bluetooth: bool,
}

/// 设备变更回调类型。
pub type DeviceChangeCallback = Arc<dyn Fn(Vec<AudioDeviceInfo>) + Send + Sync>;

/// 根据连续失败次数计算指数退避等待时长（上限 10 秒）。
pub fn reopen_backoff(failures: u32) -> Duration {
    match failures {
        0 => Duration::from_millis(350),
        n => Duration::from_millis(500u64 << (n - 1).min(5)).min(Duration::from_secs(10)),
    }
}

/// 判断设备名称是否属于蓝牙音频设备（用于自动施加蓝牙声画延迟补偿）。
pub fn detect_bluetooth_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("bluetooth")
        || lower.contains("airpods")
        || lower.contains("hands-free")
        || lower.contains("buds")
        || lower.contains("freebuds")
        || lower.contains("wh-1000")
        || lower.contains("wf-1000")
        || lower.contains("bose")
        || lower.contains("蓝牙")
}

/// 采集流控制器，持有后台线程与共享环形缓冲区。
pub struct AudioCaptureHandle {
    ring: Arc<RingBuffer>,
    stop_flag: Arc<AtomicBool>,
    #[cfg(windows)]
    stop_event: usize,
    thread: Option<JoinHandle<()>>,
    pub input_kind: AudioInputKind,
    pub requested_device_id: Option<String>,
}

impl AudioCaptureHandle {
    pub fn source(&self) -> Arc<dyn AudioSource> {
        self.ring.clone()
    }

    pub fn ring(&self) -> Arc<RingBuffer> {
        self.ring.clone()
    }

    /// 启动音频采集线程；即使当前暂无可用设备也会在后台自动退避重试而不崩溃。
    pub fn start(
        input_kind: AudioInputKind,
        device_id: Option<String>,
        on_devices_changed: Option<DeviceChangeCallback>,
    ) -> Result<Self, String> {
        #[cfg(windows)]
        {
            start_windows_capture(input_kind, device_id, on_devices_changed)
        }
        #[cfg(not(windows))]
        {
            let _ = on_devices_changed;
            let ring = Arc::new(RingBuffer::new(RING_SECONDS));
            ring.set_error("当前平台不支持 Windows WASAPI 音频采集");
            Ok(Self {
                ring,
                stop_flag: Arc::new(AtomicBool::new(false)),
                thread: None,
                input_kind,
                requested_device_id: device_id,
            })
        }
    }
}

impl Drop for AudioCaptureHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        unsafe {
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::Threading::SetEvent;
            if self.stop_event != 0 {
                let _ = SetEvent(HANDLE(self.stop_event as *mut core::ffi::c_void));
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        #[cfg(windows)]
        unsafe {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            if self.stop_event != 0 {
                let _ = CloseHandle(HANDLE(self.stop_event as *mut core::ffi::c_void));
                self.stop_event = 0;
            }
        }
    }
}

/// 枚举当前系统所有可用的播放设备与麦克风设备。
pub fn enumerate_devices() -> Vec<AudioDeviceInfo> {
    #[cfg(windows)]
    {
        enumerate_windows_devices()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;
    use windows::core::{implement, GUID, PCWSTR, PWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WAIT_OBJECT_0,
    };
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, eRender, EDataFlow, ERole, IAudioCaptureClient, IAudioClient,
        IMMDevice, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
        WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
    use windows::Win32::Media::Multimedia::{
        KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

    const WAVE_FORMAT_PCM_TAG: u16 = 1;
    const SUBTYPE_PCM_GUID: GUID =
        GUID::from_values(0x0000_0001, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
    const FAILURES_BEFORE_REPORT: u32 = 3;
    const STABLE_SECS: u64 = 5;
    /// 无帧达到该阈值即执行静音补帧，避免 Loopback 静音期阻塞时间轴。
    const SILENCE_PAD_THRESHOLD_MS: u64 = 40;

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init_mta() -> Self {
            unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                let should_uninit = hr == S_OK || hr == S_FALSE;
                if !should_uninit && hr != RPC_E_CHANGED_MODE {
                    log::warn!("COM 初始化返回异常: {hr:?}");
                }
                Self { should_uninit }
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    #[implement(IMMNotificationClient)]
    struct HotplugClient {
        dirty: Arc<AtomicBool>,
        notify_event: usize,
        on_change: Mutex<Option<DeviceChangeCallback>>,
    }

    impl HotplugClient {
        fn trigger(&self) {
            self.dirty.store(true, Ordering::SeqCst);
            unsafe {
                if self.notify_event != 0 {
                    let _ = SetEvent(HANDLE(self.notify_event as *mut c_void));
                }
            }
            if let Ok(guard) = self.on_change.lock() {
                if let Some(cb) = guard.as_ref() {
                    let cb_clone = cb.clone();
                    // 异步到新线程枚举，避免在 COM 回调线程内重入阻塞
                    let _ = std::thread::Builder::new()
                        .name("okaylyric-dev-enum".to_string())
                        .spawn(move || {
                            let devices = enumerate_windows_devices();
                            cb_clone(devices);
                        });
                }
            }
        }
    }

    impl IMMNotificationClient_Impl for HotplugClient_Impl {
        fn OnDeviceStateChanged(
            &self,
            device_id: &PCWSTR,
            new_state: DEVICE_STATE,
        ) -> windows::core::Result<()> {
            let _ = (device_id, new_state);
            log::info!("检测到音频设备状态变化");
            self.trigger();
            Ok(())
        }

        fn OnDeviceAdded(&self, device_id: &PCWSTR) -> windows::core::Result<()> {
            let _ = device_id;
            log::info!("检测到新音频设备接入");
            self.trigger();
            Ok(())
        }

        fn OnDeviceRemoved(&self, device_id: &PCWSTR) -> windows::core::Result<()> {
            let _ = device_id;
            log::info!("检测到音频设备移除");
            self.trigger();
            Ok(())
        }

        fn OnDefaultDeviceChanged(
            &self,
            flow: EDataFlow,
            role: ERole,
            default_device_id: &PCWSTR,
        ) -> windows::core::Result<()> {
            let _ = (flow, role, default_device_id);
            log::info!("检测到系统默认音频设备切换");
            self.trigger();
            Ok(())
        }

        fn OnPropertyValueChanged(
            &self,
            device_id: &PCWSTR,
            key: &PROPERTYKEY,
        ) -> windows::core::Result<()> {
            let _ = (device_id, key);
            Ok(())
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum SampleEncoding {
        Float32,
        Int16,
        Int24Packed,
        Int32,
        Uint8,
    }

    struct OpenedStream {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        device_id: String,
        device_name: String,
        is_bluetooth: bool,
        sample_rate: u32,
        channels: u16,
        encoding: SampleEncoding,
        block_align: usize,
        mix_format_ptr: *mut WAVEFORMATEX,
    }

    impl Drop for OpenedStream {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
                if !self.mix_format_ptr.is_null() {
                    CoTaskMemFree(Some(self.mix_format_ptr as *const c_void));
                    self.mix_format_ptr = std::ptr::null_mut();
                }
            }
        }
    }

    fn pwstr_to_string_and_free(pwstr: PWSTR) -> String {
        if pwstr.is_null() {
            return String::new();
        }
        unsafe {
            let text = pwstr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pwstr.0 as *const c_void));
            text
        }
    }

    fn device_id_of(dev: &IMMDevice) -> String {
        unsafe {
            dev.GetId()
                .map(pwstr_to_string_and_free)
                .unwrap_or_default()
        }
    }

    fn device_name_of(dev: &IMMDevice) -> String {
        unsafe {
            let Ok(store) = dev.OpenPropertyStore(STGM_READ) else {
                return "未知音频设备".to_string();
            };
            let Ok(mut prop) = store.GetValue(&PKEY_Device_FriendlyName) else {
                return "未知音频设备".to_string();
            };
            let text = prop.to_string();
            let _ = PropVariantClear(&mut prop);
            if text.trim().is_empty() {
                "未知音频设备".to_string()
            } else {
                text
            }
        }
    }

    fn create_enumerator() -> Result<IMMDeviceEnumerator, String> {
        unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("创建音频设备枚举器失败: {e}"))
        }
    }

    pub fn enumerate_windows_devices() -> Vec<AudioDeviceInfo> {
        let com_guard = ComGuard::init_mta();
        let _ = &com_guard;
        let Ok(enumerator) = create_enumerator() else {
            return Vec::new();
        };
        let mut list = Vec::new();
        list.extend(enum_flow(&enumerator, eRender, AudioInputKind::SystemLoopback));
        list.extend(enum_flow(&enumerator, eCapture, AudioInputKind::Microphone));
        list
    }

    fn enum_flow(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        kind: AudioInputKind,
    ) -> Vec<AudioDeviceInfo> {
        let mut out = Vec::new();
        unsafe {
            let default_id = enumerator
                .GetDefaultAudioEndpoint(flow, eConsole)
                .ok()
                .map(|d| device_id_of(&d))
                .unwrap_or_default();

            let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else {
                return out;
            };
            let count = collection.GetCount().unwrap_or(0);
            for i in 0..count {
                let Ok(dev) = collection.Item(i) else {
                    continue;
                };
                let id = device_id_of(&dev);
                if id.is_empty() {
                    continue;
                }
                let name = device_name_of(&dev);
                let is_bluetooth = detect_bluetooth_name(&name);
                out.push(AudioDeviceInfo {
                    is_default: id == default_id,
                    id,
                    name,
                    kind,
                    is_bluetooth,
                });
            }
        }
        out
    }

    fn resolve_target_device(
        enumerator: &IMMDeviceEnumerator,
        kind: AudioInputKind,
        requested_id: Option<&str>,
    ) -> Result<IMMDevice, String> {
        let flow = match kind {
            AudioInputKind::SystemLoopback => eRender,
            AudioInputKind::Microphone => eCapture,
        };
        unsafe {
            if let Some(id) = requested_id.filter(|s| !s.trim().is_empty() && *s != "default") {
                let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
                if let Ok(dev) = enumerator.GetDevice(PCWSTR(wide.as_ptr())) {
                    return Ok(dev);
                }
                log::warn!("指定的音频设备不存在，已回退至系统默认设备: {id}");
            }
            enumerator
                .GetDefaultAudioEndpoint(flow, eConsole)
                .map_err(|e| format!("未找到可用的默认音频设备: {e}"))
        }
    }

    fn detect_encoding(fmt: *const WAVEFORMATEX) -> Result<SampleEncoding, String> {
        unsafe {
            let base = *fmt;
            let tag = base.wFormatTag;
            let bits = base.wBitsPerSample;
            if tag == WAVE_FORMAT_IEEE_FLOAT as u16 && bits == 32 {
                return Ok(SampleEncoding::Float32);
            }
            if tag == WAVE_FORMAT_PCM_TAG {
                return match bits {
                    8 => Ok(SampleEncoding::Uint8),
                    16 => Ok(SampleEncoding::Int16),
                    24 => Ok(SampleEncoding::Int24Packed),
                    32 => Ok(SampleEncoding::Int32),
                    other => Err(format!("不支持的 PCM 位深: {other}")),
                };
            }
            if tag == WAVE_FORMAT_EXTENSIBLE as u16 {
                let ext = &*(fmt as *const WAVEFORMATEXTENSIBLE);
                let sub: GUID = ext.SubFormat;
                if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                    return Ok(SampleEncoding::Float32);
                }
                if sub == SUBTYPE_PCM_GUID {
                    return match bits {
                        8 => Ok(SampleEncoding::Uint8),
                        16 => Ok(SampleEncoding::Int16),
                        24 => Ok(SampleEncoding::Int24Packed),
                        32 => Ok(SampleEncoding::Int32),
                        other => Err(format!("不支持的扩展 PCM 位深: {other}")),
                    };
                }
            }
            Err(format!("不支持的音频格式标识: tag={tag}, bits={bits}"))
        }
    }

    fn open_stream(
        enumerator: &IMMDeviceEnumerator,
        kind: AudioInputKind,
        requested_id: Option<&str>,
    ) -> Result<OpenedStream, String> {
        let dev = resolve_target_device(enumerator, kind, requested_id)?;
        let device_id = device_id_of(&dev);
        let device_name = device_name_of(&dev);
        let is_bluetooth =
            kind == AudioInputKind::SystemLoopback && detect_bluetooth_name(&device_name);

        unsafe {
            let client: IAudioClient = dev
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("激活音频端点失败 ({device_name}): {e}"))?;
            let mix_format_ptr = client
                .GetMixFormat()
                .map_err(|e| format!("读取混音格式失败 ({device_name}): {e}"))?;
            let encoding = match detect_encoding(mix_format_ptr) {
                Ok(enc) => enc,
                Err(err) => {
                    CoTaskMemFree(Some(mix_format_ptr as *const c_void));
                    return Err(err);
                }
            };
            let wf = *mix_format_ptr;
            let sample_rate = wf.nSamplesPerSec;
            let channels = wf.nChannels;
            let block_align = wf.nBlockAlign as usize;

            let flags = match kind {
                AudioInputKind::SystemLoopback => AUDCLNT_STREAMFLAGS_LOOPBACK,
                AudioInputKind::Microphone => 0,
            };
            // 200ms 共享模式缓冲区，兼顾低延迟与防溢出
            let buffer_duration_hns: i64 = 2_000_000;
            if let Err(e) = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buffer_duration_hns,
                0,
                mix_format_ptr,
                None,
            ) {
                CoTaskMemFree(Some(mix_format_ptr as *const c_void));
                return Err(format!("初始化 WASAPI 流失败 ({device_name}): {e}"));
            }

            let capture: IAudioCaptureClient = match client.GetService() {
                Ok(c) => c,
                Err(e) => {
                    CoTaskMemFree(Some(mix_format_ptr as *const c_void));
                    return Err(format!("获取采集客户端失败 ({device_name}): {e}"));
                }
            };

            if let Err(e) = client.Start() {
                CoTaskMemFree(Some(mix_format_ptr as *const c_void));
                return Err(format!("启动音频采集失败 ({device_name}): {e}"));
            }

            log::info!(
                "WASAPI 采集已启动: {:?} | {} ({}Hz, {}ch, bluetooth={})",
                kind,
                device_name,
                sample_rate,
                channels,
                is_bluetooth
            );

            Ok(OpenedStream {
                client,
                capture,
                device_id,
                device_name,
                is_bluetooth,
                sample_rate,
                channels,
                encoding,
                block_align,
                mix_format_ptr,
            })
        }
    }

    fn decode_samples(
        bytes: &[u8],
        frames: usize,
        channels: usize,
        encoding: SampleEncoding,
        out: &mut Vec<f32>,
    ) {
        out.clear();
        let total_samples = frames * channels;
        out.reserve(total_samples);
        match encoding {
            SampleEncoding::Float32 => {
                for &chunk in bytes.as_chunks::<4>().0.iter().take(total_samples) {
                    out.push(f32::from_le_bytes(chunk));
                }
            }
            SampleEncoding::Int16 => {
                for &chunk in bytes.as_chunks::<2>().0.iter().take(total_samples) {
                    let v = i16::from_le_bytes(chunk);
                    out.push(v as f32 / 32768.0);
                }
            }
            SampleEncoding::Int24Packed => {
                for &chunk in bytes.as_chunks::<3>().0.iter().take(total_samples) {
                    let sign_ext = if (chunk[2] & 0x80) != 0 { 0xFF } else { 0x00 };
                    let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], sign_ext]);
                    out.push(v as f32 / 8_388_608.0);
                }
            }
            SampleEncoding::Int32 => {
                for &chunk in bytes.as_chunks::<4>().0.iter().take(total_samples) {
                    let v = i32::from_le_bytes(chunk);
                    out.push((v as f64 / 2_147_483_648.0) as f32);
                }
            }
            SampleEncoding::Uint8 => {
                for &b in bytes.iter().take(total_samples) {
                    out.push((b as f32 - 128.0) / 128.0);
                }
            }
        }
    }

    pub fn start_windows_capture(
        input_kind: AudioInputKind,
        device_id: Option<String>,
        on_devices_changed: Option<DeviceChangeCallback>,
    ) -> Result<AudioCaptureHandle, String> {
        let ring = Arc::new(RingBuffer::new(RING_SECONDS));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_event_handle = unsafe {
            CreateEventW(None, true, false, None)
                .map_err(|e| format!("创建停止事件失败: {e}"))?
        };
        let stop_event_raw = stop_event_handle.0 as usize;

        let ring_clone = ring.clone();
        let stop_clone = stop_flag.clone();
        let req_dev_clone = device_id.clone();

        let thread = std::thread::Builder::new()
            .name("okaylyric-wasapi".to_string())
            .spawn(move || {
                capture_thread_main(
                    input_kind,
                    req_dev_clone,
                    ring_clone,
                    stop_clone,
                    stop_event_raw,
                    on_devices_changed,
                );
            })
            .map_err(|e| {
                unsafe {
                    let _ = CloseHandle(stop_event_handle);
                }
                format!("创建采集线程失败: {e}")
            })?;

        Ok(AudioCaptureHandle {
            ring,
            stop_flag,
            stop_event: stop_event_raw,
            thread: Some(thread),
            input_kind,
            requested_device_id: device_id,
        })
    }

    fn current_default_id(enumerator: &IMMDeviceEnumerator, kind: AudioInputKind) -> Option<String> {
        let flow = match kind {
            AudioInputKind::SystemLoopback => eRender,
            AudioInputKind::Microphone => eCapture,
        };
        unsafe {
            enumerator
                .GetDefaultAudioEndpoint(flow, eConsole)
                .ok()
                .map(|d| device_id_of(&d))
        }
    }

    fn capture_thread_main(
        kind: AudioInputKind,
        requested_id: Option<String>,
        ring: Arc<RingBuffer>,
        stop_flag: Arc<AtomicBool>,
        stop_event_raw: usize,
        on_devices_changed: Option<DeviceChangeCallback>,
    ) {
        let com_guard = ComGuard::init_mta();
        let _ = &com_guard;
        let notify_event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(h) => h,
            Err(e) => {
                ring.set_error(format!("初始化音频监听事件失败: {e}"));
                return;
            }
        };
        let dirty = Arc::new(AtomicBool::new(false));
        let enumerator = match create_enumerator() {
            Ok(e) => e,
            Err(e) => {
                ring.set_error(e);
                unsafe {
                    let _ = CloseHandle(notify_event);
                }
                return;
            }
        };

        let client_impl = HotplugClient {
            dirty: dirty.clone(),
            notify_event: notify_event.0 as usize,
            on_change: Mutex::new(on_devices_changed),
        };
        let callback: IMMNotificationClient = client_impl.into();
        let registered = unsafe { enumerator.RegisterEndpointNotificationCallback(&callback).is_ok() };

        let mut active: Option<OpenedStream> = None;
        let mut resampler: Option<Resampler> = None;
        let mut mic_hp = MicHighPass::new();
        let mut mic_proc = MicProcessor::new();
        let mut conv_buf: Vec<f32> = Vec::with_capacity(4096);
        let mut out_buf: Vec<f32> = Vec::with_capacity(2048);
        let mut raw_buf: Vec<f32> = Vec::with_capacity(2048);

        let mut opened_at = Instant::now();
        let mut last_frame_at = Instant::now();
        let mut failures: u32 = 0;
        let mut next_reopen_at: Option<Instant> = Some(Instant::now());
        let follow_default = requested_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty() || id == "default");

        let wait_handles = [
            HANDLE(stop_event_raw as *mut c_void),
            notify_event,
        ];

        while !stop_flag.load(Ordering::Relaxed) {
            // 处理打开或重建音频流
            if active.is_none() {
                if let Some(due) = next_reopen_at {
                    if Instant::now() >= due {
                        next_reopen_at = None;
                        match open_stream(&enumerator, kind, requested_id.as_deref()) {
                            Ok(stream) => {
                                ring.set_device_meta(
                                    stream.device_id.clone(),
                                    stream.device_name.clone(),
                                    stream.is_bluetooth,
                                    kind == AudioInputKind::Microphone,
                                );
                                ring.clear_error();
                                resampler = Some(Resampler::new(stream.sample_rate, stream.channels));
                                mic_hp.reset();
                                mic_proc = MicProcessor::new();
                                opened_at = Instant::now();
                                last_frame_at = Instant::now();
                                failures = 0;
                                active = Some(stream);
                            }
                            Err(err) => {
                                failures = failures.saturating_add(1);
                                log::warn!("音频流打开失败 (第 {failures} 次): {err}");
                                if failures >= FAILURES_BEFORE_REPORT {
                                    let msg = match kind {
                                        AudioInputKind::Microphone => "无法打开麦克风，正在重试…",
                                        AudioInputKind::SystemLoopback => "无法捕获系统音频，正在重试…",
                                    };
                                    ring.set_error(msg);
                                }
                                next_reopen_at = Some(Instant::now() + reopen_backoff(failures));
                            }
                        }
                    }
                }
            }

            // 响应热插拔事件
            if dirty.swap(false, Ordering::SeqCst) {
                unsafe {
                    let _ = ResetEvent(notify_event);
                }
                let need_reopen = match &active {
                    None => true,
                    Some(stream) => {
                        if follow_default {
                            current_default_id(&enumerator, kind)
                                .is_some_and(|def_id| def_id != stream.device_id)
                        } else {
                            // 指定设备被拔出时将在下一次读取或检查时自动重建
                            false
                        }
                    }
                };
                if need_reopen {
                    log::info!("默认设备发生变更，平滑重建 WASAPI 采集流");
                    active = None;
                    failures = 0;
                    next_reopen_at = Some(Instant::now() + reopen_backoff(0));
                }
            }

            // 读取当前流的所有数据包，并在 Loopback 静音无帧时进行补帧防阻塞
            let mut stream_dead = false;
            if let (Some(stream), Some(rs)) = (active.as_ref(), resampler.as_mut()) {
                let mut got_frames = false;
                loop {
                    let packet_len = match unsafe { stream.capture.GetNextPacketSize() } {
                        Ok(n) => n,
                        Err(e) => {
                            log::warn!("WASAPI GetNextPacketSize 异常: {e}");
                            stream_dead = true;
                            break;
                        }
                    };
                    if packet_len == 0 {
                        break;
                    }
                    let mut data_ptr = std::ptr::null_mut::<u8>();
                    let mut num_frames = 0u32;
                    let mut flags = 0u32;
                    let get_res = unsafe {
                        stream.capture.GetBuffer(
                            &mut data_ptr,
                            &mut num_frames,
                            &mut flags,
                            None,
                            None,
                        )
                    };
                    if let Err(e) = get_res {
                        log::warn!("WASAPI GetBuffer 异常: {e}");
                        stream_dead = true;
                        break;
                    }

                    let frames = num_frames as usize;
                    if frames > 0 {
                        got_frames = true;
                        let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                        if is_silent || data_ptr.is_null() {
                            conv_buf.clear();
                            conv_buf.resize(frames * stream.channels as usize, 0.0);
                        } else {
                            let byte_len = frames * stream.block_align;
                            let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                            decode_samples(
                                bytes,
                                frames,
                                stream.channels as usize,
                                stream.encoding,
                                &mut conv_buf,
                            );
                        }
                        out_buf.clear();
                        rs.process(&conv_buf, &mut out_buf);
                        if !out_buf.is_empty() {
                            if kind == AudioInputKind::Microphone {
                                mic_hp.process(&mut out_buf);
                                raw_buf.clear();
                                raw_buf.extend_from_slice(&out_buf);
                                mic_proc.process(&mut out_buf);
                                ring.push_with_raw(&out_buf, &raw_buf, Instant::now());
                            } else {
                                ring.push(&out_buf, Instant::now());
                            }
                        }
                    }

                    if let Err(e) = unsafe { stream.capture.ReleaseBuffer(num_frames) } {
                        log::warn!("WASAPI ReleaseBuffer 异常: {e}");
                        stream_dead = true;
                        break;
                    }
                }

                let now = Instant::now();
                if got_frames {
                    last_frame_at = now;
                } else if !stream_dead {
                    // 核心防阻塞机制：系统无声时 WASAPI Loopback 不会产生数据包，按真实流逝补写静音零帧
                    let gap = now.saturating_duration_since(last_frame_at);
                    if gap >= Duration::from_millis(SILENCE_PAD_THRESHOLD_MS) {
                        let pad_samples = ((gap.as_secs_f64() * SAMPLE_RATE as f64).round() as usize)
                            .clamp(1, SAMPLE_RATE as usize / 2);
                        ring.push_silence(pad_samples, now);
                        last_frame_at = now;
                    }
                }
            }

            if stream_dead {
                if opened_at.elapsed() >= Duration::from_secs(STABLE_SECS) {
                    failures = 0;
                } else {
                    failures = failures.saturating_add(1);
                }
                active = None;
                next_reopen_at = Some(Instant::now() + reopen_backoff(failures));
            }

            // 20ms 超时唤醒等待，可被停止事件或热插拔事件立即打断
            let wait_res = unsafe { WaitForMultipleObjects(&wait_handles, false, 20) };
            if wait_res == WAIT_OBJECT_0 {
                break;
            }
        }

        drop(active);
        if registered {
            unsafe {
                let _ = enumerator.UnregisterEndpointNotificationCallback(&callback);
            }
        }
        unsafe {
            let _ = CloseHandle(notify_event);
        }
        log::info!("WASAPI 采集线程已安全退出");
    }
}

#[cfg(windows)]
use win_impl::{enumerate_windows_devices, start_windows_capture};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_scales_and_caps_at_ten_seconds() {
        assert_eq!(reopen_backoff(0), Duration::from_millis(350));
        assert_eq!(reopen_backoff(1), Duration::from_millis(500));
        assert_eq!(reopen_backoff(2), Duration::from_secs(1));
        assert_eq!(reopen_backoff(4), Duration::from_secs(4));
        assert_eq!(reopen_backoff(20), Duration::from_secs(10));
    }

    #[test]
    fn bluetooth_device_heuristic_works() {
        assert!(detect_bluetooth_name("AirPods Pro Hands-Free AG Audio"));
        assert!(detect_bluetooth_name("Sony WH-1000XM5 Stereo"));
        assert!(detect_bluetooth_name("蓝牙耳机 (Stereo)"));
        assert!(!detect_bluetooth_name("Realtek High Definition Audio"));
    }
}
