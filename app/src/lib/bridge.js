// 前后端通信封装：在 Tauri 桌面环境中走原生 IPC，在独立预览模式下提供静态预览数据便于界面核验。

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
    return listen("okaylyric://open-settings", () => cb());
  }
  if (new URLSearchParams(location.search).has("settings")) {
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

// 浏览器预览测试数据（非 Tauri 环境使用）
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
    settings: {
      audioMode: "auto",
      playbackDeviceId: null,
      microphoneDeviceId: null,
      layout: "multi",
      theme: "ambient",
      fontFamily: "default",
      fontSize: 26,
      opacity: 0.88,
      showTranslation: true,
      chineseLyricsEnabled: true,
      alwaysOnTop: true,
      clickThrough: false,
      launchAtStartup: false,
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
    appVersion: "0.1.0",
  },
  start(cb) {
    this.cb = cb;
    const q = new URLSearchParams(location.search);
    if (q.get("layout")) this.state.settings.layout = q.get("layout");
    if (q.get("theme")) this.state.settings.theme = q.get("theme");
    if (q.get("state")) this.state.state = q.get("state");
    if (q.get("nolyrics") === "1") {
      this.state.lyrics = { synced: [], plain: null, instrumental: false, hasWordTiming: false, hasTranslation: false, source: "" };
    }
    if (q.get("idle") === "1") {
      this.state.state = "idle";
      this.state.track = null;
      this.state.lyrics = null;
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
    if (cmd === "update_shortcuts") {
      this.state.settings.shortcuts = args.shortcuts;
      this.emit();
      return [];
    }
    return null;
  },
};
