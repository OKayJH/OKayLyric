// 前后端通信封装：在原生桌面/移动壳中走 IPC，在独立预览模式下提供静态预览数据便于界面核验。

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export async function invoke(cmd, args = {}) {
  if (inTauri) {
    const { invoke: tauriInvoke } = await import("@tauri-apps/api/core");
    return tauriInvoke(cmd, args);
  }
  return previewHarness.invoke(cmd, args);
}

export async function onState(cb) {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    const un = await listen("okaylyric://state", (event) => cb(event.payload));
    cb(await invoke("get_ui_state"));
    return un;
  }
  return previewHarness.start(cb);
}

export async function onOpenSettings(cb) {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen("okaylyric://open-settings", () => cb("display"));
  }
  const q = new URLSearchParams(location.search);
  if (q.has("settings")) {
    const val = q.get("settings");
    const tab = ["display", "audio", "companion", "mobile", "shortcuts"].includes(val) ? val : "display";
    setTimeout(() => cb(tab), 20);
  }
  return () => {};
}

export async function onOpenCompanion(cb) {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen("okaylyric://open-companion", () => cb());
  }
  if (new URLSearchParams(location.search).has("companion")) {
    setTimeout(cb, 20);
  }
  return () => {};
}

export async function onOpenHistory(cb) {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen("okaylyric://open-history", () => cb());
  }
  if (new URLSearchParams(location.search).has("history")) {
    setTimeout(cb, 20);
  }
  return () => {};
}

export async function onOpenUpdate(cb) {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen("okaylyric://open-update", () => cb());
  }
  if (new URLSearchParams(location.search).has("update")) {
    setTimeout(cb, 20);
  }
  return () => {};
}

export async function windowAction(action) {
  if (!inTauri) return;
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  const w = getCurrentWindow();
  if (action === "minimize") await w.minimize();
  if (action === "close") await w.hide();
  if (action === "drag") await w.startDragging();
}

export async function copyToClipboard(text) {
  if (!text) return false;
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const el = document.createElement("textarea");
    el.value = text;
    document.body.appendChild(el);
    el.select();
    const ok = document.execCommand("copy");
    el.remove();
    return ok;
  }
}

const DEMO_QR_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 29 29" width="180" height="180"><rect width="29" height="29" fill="#ffffff"/><path fill="#16141d" d="M2 2h7v7H2zm1 1v5h5V3zm1 1h3v3H4zm16-2h7v7h-7zm1 1v5h5V3zm1 1h3v3h-3zM2 20h7v7H2zm1 1v5h5v-5zm1 1h3v3H4zm8-19h2v2h-2zm3 0h2v4h-2zm-3 4h2v2h-2zm4 2h2v2h-2zm-6 2h3v2h-3zm5 1h4v2h-4zm-9 2h3v2H6zm5 0h2v3h-2zm4 1h3v2h-3zm5 0h4v2h-4zm-14 3h2v3h-2zm4 1h4v2h-4zm6 0h2v4h-2zm4 1h3v2h-3zm-12 3h3v2h-3zm5 1h2v3h-2zm4 0h4v2h-4zm5 1h2v3h-2zm-7 2h3v2h-3z"/></svg>';

const DEMO_LINES = [
  {
    time: 8.0,
    endTime: 12.2,
    text: "故事的小黄花",
    translation: "The little yellow flower in the story",
    words: [
      { start: 8.0, end: 8.7, text: "故事" },
      { start: 8.7, end: 9.2, text: "的" },
      { start: 9.2, end: 10.6, text: "小黄花" },
    ],
  },
  {
    time: 12.4,
    endTime: 16.8,
    text: "从出生那年就飘着",
    translation: "Floating in the wind since the year I was born",
    words: [
      { start: 12.4, end: 13.4, text: "从出生" },
      { start: 13.4, end: 14.5, text: "那年" },
      { start: 14.5, end: 16.5, text: "就飘着" },
    ],
  },
  {
    time: 17.0,
    endTime: 21.8,
    text: "童年的荡秋千 随记忆一直晃到现在",
    translation: "The childhood swing still sways with my memories until now",
    words: [
      { start: 17.0, end: 18.2, text: "童年的" },
      { start: 18.2, end: 19.3, text: "荡秋千 " },
      { start: 19.3, end: 20.4, text: "随记忆" },
      { start: 20.4, end: 21.8, text: "一直晃到现在" },
    ],
  },
  {
    time: 22.0,
    endTime: 26.5,
    text: "吹着前奏望着天空 我想起花瓣试着掉落",
    translation: "Humming the intro, gazing at the sky, recalling petals falling",
    words: [],
  },
  {
    time: 26.8,
    endTime: 31.4,
    text: "为你翘课的那一天 花落的那一天",
    translation: "The day I skipped class for you, the day the blossoms fell",
    words: [],
  },
  {
    time: 31.6,
    endTime: 36.2,
    text: "教室的那一间 我怎么看不见",
    translation: "That classroom, why can I no longer see you there",
    words: [],
  },
];

const DEMO_HISTORY = [
  {
    id: 1,
    trackKey: "周杰伦\n晴天",
    title: "晴天",
    artist: "周杰伦",
    album: "叶惠美",
    coverUrl: null,
    durationSecs: 269.0,
    source: "shazam",
    recognizedAt: Math.floor(Date.now() / 1000) - 90,
  },
  {
    id: 2,
    trackKey: "glass animals\nheat waves",
    title: "Heat Waves",
    artist: "Glass Animals",
    album: "Dreamland",
    coverUrl: null,
    durationSecs: 238.0,
    source: "smtc",
    recognizedAt: Math.floor(Date.now() / 1000) - 420,
  },
  {
    id: 3,
    trackKey: "陈奕迅\n富士山下",
    title: "富士山下",
    artist: "陈奕迅",
    album: "What's Going On...?",
    coverUrl: null,
    durationSecs: 259.0,
    source: "shazam",
    recognizedAt: Math.floor(Date.now() / 1000) - 980,
  },
];

const previewHarness = {
  cb: null,
  state: {
    state: "synced",
    mode: "auto",
    monitoringPaused: false,
    playbackPaused: false,
    track: {
      title: "晴天",
      artist: "周杰伦",
      album: "叶惠美",
      durationSecs: 269,
      coverUrl: null,
      provider: "shazam",
    },
    lyrics: {
      synced: DEMO_LINES,
      plain: null,
      instrumental: false,
      hasWordTiming: true,
      hasTranslation: true,
      durationSecs: 269,
      source: "netease",
    },
    lyricsLoading: false,
    positionSecs: 19.6,
    rate: 0,
    level: 0.22,
    manualOffsetMs: 0,
    outputLatencyMs: 30,
    activeDeviceId: "default-speaker",
    activeDeviceName: "扬声器 (Realtek Audio)",
    isBluetooth: false,
    lastRttMs: 142,
    notFoundHint: false,
    notice: null,
    contentRev: 1,
    platformKind: "windows",
    deviceName: "Windows 电脑",
    companion: {
      running: true,
      deviceId: "self-windows-demo",
      deviceName: "Windows 电脑",
      host: "192.168.1.28",
      url: "http://192.168.1.28:18765/?token=482916",
      token: "482916",
      port: 18765,
      qrSvg: DEMO_QR_SVG,
      clientCount: 1,
      candidates: [
        { ip: "192.168.1.28", label: "192.168.1.28 · 以太网", isVirtual: false },
        { ip: "100.64.0.10", label: "100.64.0.10 · 隧道网络（虚拟）", isVirtual: true },
      ],
    },
    relay: {
      running: false,
      code: "",
      shareUrl: "",
      qrSvg: "",
      clientCount: 0,
      error: null,
    },
    remoteSync: {
      active: false,
      connected: false,
      channel: "lan",
      peerName: "",
      peerPlatform: "",
      peerUrl: "",
      error: null,
    },
    discoveredPeers: [
      {
        deviceId: "peer-android-demo",
        deviceName: "客厅手机",
        platform: "android",
        host: "192.168.1.66",
        port: 18765,
        trackTitle: "晴天",
        trackArtist: "周杰伦",
      },
      {
        deviceId: "peer-iphone-demo",
        deviceName: "随身 iPhone",
        platform: "ios",
        host: "192.168.1.88",
        port: 18765,
        trackTitle: "",
        trackArtist: "",
      },
    ],
    mobilePermissions: {
      microphone: "granted",
      overlay: "granted",
      mediaListener: "prompt",
      appleMusic: "unsupported",
      playbackCaptureSupported: true,
      playbackCaptureGranted: false,
      pipSupported: false,
      liveActivity: "unsupported",
    },
    settings: {
      audioMode: "auto",
      playbackDeviceId: null,
      microphoneDeviceId: null,
      layout: "multi",
      theme: "frost-light",
      fontFamily: "default",
      fontSize: 26,
      opacity: 0.88,
      showTranslation: true,
      autoTranslateMissing: true,
      chineseLyricsEnabled: true,
      neteaseRecognitionEnabled: false,
      holdLyricsUntilNextTrack: true,
      alwaysOnTop: true,
      clickThrough: false,
      launchAtStartup: false,
      autoCheckUpdates: true,
      companionEnabled: true,
      companionPort: 18765,
      relayEnabled: false,
      mobileOverlayEnabled: false,
      liveActivityEnabled: false,
      shortcuts: {
        toggleWindow: "Ctrl+Alt+L",
        togglePause: "Ctrl+Alt+P",
        toggleClickThrough: "Ctrl+Alt+K",
        offsetMinus: "Ctrl+Alt+Left",
        offsetPlus: "Ctrl+Alt+Right",
      },
    },
    palette: { colors: ["#e0566f", "#6a2f7a", "#f0a35e"], light: false },
    devices: [
      { id: "spk-1", name: "扬声器 (Realtek Audio)", kind: "system-loopback", isDefault: true, isBluetooth: false },
      { id: "bt-1", name: "AirPods Pro Stereo", kind: "system-loopback", isDefault: false, isBluetooth: true },
      { id: "mic-1", name: "桌面麦克风 (USB Audio)", kind: "microphone", isDefault: true, isBluetooth: false },
    ],
    toast: null,
    appVersion: "0.4.10",
    update: {
      stage: "idle",
      currentVersion: "0.4.10",
      release: null,
      receivedBytes: 0,
      totalBytes: 0,
      percent: 0,
      downloadedPath: null,
      error: null,
      canAutoApply: true,
    },
  },
  start(cb) {
    this.cb = cb;
    const q = new URLSearchParams(location.search);
    if (q.get("layout")) this.state.settings.layout = q.get("layout");
    if (q.get("theme")) this.state.settings.theme = q.get("theme");
    if (q.get("opacity") !== null) {
      const parsedOp = Number(q.get("opacity"));
      if (Number.isFinite(parsedOp)) {
        this.state.settings.opacity = Math.max(0, Math.min(1, parsedOp));
      }
    }
    if (q.get("state")) this.state.state = q.get("state");
    if (q.get("platform")) {
      const p = q.get("platform");
      this.state.platformKind = p;
      if (p === "android") {
        this.state.deviceName = "Android 手机";
        this.state.activeDeviceName = "手机麦克风";
        this.state.companion = {
          running: true,
          deviceId: "self-android-demo",
          deviceName: "Android 手机",
          host: "192.168.1.66",
          url: "http://192.168.1.66:18765/?token=731504",
          token: "731504",
          port: 18765,
          qrSvg: DEMO_QR_SVG,
          clientCount: 1,
          candidates: [
            { ip: "192.168.1.66", label: "192.168.1.66 · wlan0", isVirtual: false },
          ],
        };
        this.state.discoveredPeers = [
          {
            deviceId: "peer-win-demo",
            deviceName: "书房电脑",
            platform: "windows",
            host: "192.168.1.28",
            port: 18765,
            trackTitle: "晴天",
            trackArtist: "周杰伦",
          },
        ];
        this.state.mobilePermissions = {
          microphone: "granted",
          overlay: "granted",
          mediaListener: "prompt",
          appleMusic: "unsupported",
          playbackCaptureSupported: true,
          playbackCaptureGranted: false,
          pipSupported: false,
          liveActivity: "unsupported",
        };
      } else if (p === "ios") {
        this.state.deviceName = "iPhone";
        this.state.activeDeviceName = "iPhone 麦克风";
        this.state.companion = {
          running: true,
          deviceId: "self-ios-demo",
          deviceName: "iPhone",
          host: "192.168.1.88",
          url: "http://192.168.1.88:18765/?token=604921",
          token: "604921",
          port: 18765,
          qrSvg: DEMO_QR_SVG,
          clientCount: 0,
          candidates: [
            { ip: "192.168.1.88", label: "192.168.1.88 · en0", isVirtual: false },
          ],
        };
        this.state.discoveredPeers = [
          {
            deviceId: "peer-win-demo",
            deviceName: "书房电脑",
            platform: "windows",
            host: "192.168.1.28",
            port: 18765,
            trackTitle: "晴天",
            trackArtist: "周杰伦",
          },
        ];
        this.state.mobilePermissions = {
          microphone: "granted",
          overlay: "granted",
          mediaListener: "unsupported",
          appleMusic: "prompt",
          playbackCaptureSupported: false,
          playbackCaptureGranted: false,
          pipSupported: true,
          liveActivity: "granted",
        };
      }
    }
    if (q.get("mode")) {
      this.state.mode = q.get("mode");
      this.state.settings.audioMode = q.get("mode");
    }
    if (q.get("overlay") === "1") {
      this.state.settings.mobileOverlayEnabled = true;
    }
    if (q.get("liveActivity") === "1") {
      this.state.settings.liveActivityEnabled = true;
    }
    if (q.get("relay") === "1") {
      this.state.companion.running = false;
      this.state.settings.companionEnabled = false;
      this.state.settings.relayEnabled = true;
      this.state.relay = {
        running: true,
        code: "528419",
        shareUrl: "https://okayblog.me/lyric-sync/?code=528419",
        qrSvg: DEMO_QR_SVG,
        clientCount: 1,
        error: null,
      };
    }
    if (q.get("remote") === "1") {
      const fromMobile = this.state.platformKind === "windows";
      const peerName = fromMobile ? "Android 手机" : "Windows 电脑";
      const peerPlatform = fromMobile ? "android" : "windows";
      const peerUrl = fromMobile ? "http://192.168.1.66:18765" : "http://192.168.1.28:18765";
      this.state.companion.running = false;
      this.state.settings.companionEnabled = false;
      this.state.relay.running = false;
      this.state.settings.relayEnabled = false;
      this.state.remoteSync = {
        active: true,
        connected: true,
        channel: "lan",
        peerName,
        peerPlatform,
        peerUrl,
        error: null,
      };
      this.state.activeDeviceName = `同步自 ${peerName}`;
    }
    if (q.get("nolyrics") === "1") {
      this.state.lyrics = { synced: [], plain: null, instrumental: false, hasWordTiming: false, hasTranslation: false, source: "" };
    }
    if (q.get("idle") === "1") {
      this.state.state = "idle";
      this.state.track = null;
      this.state.lyrics = null;
    }
    this.state.update.canAutoApply = this.state.platformKind !== "ios";
    const updState = q.get("updateState");
    if (updState) {
      const kind =
        this.state.platformKind === "android"
          ? "android-apk"
          : this.state.platformKind === "ios"
            ? "ios-ipa"
            : "win-exe";
      const demoRelease = {
        version: "0.3.1",
        downloadUrl:
          kind === "android-apk"
            ? "https://okayblog.me/downloads/OKayLyric-0.3.1-android-arm64.apk"
            : kind === "ios-ipa"
              ? "https://okayblog.me/downloads/OKayLyric-0.3.1-ios-unsigned.ipa"
              : "https://okayblog.me/downloads/OKayLyric-0.3.1-windows-x64.exe",
        sha256: "a".repeat(64),
        expectedBytes: kind === "android-apk" ? 24_800_000 : kind === "ios-ipa" ? 6_200_000 : 18_400_000,
        releaseNotes: "1. 优化歌词时间轴平滑过渡与切歌响应速度\n2. 提升跨设备共享连接稳定性",
        packageKind: kind,
        sourceName: "okayblog.me",
      };
      if (updState === "available") {
        this.state.update = {
          stage: "available",
          currentVersion: this.state.appVersion,
          release: demoRelease,
          receivedBytes: 0,
          totalBytes: demoRelease.expectedBytes,
          percent: 0,
          downloadedPath: null,
          error: null,
          canAutoApply: this.state.platformKind !== "ios",
        };
      } else if (updState === "downloading") {
        const recv = Math.round(demoRelease.expectedBytes * 0.64);
        this.state.update = {
          stage: "downloading",
          currentVersion: this.state.appVersion,
          release: demoRelease,
          receivedBytes: recv,
          totalBytes: demoRelease.expectedBytes,
          percent: 64,
          downloadedPath: null,
          error: null,
          canAutoApply: this.state.platformKind !== "ios",
        };
      } else if (updState === "ready") {
        this.state.update = {
          stage: "ready",
          currentVersion: this.state.appVersion,
          release: demoRelease,
          receivedBytes: demoRelease.expectedBytes,
          totalBytes: demoRelease.expectedBytes,
          percent: 100,
          downloadedPath: "OKayLyric-0.3.1.exe",
          error: null,
          canAutoApply: this.state.platformKind !== "ios",
        };
      } else if (updState === "latest") {
        this.state.update = {
          stage: "latest",
          currentVersion: this.state.appVersion,
          release: { ...demoRelease, version: this.state.appVersion },
          receivedBytes: 0,
          totalBytes: 0,
          percent: 0,
          downloadedPath: null,
          error: null,
          canAutoApply: this.state.platformKind !== "ios",
        };
      }
    }
    this.emit();
    return () => {};
  },
  emit() {
    if (this.cb) this.cb(structuredClone(this.state));
  },
  async invoke(cmd, args) {
    if (cmd === "get_ui_state") return structuredClone(this.state);
    if (cmd === "list_history") return structuredClone(DEMO_HISTORY);
    if (cmd === "toggle_monitoring_paused") {
      this.state.monitoringPaused = !this.state.monitoringPaused;
      this.state.state = this.state.monitoringPaused ? "idle" : "synced";
      this.emit();
      return this.state.monitoringPaused;
    }
    if (cmd === "adjust_offset") {
      this.state.manualOffsetMs += args.deltaMs;
      this.emit();
    }
    if (cmd === "reset_offset") {
      this.state.manualOffsetMs = 0;
      this.emit();
    }
    if (cmd === "set_capture_mode") {
      this.state.mode = args.mode;
      this.state.settings.audioMode = args.mode;
      this.emit();
    }
    if (cmd === "set_layout") {
      this.state.settings.layout = args.layout;
      this.emit();
    }
    if (cmd === "set_theme") {
      this.state.settings.theme = args.theme;
      this.emit();
    }
    if (cmd === "set_appearance") {
      this.state.settings.fontFamily = args.fontFamily;
      this.state.settings.fontSize = args.fontSize;
      this.state.settings.opacity = args.opacity;
      this.emit();
    }
    if (cmd === "set_lyrics_options") {
      this.state.settings.showTranslation = args.showTranslation;
      this.state.settings.chineseLyricsEnabled = args.chineseLyricsEnabled;
      if (typeof args.autoTranslateMissing === "boolean") {
        this.state.settings.autoTranslateMissing = args.autoTranslateMissing;
      }
      this.emit();
    }
    if (cmd === "set_netease_recognition") {
      this.state.settings.neteaseRecognitionEnabled = args.enabled;
      this.emit();
    }
    if (cmd === "set_hold_lyrics_until_next_track") {
      this.state.settings.holdLyricsUntilNextTrack = args.enabled;
      this.emit();
    }
    if (cmd === "set_always_on_top") {
      this.state.settings.alwaysOnTop = args.pinned;
      this.emit();
    }
    if (cmd === "set_click_through") {
      this.state.settings.clickThrough = args.locked;
      this.emit();
    }
    if (cmd === "set_companion_enabled") {
      if (args.enabled && this.state.remoteSync.active) {
        this.state.remoteSync = {
          active: false,
          connected: false,
          channel: "lan",
          peerName: "",
          peerPlatform: "",
          peerUrl: "",
          error: null,
        };
      }
      if (args.enabled) {
        this.state.relay.running = false;
        this.state.settings.relayEnabled = false;
      }
      this.state.settings.companionEnabled = args.enabled;
      this.state.companion.running = args.enabled;
      this.emit();
      return structuredClone(this.state.companion);
    }
    if (cmd === "set_relay_enabled") {
      if (args.enabled && this.state.remoteSync.active) {
        this.state.remoteSync = {
          active: false,
          connected: false,
          channel: "lan",
          peerName: "",
          peerPlatform: "",
          peerUrl: "",
          error: null,
        };
      }
      if (args.enabled) {
        this.state.companion.running = false;
        this.state.settings.companionEnabled = false;
        const code = String(100000 + Math.floor(Math.random() * 900000));
        this.state.relay = {
          running: true,
          code,
          shareUrl: `https://okayblog.me/lyric-sync/?code=${code}`,
          qrSvg: DEMO_QR_SVG,
          clientCount: 0,
          error: null,
        };
      } else {
        this.state.relay = { running: false, code: "", shareUrl: "", qrSvg: "", clientCount: 0, error: null };
      }
      this.state.settings.relayEnabled = args.enabled;
      this.emit();
      return structuredClone(this.state.relay);
    }
    if (cmd === "refresh_relay_code") {
      const code = String(100000 + Math.floor(Math.random() * 900000));
      this.state.relay = {
        running: true,
        code,
        shareUrl: `https://okayblog.me/lyric-sync/?code=${code}`,
        qrSvg: DEMO_QR_SVG,
        clientCount: 0,
        error: null,
      };
      this.emit();
      return structuredClone(this.state.relay);
    }
    if (cmd === "refresh_companion_token") {
      const nextTok = String(100000 + Math.floor(Math.random() * 900000));
      this.state.companion.token = nextTok;
      this.state.companion.url = `http://${this.state.companion.host}:18765/?token=${nextTok}`;
      this.emit();
      return structuredClone(this.state.companion);
    }
    if (cmd === "set_companion_host") {
      this.state.companion.host = args.host;
      this.state.companion.url = `http://${args.host}:18765/?token=${this.state.companion.token}`;
      this.emit();
      return structuredClone(this.state.companion);
    }
    if (cmd === "get_companion_status") {
      return structuredClone(this.state.companion);
    }
    if (cmd === "list_discovered_peers") {
      return structuredClone(this.state.discoveredPeers);
    }
    if (cmd === "connect_remote_peer") {
      const addr = (args.address || "").trim();
      const pin = (args.pin || "").trim();
      const compactCode = addr.replace(/[\s-]/g, "");
      const isRelayCode = /^\d{6}$/.test(compactCode);
      const isRelayUrl = addr.includes("lyric-sync") && addr.includes("code=");
      if (!addr) throw new Error("请输入 6 位跨网段共享码，或粘贴对方的共享链接/局域网地址");
      if (!isRelayCode && !isRelayUrl && !pin && !addr.includes("token=")) {
        throw new Error("请输入对方的 6 位配对码或粘贴包含口令的完整共享链接");
      }
      this.state.companion.running = false;
      this.state.settings.companionEnabled = false;
      this.state.relay.running = false;
      this.state.settings.relayEnabled = false;
      const relayMode = isRelayCode || isRelayUrl;
      const code = isRelayCode ? compactCode : (addr.match(/code=(\d{6})/)?.[1] || "");
      const peerName = args.peerName || (relayMode ? `跨网段共享 (${code})` : addr);
      this.state.remoteSync = {
        active: true,
        connected: true,
        channel: relayMode ? "relay" : "lan",
        peerName,
        peerPlatform: args.peerPlatform || "",
        peerUrl: relayMode ? `跨网段共享码 ${code}` : (addr.startsWith("http") ? addr.split("?")[0] : `http://${addr}`),
        error: null,
      };
      this.state.activeDeviceName = `同步自 ${peerName}`;
      this.emit();
      return structuredClone(this.state.remoteSync);
    }
    if (cmd === "disconnect_remote_peer") {
      this.state.remoteSync = {
        active: false,
        connected: false,
        channel: "lan",
        peerName: "",
        peerPlatform: "",
        peerUrl: "",
        error: null,
      };
      this.state.activeDeviceName = this.state.platformKind === "windows" ? "扬声器 (Realtek Audio)" : "手机麦克风";
      this.emit();
      return structuredClone(this.state.remoteSync);
    }
    if (cmd === "get_mobile_permissions") {
      return structuredClone(this.state.mobilePermissions);
    }
    if (cmd === "request_mobile_permission") {
      if (args.kind === "microphone") this.state.mobilePermissions.microphone = "granted";
      if (args.kind === "overlay") this.state.mobilePermissions.overlay = "granted";
      if (args.kind === "mediaListener") this.state.mobilePermissions.mediaListener = "granted";
      if (args.kind === "appleMusic") this.state.mobilePermissions.appleMusic = "granted";
      if (args.kind === "playback") this.state.mobilePermissions.playbackCaptureGranted = true;
      this.emit();
      return structuredClone(this.state.mobilePermissions);
    }
    if (cmd === "set_mobile_overlay") {
      this.state.settings.mobileOverlayEnabled = args.enabled;
      this.emit();
      return args.enabled;
    }
    if (cmd === "set_live_activity") {
      this.state.settings.liveActivityEnabled = args.enabled;
      this.emit();
      return args.enabled;
    }
    if (cmd === "report_client_diag") {
      return null;
    }
    if (cmd === "send_diagnostics") {
      const text = await this.invoke("export_diagnostic_report");
      const data = new Blob([text], { type: "application/json" });
      if (args.share) {
        const link = document.createElement("a");
        link.href = URL.createObjectURL(data);
        link.download = "OKayLyric.json";
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href), 1000);
      } else if (!(await copyToClipboard(text))) {
        throw "复制未完成，请使用导出日志";
      }
      return data.size;
    }
    if (cmd === "export_diagnostic_report") {
      return JSON.stringify(
        {
          appVersion: this.state.appVersion,
          platform: this.state.platformKind,
          mode: this.state.mode,
          state: this.state.state,
          recentLogs: ["[preview] diagnostic report sample"],
        },
        null,
        2,
      );
    }
    if (cmd === "open_log_folder") {
      return null;
    }
    if (cmd === "update_shortcuts") {
      this.state.settings.shortcuts = args.shortcuts;
      this.emit();
      return [];
    }
    if (cmd === "get_update_status") {
      return structuredClone(this.state.update);
    }
    if (cmd === "set_auto_check_updates") {
      this.state.settings.autoCheckUpdates = args.enabled;
      this.emit();
      return null;
    }
    if (cmd === "check_for_updates") {
      this.state.update.stage = "latest";
      this.state.update.error = null;
      this.emit();
      return structuredClone(this.state.update);
    }
    if (cmd === "download_update") {
      if (this.state.update.release) {
        this.state.update.stage = "ready";
        this.state.update.receivedBytes = this.state.update.release.expectedBytes;
        this.state.update.totalBytes = this.state.update.release.expectedBytes;
        this.state.update.percent = 100;
        this.state.update.downloadedPath = "OKayLyric-update.bin";
        this.state.update.error = null;
        this.emit();
      }
      return structuredClone(this.state.update);
    }
    if (cmd === "cancel_update") {
      this.state.update.stage = this.state.update.release ? "available" : "idle";
      this.state.update.receivedBytes = 0;
      this.state.update.percent = 0;
      this.state.update.error = "已取消更新，现有程序未做改动。";
      this.emit();
      return structuredClone(this.state.update);
    }
    if (cmd === "apply_update") {
      this.state.update.stage = "applying";
      this.emit();
      return null;
    }
    return null;
  },
};
