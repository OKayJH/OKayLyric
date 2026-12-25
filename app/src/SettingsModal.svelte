<script>
  import { untrack } from "svelte";
  import { copyToClipboard, invoke } from "./lib/bridge.js";

  let { ui, initialTab = "display", focusUpdateSeq = 0, onclose } = $props();

  const initial = untrack(() => ui?.settings ?? {});
  const initTab = untrack(() => initialTab);
  let activeTab = $state(initTab);
  let updateSectionEl = $state(null);
  let handledFocusSeq = 0;
  let updateCopied = $state(false);
  let updateActionError = $state("");
  let fontFamily = $state(initial.fontFamily ?? "default");
  let fontSize = $state(initial.fontSize ?? 26);
  let opacity = $state(initial.opacity ?? 0.88);
  let shortcuts = $state({
    toggleWindow: initial.shortcuts?.toggleWindow ?? "Ctrl+Alt+L",
    togglePause: initial.shortcuts?.togglePause ?? "Ctrl+Alt+P",
    toggleClickThrough: initial.shortcuts?.toggleClickThrough ?? "Ctrl+Alt+K",
    offsetMinus: initial.shortcuts?.offsetMinus ?? "Ctrl+Alt+Left",
    offsetPlus: initial.shortcuts?.offsetPlus ?? "Ctrl+Alt+Right",
  });
  let recordingField = $state(null);
  let shortcutMessage = $state("");
  let cacheCleared = $state(false);
  let companionCopied = $state(false);
  let companionBusy = $state(false);
  let companionError = $state("");
  let shareMode = $state(untrack(() => (ui?.relay?.running ? "relay" : "lan")));
  let mobileNotice = $state("");
  let selectedPeerId = $state(null);
  let peerPinInput = $state("");
  let manualAddress = $state("");
  let manualPin = $state("");
  let peerBusy = $state(false);
  let peerError = $state("");

  const platformKind = $derived(ui?.platformKind ?? "windows");
  const isAndroid = $derived(platformKind === "android");
  const isIos = $derived(platformKind === "ios");
  const isMobile = $derived(isAndroid || isIos);

  const playbackDevices = $derived(
    (ui?.devices ?? []).filter((d) => d.kind === "system-loopback"),
  );
  const micDevices = $derived((ui?.devices ?? []).filter((d) => d.kind === "microphone"));

  const qrDataUrl = $derived.by(() => {
    const raw = ui?.companion?.qrSvg ?? "";
    if (!raw.includes("<svg")) return "";
    return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(raw)}`;
  });

  const relayQrDataUrl = $derived.by(() => {
    const raw = ui?.relay?.qrSvg ?? "";
    if (!raw.includes("<svg")) return "";
    return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(raw)}`;
  });

  const shareRunning = $derived(
    shareMode === "relay" ? !!ui?.relay?.running : !!ui?.companion?.running,
  );

  const shareClientCount = $derived(
    shareMode === "relay" ? (ui?.relay?.clientCount ?? 0) : (ui?.companion?.clientCount ?? 0),
  );

  const fontSizePct = $derived(((Number(fontSize) - 16) / (42 - 16)) * 100);
  const opacityPct = $derived(((Number(opacity) - 0.25) / (1 - 0.25)) * 100);
  const previewFontSize = $derived(Math.max(14, Math.min(24, Math.round(Number(fontSize) * 0.72))));
  const previewFontStack = $derived.by(() => {
    switch (fontFamily) {
      case "harmony":
        return '"HarmonyOS Sans SC", "Microsoft YaHei UI", sans-serif';
      case "yahei":
        return '"Microsoft YaHei UI", "Microsoft YaHei", sans-serif';
      case "noto":
        return '"Noto Sans SC", "HarmonyOS Sans SC", "Microsoft YaHei", sans-serif';
      default:
        return "var(--font-default)";
    }
  });

  $effect(() => {
    activeTab = initialTab;
  });

  $effect(() => {
    if (focusUpdateSeq > handledFocusSeq) {
      handledFocusSeq = focusUpdateSeq;
      activeTab = "display";
      queueMicrotask(() => {
        updateSectionEl?.scrollIntoView({ behavior: "auto", block: "end" });
      });
    }
  });

  $effect(() => {
    const stage = ui?.update?.stage;
    if (stage && stage !== "error") {
      updateActionError = "";
    }
  });

  $effect(() => {
    if (companionBusy) return;
    if (ui?.relay?.running) {
      shareMode = "relay";
    } else if (ui?.companion?.running) {
      shareMode = "lan";
    }
  });

  const discoveredPeers = $derived(ui?.discoveredPeers ?? []);
  const update = $derived(
    ui?.update ?? {
      stage: "idle",
      currentVersion: ui?.appVersion ?? "0.3.0",
      release: null,
      receivedBytes: 0,
      totalBytes: 0,
      percent: 0,
      downloadedPath: null,
      error: null,
      canAutoApply: platformKind !== "ios",
    },
  );
  const hasUpdateAvailable = $derived(
    update.stage === "available" || update.stage === "ready",
  );
  const updateBadge = $derived.by(() => {
    if (update.stage === "checking") return { label: "检查中", cls: "" };
    if (update.stage === "downloading") return { label: `${update.percent ?? 0}%`, cls: "accent" };
    if (update.stage === "ready") return { label: "已就绪", cls: "ok" };
    if (update.stage === "applying") return { label: "更新中", cls: "accent" };
    if (update.stage === "available") return { label: `v${update.release?.version ?? ""}`, cls: "accent" };
    if (update.stage === "latest") return { label: "已是最新", cls: "ok" };
    return { label: `v${ui?.appVersion ?? "0.3.0"}`, cls: "" };
  });
  const updateTitle = $derived.by(() => {
    if (update.stage === "checking") return "正在检查新版本…";
    if (update.stage === "downloading") return `正在下载 v${update.release?.version ?? ""}`;
    if (update.stage === "ready") return `新版本 v${update.release?.version ?? ""} 已就绪`;
    if (update.stage === "applying") {
      return isAndroid ? "正在打开系统安装器…" : "正在覆盖更新并重启…";
    }
    if (update.stage === "available") return `发现新版本 v${update.release?.version ?? ""}`;
    if (update.stage === "latest") return "当前已是最新版本";
    return `当前版本 v${ui?.appVersion ?? "0.3.0"}`;
  });
  const updateSubtitle = $derived.by(() => {
    if (update.stage === "checking") return "正在连接更新服务并校验版本信息";
    if (update.stage === "downloading") {
      return `已下载 ${fmtBytes(update.receivedBytes)} / ${fmtBytes(update.totalBytes)}`;
    }
    if (update.stage === "ready") {
      if (isAndroid) return "安装包完整性校验通过，点击后将覆盖更新当前应用";
      return "校验通过，确认后将覆盖旧版本、清理历史残留并自动重启";
    }
    if (update.stage === "applying") {
      return isAndroid ? "请在系统弹窗中确认安装新版本" : "原有设置与听歌历史将完整保留";
    }
    if (update.stage === "available") {
      const sizeText = update.release?.expectedBytes ? `${fmtBytes(update.release.expectedBytes)} · ` : "";
      if (isIos) return `${sizeText}前往获取最新安装包进行覆盖安装`;
      return `${sizeText}自动覆盖旧版本，本地设置与听歌历史不受影响`;
    }
    if (update.stage === "latest") return `v${ui?.appVersion ?? "0.3.0"} 已是当前最新正式版本`;
    if (isIos) return "支持在线检查新版本并获取最新安装包";
    return "支持在线原地覆盖更新并自动清理旧版本文件";
  });

  function fmtBytes(bytes) {
    const n = Number(bytes || 0);
    if (n <= 0) return "0 MB";
    if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
    if (n >= 1024) return `${(n / 1024).toFixed(0)} KB`;
    return `${n} B`;
  }

  function jumpToUpdateSection() {
    activeTab = "display";
    queueMicrotask(() => {
      updateSectionEl?.scrollIntoView({ behavior: "smooth", block: "nearest" });
    });
  }

  async function handleCheckUpdates() {
    updateActionError = "";
    try {
      await invoke("check_for_updates");
    } catch (err) {
      updateActionError = String(err);
    }
  }

  async function handleDownloadUpdate() {
    updateActionError = "";
    try {
      await invoke("download_update");
    } catch (err) {
      updateActionError = String(err);
    }
  }

  async function handleCancelUpdate() {
    updateActionError = "";
    try {
      await invoke("cancel_update");
    } catch (err) {
      updateActionError = String(err);
    }
  }

  async function handleApplyUpdate() {
    updateActionError = "";
    try {
      await invoke("apply_update");
    } catch (err) {
      updateActionError = String(err);
    }
  }

  async function handleCopyUpdateUrl() {
    const url = update.release?.downloadUrl;
    if (!url) return;
    if (await copyToClipboard(url)) {
      updateCopied = true;
      setTimeout(() => (updateCopied = false), 1500);
    }
  }
  const remoteSync = $derived(
    ui?.remoteSync ?? {
      active: false,
      connected: false,
      peerName: "",
      peerPlatform: "",
      peerUrl: "",
      error: null,
    },
  );

  function fmtPin(tok) {
    const raw = String(tok ?? "").trim();
    if (raw.length === 6 && /^\d+$/.test(raw)) {
      return `${raw.slice(0, 3)} ${raw.slice(3)}`;
    }
    return raw;
  }

  function platformLabel(kind) {
    if (kind === "windows") return "Windows 电脑";
    if (kind === "android") return "Android 手机";
    if (kind === "ios") return "iPhone";
    return "共享设备";
  }

  async function refreshDiscoveredPeers() {
    peerError = "";
    try {
      await invoke("list_discovered_peers");
    } catch (err) {
      peerError = String(err);
    }
  }

  async function connectDiscoveredPeer(peer) {
    peerBusy = true;
    peerError = "";
    try {
      await invoke("connect_remote_peer", {
        address: `${peer.host}:${peer.port}`,
        pin: peerPinInput.trim(),
        peerName: peer.deviceName,
        peerPlatform: peer.platform,
      });
      selectedPeerId = null;
      peerPinInput = "";
    } catch (err) {
      peerError = String(err);
    } finally {
      peerBusy = false;
    }
  }

  async function connectManualPeer() {
    peerBusy = true;
    peerError = "";
    try {
      await invoke("connect_remote_peer", {
        address: manualAddress.trim(),
        pin: manualPin.trim() || null,
        peerName: null,
        peerPlatform: null,
      });
      manualAddress = "";
      manualPin = "";
    } catch (err) {
      peerError = String(err);
    } finally {
      peerBusy = false;
    }
  }

  async function disconnectRemotePeer() {
    peerBusy = true;
    peerError = "";
    try {
      await invoke("disconnect_remote_peer");
    } catch (err) {
      peerError = String(err);
    } finally {
      peerBusy = false;
    }
  }

  function applyAppearance() {
    invoke("set_appearance", {
      fontFamily,
      fontSize: Number(fontSize),
      opacity: Number(opacity),
    });
  }

  function toggleLyricsOption(patch) {
    invoke("set_lyrics_options", {
      showTranslation: patch.showTranslation ?? ui.settings.showTranslation,
      chineseLyricsEnabled: patch.chineseLyricsEnabled ?? ui.settings.chineseLyricsEnabled,
    });
  }

  async function toggleCompanion(enabled) {
    companionBusy = true;
    companionError = "";
    try {
      await invoke("set_companion_enabled", { enabled });
    } catch (err) {
      companionError = String(err);
    } finally {
      companionBusy = false;
    }
  }

  async function toggleRelay(enabled) {
    companionBusy = true;
    companionError = "";
    try {
      await invoke("set_relay_enabled", { enabled });
    } catch (err) {
      companionError = String(err);
    } finally {
      companionBusy = false;
    }
  }

  async function selectShareMode(mode) {
    if (shareMode === mode) return;
    shareMode = mode;
    companionError = "";
    if (mode === "relay" && ui?.companion?.running) {
      await toggleRelay(true);
    } else if (mode === "lan" && ui?.relay?.running) {
      await toggleCompanion(true);
    }
  }

  async function toggleActiveShare(enabled) {
    if (shareMode === "relay") {
      await toggleRelay(enabled);
    } else {
      await toggleCompanion(enabled);
    }
  }

  async function refreshActiveCode() {
    companionBusy = true;
    companionError = "";
    try {
      await invoke(shareMode === "relay" ? "refresh_relay_code" : "refresh_companion_token");
    } catch (err) {
      companionError = String(err);
    } finally {
      companionBusy = false;
    }
  }

  async function copyActiveShareUrl() {
    const url = shareMode === "relay" ? ui?.relay?.shareUrl : ui?.companion?.url;
    if (!url) return;
    if (await copyToClipboard(url)) {
      companionCopied = true;
      setTimeout(() => (companionCopied = false), 1500);
    }
  }

  async function selectCompanionHost(host) {
    companionBusy = true;
    companionError = "";
    try {
      await invoke("set_companion_host", { host });
    } catch (err) {
      companionError = String(err);
    } finally {
      companionBusy = false;
    }
  }

  async function requestMobilePerm(kind) {
    mobileNotice = "";
    try {
      await invoke("request_mobile_permission", { kind });
    } catch (err) {
      mobileNotice = String(err);
    }
  }

  async function toggleMobileOverlay(enabled) {
    mobileNotice = "";
    try {
      await invoke("set_mobile_overlay", { enabled });
    } catch (err) {
      mobileNotice = String(err);
    }
  }

  async function saveShortcuts() {
    shortcutMessage = "";
    try {
      const warnings = await invoke("update_shortcuts", { shortcuts });
      shortcutMessage = warnings?.length ? warnings.join("；") : "快捷键已生效";
    } catch (e) {
      shortcutMessage = String(e);
    }
  }

  function handleKeyCapture(e) {
    if (e.key === "Escape") {
      if (recordingField) {
        recordingField = null;
      } else {
        onclose();
      }
      return;
    }
    if (!recordingField) return;
    e.preventDefault();
    e.stopPropagation();

    const mods = [];
    if (e.ctrlKey) mods.push("Ctrl");
    if (e.altKey) mods.push("Alt");
    if (e.shiftKey) mods.push("Shift");
    if (["Control", "Alt", "Shift", "Meta"].includes(e.key)) return;
    if (mods.length === 0) return;

    const keyName = mapDomKey(e.key);
    shortcuts = { ...shortcuts, [recordingField]: [...mods, keyName].join("+") };
    recordingField = null;
    saveShortcuts();
  }

  function mapDomKey(key) {
    if (key === "ArrowLeft") return "Left";
    if (key === "ArrowRight") return "Right";
    if (key === "ArrowUp") return "Up";
    if (key === "ArrowDown") return "Down";
    if (key === " ") return "Space";
    if (key.length === 1) return key.toUpperCase();
    return key;
  }

  async function handleClearCache() {
    await invoke("clear_lyrics_cache");
    cacheCleared = true;
    setTimeout(() => (cacheCleared = false), 1500);
  }

  function fmtOffset(ms) {
    if (!ms) return "0.0 s";
    return `${ms > 0 ? "+" : "−"}${(Math.abs(ms) / 1000).toFixed(1)} s`;
  }

  function permLabel(status) {
    if (status === "granted") return "已授权";
    if (status === "denied") return "已拒绝";
    if (status === "unsupported") return "不支持";
    return "去授权";
  }

  function isGranted(status) {
    return status === "granted";
  }
</script>

<svelte:window onkeydown={handleKeyCapture} />

<div
  class={["sheet", isMobile && "mobile-sheet", ui?.settings?.theme === "frost-light" && "light"]}
  role="dialog"
  aria-modal="true"
  aria-labelledby="prefs-title"
>
  <div class="sheet-ambient" aria-hidden="true"></div>

  <div class="sheet-head" data-tauri-drag-region>
    <div class="head-title" data-tauri-drag-region>
      <span class="head-icon" aria-hidden="true">
        <svg viewBox="0 0 16 16">
          <path d="M2.5 5h6.5M12 5h1.5M2.5 11h2M7.5 11h6" />
          <circle cx="10.5" cy="5" r="1.5" />
          <circle cx="6" cy="11" r="1.5" />
        </svg>
      </span>
      <h2 id="prefs-title">偏好设置</h2>
    </div>
    <button class="close-btn" onclick={onclose} aria-label="关闭">
      <svg viewBox="0 0 12 12"><path d="M2.2 2.2l7.6 7.6M9.8 2.2l-7.6 7.6" /></svg>
    </button>
  </div>

  <div class="tabs" role="tablist">
    <button
      role="tab"
      aria-selected={activeTab === "display"}
      class={activeTab === "display" ? "active" : ""}
      onclick={() => (activeTab = "display")}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <rect x="2.2" y="3" width="11.6" height="10" rx="2.4" />
        <path d="M5 7h6M5 9.8h4" />
      </svg>
      <span>外观</span>
    </button>
    <button
      role="tab"
      aria-selected={activeTab === "audio"}
      class={activeTab === "audio" ? "active" : ""}
      onclick={() => (activeTab = "audio")}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path d="M3 9.5v-3M6 12V4M9 10.5v-5M12 9v-2" />
      </svg>
      <span>音频</span>
    </button>
    <button
      role="tab"
      aria-selected={activeTab === "companion"}
      class={activeTab === "companion" ? "active" : ""}
      onclick={() => (activeTab = "companion")}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path d="M2.5 5.5h8.2M8.4 3.2L10.7 5.5 8.4 7.8" />
        <path d="M13.5 10.5H5.3M7.6 8.2L5.3 10.5 7.6 12.8" />
      </svg>
      <span>共享</span>
    </button>
    {#if isMobile}
      <button
        role="tab"
        aria-selected={activeTab === "mobile"}
        class={activeTab === "mobile" ? "active" : ""}
        onclick={() => (activeTab = "mobile")}
      >
        <svg viewBox="0 0 16 16" aria-hidden="true">
          <path d="M8 2.2l4.8 1.9v3.6c0 3-2 5.2-4.8 6.1-2.8-.9-4.8-3.1-4.8-6.1V4.1z" />
        </svg>
        <span>权限</span>
      </button>
    {:else}
      <button
        role="tab"
        aria-selected={activeTab === "shortcuts"}
        class={activeTab === "shortcuts" ? "active" : ""}
        onclick={() => (activeTab = "shortcuts")}
      >
        <svg viewBox="0 0 16 16" aria-hidden="true">
          <rect x="2" y="4" width="12" height="8" rx="2" />
          <path d="M4.5 7h1.2M7.4 7h1.2M10.3 7h1.2M5.5 9.6h5" />
        </svg>
        <span>快捷键</span>
      </button>
    {/if}
  </div>

  <div class="body">
    {#if activeTab === "display"}
      <div
        class={[
          "preview-card",
          ui.settings.theme === "frost-light" && "preview-light",
          ui.settings.theme === "minimal" && "preview-minimal",
        ]}
        style="font-family:{previewFontStack}"
      >
        <div class="preview-glow" aria-hidden="true"></div>
        <div class="preview-inner">
          <div class="preview-prev">从出生那年就飘着</div>
          <div class="preview-main" style="font-size:{previewFontSize}px">
            童年的荡秋千 随记忆一直晃到现在
          </div>
          {#if ui.settings.showTranslation}
            <div class="preview-trans">
              The childhood swing still sways with my memories
            </div>
          {/if}
        </div>
      </div>

      <section class="group">
        <div class="group-title">视觉风格</div>
        <div class="group-card">
          {#if !isMobile}
            <div class="group-row stack">
              <span class="row-label">显示布局</span>
              <div class="seg">
                <button
                  class={ui.settings.layout === "single" ? "on" : ""}
                  onclick={() => invoke("set_layout", { layout: "single" })}
                >
                  <span class="mini-glyph g-single" aria-hidden="true"><i></i></span>
                  <span>单行</span>
                </button>
                <button
                  class={ui.settings.layout === "compact" ? "on" : ""}
                  onclick={() => invoke("set_layout", { layout: "compact" })}
                >
                  <span class="mini-glyph g-compact" aria-hidden="true"><i></i><i></i></span>
                  <span>双行</span>
                </button>
                <button
                  class={ui.settings.layout === "multi" ? "on" : ""}
                  onclick={() => invoke("set_layout", { layout: "multi" })}
                >
                  <span class="mini-glyph g-multi" aria-hidden="true"><i></i><i></i><i></i></span>
                  <span>多行</span>
                </button>
              </div>
            </div>
          {/if}

          <div class="group-row stack">
            <span class="row-label">界面主题</span>
            <div class={["seg", isMobile && "seg-2"]}>
              <button
                class={ui.settings.theme === "ambient" ? "on" : ""}
                onclick={() => invoke("set_theme", { theme: "ambient" })}
              >
                <span class="swatch swatch-ambient" aria-hidden="true"></span>
                <span>深色流光</span>
              </button>
              <button
                class={ui.settings.theme === "frost-light" ? "on" : ""}
                onclick={() => invoke("set_theme", { theme: "frost-light" })}
              >
                <span class="swatch swatch-frost" aria-hidden="true"></span>
                <span>浅色磨砂</span>
              </button>
              {#if !isMobile}
                <button
                  class={ui.settings.theme === "minimal" ? "on" : ""}
                  onclick={() => invoke("set_theme", { theme: "minimal" })}
                >
                  <span class="swatch swatch-minimal" aria-hidden="true"></span>
                  <span>纯净悬浮</span>
                </button>
              {/if}
            </div>
          </div>
        </div>
      </section>

      <section class="group">
        <div class="group-title">排版与画布</div>
        <div class="group-card">
          {#if !isMobile}
            <div class="group-row stack">
              <label class="row-label" for="font-select">歌词字体</label>
              <div class="select-wrap">
                <select id="font-select" bind:value={fontFamily} onchange={applyAppearance}>
                  <option value="default">系统默认（鸿蒙 / 微软雅黑）</option>
                  <option value="harmony">鸿蒙黑体 (HarmonyOS Sans SC)</option>
                  <option value="yahei">微软雅黑 (Microsoft YaHei)</option>
                  <option value="noto">思源黑体 (Noto Sans SC)</option>
                </select>
                <svg class="select-arrow" viewBox="0 0 12 12" aria-hidden="true">
                  <path d="M3 4.5l3 3 3-3" />
                </svg>
              </div>
            </div>
          {/if}

          <div class="group-row stack">
            <div class="row-between">
              <label class="row-label" for="size-range">歌词字号</label>
              <span class="metric-pill">{fontSize} px</span>
            </div>
            <input
              id="size-range"
              class="slider"
              style="--pct:{fontSizePct}%"
              type="range"
              min="16"
              max="42"
              step="1"
              bind:value={fontSize}
              oninput={applyAppearance}
            />
          </div>

          {#if !isMobile}
            <div class="group-row stack">
              <div class="row-between">
                <label class="row-label" for="opacity-range">背景不透明度</label>
                <span class="metric-pill">{Math.round(opacity * 100)}%</span>
              </div>
              <input
                id="opacity-range"
                class="slider"
                style="--pct:{opacityPct}%"
                type="range"
                min="0.25"
                max="1"
                step="0.05"
                bind:value={opacity}
                oninput={applyAppearance}
              />
            </div>
          {/if}
        </div>
      </section>

      <section class="group">
        <div class="group-title">歌词与偏好</div>
        <div class="group-card">
          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">显示双语翻译</span>
              <span class="row-desc">歌词包含译文时在主歌词下方弱化呈现</span>
            </div>
            <span class="switch">
              <input
                type="checkbox"
                checked={ui.settings.showTranslation}
                onchange={(e) => toggleLyricsOption({ showTranslation: e.currentTarget.checked })}
              />
              <span class="switch-track"></span>
            </span>
          </label>

          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">启用中文歌词源补充</span>
              <span class="row-desc">并发匹配更多中文曲库、逐字时间轴与双语译文</span>
            </div>
            <span class="switch">
              <input
                type="checkbox"
                checked={ui.settings.chineseLyricsEnabled}
                onchange={(e) =>
                  toggleLyricsOption({ chineseLyricsEnabled: e.currentTarget.checked })}
              />
              <span class="switch-track"></span>
            </span>
          </label>

          {#if !isMobile}
            <label class="switch-row">
              <div class="row-copy">
                <span class="row-title">开机自动启动</span>
                <span class="row-desc">系统登录后在托盘静默运行</span>
              </div>
              <span class="switch">
                <input
                  type="checkbox"
                  checked={ui.settings.launchAtStartup}
                  onchange={(e) =>
                    invoke("set_launch_at_startup", { enabled: e.currentTarget.checked })}
                />
                <span class="switch-track"></span>
              </span>
            </label>
          {/if}
        </div>
      </section>

      <section class="group" id="update-section" bind:this={updateSectionEl}>
        <div class="row-between group-head-row">
          <span class="group-title">软件更新</span>
          <span class={["conn-pill", updateBadge.cls]}>{updateBadge.label}</span>
        </div>
        <div class="group-card">
          <div class="group-row stack">
            <div class="row-copy">
              <span class="row-title">{updateTitle}</span>
              <span class="row-desc">{updateSubtitle}</span>
            </div>

            {#if update.release?.releaseNotes && (update.stage === "available" || update.stage === "downloading" || update.stage === "ready")}
              <div class="update-notes">{update.release.releaseNotes}</div>
            {/if}

            {#if update.stage === "downloading"}
              <div class="progress-track" role="progressbar" aria-valuenow={update.percent ?? 0} aria-valuemin="0" aria-valuemax="100">
                <div class="progress-fill" style="width:{Math.max(2, Math.min(100, update.percent ?? 0))}%"></div>
              </div>
            {/if}

            {#if update.error || updateActionError}
              <p class="err-note">{update.error || updateActionError}</p>
            {/if}

            <div class="update-actions">
              {#if update.stage === "checking"}
                <button class="action-btn" disabled>正在检查…</button>
              {:else if update.stage === "downloading"}
                <button class="action-btn danger-soft" onclick={handleCancelUpdate}>取消下载</button>
              {:else if update.stage === "applying"}
                <button class="action-btn accent-btn" disabled>正在更新…</button>
              {:else if update.stage === "ready"}
                {#if isIos}
                  <button class="action-btn accent-btn" onclick={handleApplyUpdate}>前往下载新版</button>
                  <button class="action-btn" onclick={handleCopyUpdateUrl}>
                    {updateCopied ? "已复制链接" : "复制下载链接"}
                  </button>
                {:else}
                  <button class="action-btn accent-btn" onclick={handleApplyUpdate}>
                    {isAndroid ? "安装新版本" : "立即更新并重启"}
                  </button>
                  <button class="action-btn" onclick={handleCheckUpdates}>重新检查</button>
                {/if}
              {:else if update.stage === "available"}
                {#if isIos}
                  <button class="action-btn accent-btn" onclick={handleApplyUpdate}>前往下载新版</button>
                  <button class="action-btn" onclick={handleCopyUpdateUrl}>
                    {updateCopied ? "已复制链接" : "复制下载链接"}
                  </button>
                {:else}
                  <button class="action-btn accent-btn" onclick={handleDownloadUpdate}>下载新版本</button>
                  <button class="action-btn" onclick={handleCheckUpdates}>重新检查</button>
                {/if}
              {:else}
                <button class="action-btn" onclick={handleCheckUpdates}>检查更新</button>
              {/if}
            </div>
          </div>

          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">启动时自动检查更新</span>
              <span class="row-desc">打开软件后自动检测是否有新版本可用</span>
            </div>
            <span class="switch">
              <input
                type="checkbox"
                checked={ui.settings.autoCheckUpdates ?? true}
                onchange={(e) =>
                  invoke("set_auto_check_updates", { enabled: e.currentTarget.checked })}
              />
              <span class="switch-track"></span>
            </span>
          </label>
        </div>
      </section>
    {:else if activeTab === "audio"}
      <section class="group">
        <div class="group-title">音频输入</div>
        <div class="group-card">
          <div class="group-row stack">
            <span class="row-label">采集模式</span>
            <div class={["seg", isIos && "seg-2"]}>
              <button
                class={ui.settings.audioMode === "auto" ? "on" : ""}
                onclick={() => invoke("set_capture_mode", { mode: "auto" })}
              >
                <span>智能模式</span>
              </button>
              {#if !isIos}
                <button
                  class={ui.settings.audioMode === "system-loopback" ? "on" : ""}
                  onclick={() => invoke("set_capture_mode", { mode: "system-loopback" })}
                >
                  <span>系统内录</span>
                </button>
              {/if}
              <button
                class={ui.settings.audioMode === "microphone" ? "on" : ""}
                onclick={() => invoke("set_capture_mode", { mode: "microphone" })}
              >
                <span>麦克风</span>
              </button>
            </div>
            <p class="hint">
              {#if isIos}
                智能模式优先读取系统音乐播放进度，其余播放场景自动通过麦克风实时识曲。
              {:else if isAndroid}
                智能模式优先读取本机播放器媒体信息，无媒体信息时通过已授权系统内录或麦克风持续识曲。
              {:else}
                智能模式优先直连支持媒体控制的播放器，无媒体标签时自动切入系统内录声纹识别。
              {/if}
            </p>
          </div>

          {#if !isMobile}
            <div class="group-row stack">
              <div class="row-between">
                <label class="row-label" for="pb-select">播放设备（系统内录）</label>
                <button class="text-btn" onclick={() => invoke("refresh_audio_devices")}>
                  刷新列表
                </button>
              </div>
              <div class="select-wrap">
                <select
                  id="pb-select"
                  value={ui.settings.playbackDeviceId ?? "default"}
                  onchange={(e) =>
                    invoke("set_audio_device", {
                      kind: "system-loopback",
                      deviceId: e.currentTarget.value === "default" ? null : e.currentTarget.value,
                    })}
                >
                  <option value="default">跟随系统默认播放设备</option>
                  {#each playbackDevices as dev (dev.id)}
                    <option value={dev.id}>{dev.name}{dev.isDefault ? "（默认）" : ""}</option>
                  {/each}
                </select>
                <svg class="select-arrow" viewBox="0 0 12 12" aria-hidden="true">
                  <path d="M3 4.5l3 3 3-3" />
                </svg>
              </div>
            </div>

            <div class="group-row stack">
              <label class="row-label" for="mic-select">麦克风设备（环境监听）</label>
              <div class="select-wrap">
                <select
                  id="mic-select"
                  value={ui.settings.microphoneDeviceId ?? "default"}
                  onchange={(e) =>
                    invoke("set_audio_device", {
                      kind: "microphone",
                      deviceId: e.currentTarget.value === "default" ? null : e.currentTarget.value,
                    })}
                >
                  <option value="default">跟随系统默认麦克风</option>
                  {#each micDevices as dev (dev.id)}
                    <option value={dev.id}>{dev.name}{dev.isDefault ? "（默认）" : ""}</option>
                  {/each}
                </select>
                <svg class="select-arrow" viewBox="0 0 12 12" aria-hidden="true">
                  <path d="M3 4.5l3 3 3-3" />
                </svg>
              </div>
            </div>
          {/if}
        </div>
      </section>

      <section class="group">
        <div class="group-title">播放与切换</div>
        <div class="group-card">
          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">换歌前保持当前歌词</span>
              <span class="row-desc">暂停或播完时冻结进度并保留歌词画面，识别到下一首后自动切换</span>
            </div>
            <span class="switch">
              <input
                type="checkbox"
                checked={ui.settings.holdLyricsUntilNextTrack ?? true}
                onchange={(e) =>
                  invoke("set_hold_lyrics_until_next_track", { enabled: e.currentTarget.checked })}
              />
              <span class="switch-track"></span>
            </span>
          </label>
        </div>
      </section>

      <section class="group">
        <div class="group-title">时间轴微调</div>
        <div class="group-card">
          <div class="group-row stack">
            <div class="row-between">
              <div class="row-copy">
                <span class="row-title">当前设备时间偏移</span>
                <span class="row-desc">
                  {ui.activeDeviceName || "默认音频设备"}{ui.isBluetooth
                    ? " · 已自动补偿蓝牙延迟"
                    : ""}
                </span>
              </div>
              <span class={["metric-pill", ui.manualOffsetMs !== 0 && "accent"]}>
                {fmtOffset(ui.manualOffsetMs)}
              </span>
            </div>
            <div class="offset-row">
              <button onclick={() => invoke("adjust_offset", { deltaMs: -500 })}>-0.5s</button>
              <button onclick={() => invoke("adjust_offset", { deltaMs: -100 })}>-0.1s</button>
              <button class="reset-btn" onclick={() => invoke("reset_offset")}>归零</button>
              <button onclick={() => invoke("adjust_offset", { deltaMs: 100 })}>+0.1s</button>
              <button onclick={() => invoke("adjust_offset", { deltaMs: 500 })}>+0.5s</button>
            </div>
          </div>
        </div>
      </section>
    {:else if activeTab === "companion"}
      {#if remoteSync.active}
        <section class="group">
          <div class="group-title">正在同步</div>
          <div class="sync-active-card">
            <div class="row-between">
              <span class="peer-active-name">{remoteSync.peerName || "远程设备"}</span>
              <div class="pill-group">
                <span class="conn-pill">{remoteSync.channel === "relay" ? "跨网段" : "局域网"}</span>
                <span class={["conn-pill", remoteSync.connected && "ok"]}>
                  {remoteSync.connected ? "已同步" : "连接中"}
                </span>
              </div>
            </div>
            <div class="dev-note">
              {platformLabel(remoteSync.peerPlatform)} · {remoteSync.peerUrl}
            </div>
            {#if remoteSync.error}
              <p class="err-note">{remoteSync.error}</p>
            {/if}
            <button class="action-btn danger-soft" disabled={peerBusy} onclick={disconnectRemotePeer}>
              断开并切回本机独立识曲
            </button>
          </div>
        </section>
      {/if}

      <section class="group">
        <div class="row-between group-head-row">
          <span class="group-title">共享本机歌词（{ui.deviceName || "当前设备"}）</span>
          <span class={["conn-pill", shareRunning && "ok"]}>
            {#if shareRunning}
              {shareClientCount > 0 ? `已连接 ${shareClientCount} 台` : "等待连接"}
            {:else}
              未开启
            {/if}
          </span>
        </div>
        <div class="group-card">
          <div class="group-row stack">
            <div class="seg seg-2">
              <button
                class={shareMode === "lan" ? "on" : ""}
                disabled={companionBusy}
                onclick={() => selectShareMode("lan")}
              >
                <span>局域网直连</span>
              </button>
              <button
                class={shareMode === "relay" ? "on" : ""}
                disabled={companionBusy}
                onclick={() => selectShareMode("relay")}
              >
                <span>跨网段共享</span>
              </button>
            </div>
          </div>

          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">
                {shareMode === "relay" ? "开启跨网段共享" : "开启局域网共享"}
              </span>
              <span class="row-desc">
                {shareMode === "relay"
                  ? "支持不同无线网络或移动数据通过 6 位共享码同步"
                  : "同一无线局域网内设备自动发现并低延迟直连"}
              </span>
            </div>
            <span class="switch">
              <input
                type="checkbox"
                disabled={companionBusy}
                checked={shareRunning}
                onchange={(e) => toggleActiveShare(e.currentTarget.checked)}
              />
              <span class="switch-track"></span>
            </span>
          </label>

          {#if companionError || (shareMode === "relay" && ui?.relay?.error)}
            <div class="group-row">
              <p class="err-note">{companionError || ui.relay.error}</p>
            </div>
          {/if}

          {#if shareMode === "relay" && ui?.relay?.running}
            <div class="group-row stack">
              <div class="share-grid">
                {#if relayQrDataUrl}
                  <div class="qr-box">
                    <img src={relayQrDataUrl} alt="跨网段共享二维码" />
                  </div>
                {/if}
                <div class="share-side">
                  <div class="pin-block">
                    <span class="pin-caption">6 位跨网段共享码</span>
                    <span class="pin-value">{fmtPin(ui.relay.code)}</span>
                  </div>
                  <p class="hint">
                    在另一台设备输入 6 位共享码，或用手机相机扫码直接查看同步歌词。
                  </p>
                </div>
              </div>
              <div class="url-box" title={ui.relay.shareUrl}>{ui.relay.shareUrl}</div>
              <div class="qr-actions">
                <button class="action-btn" onclick={copyActiveShareUrl}>
                  {companionCopied ? "已复制链接" : "复制共享链接"}
                </button>
                <button class="action-btn" disabled={companionBusy} onclick={refreshActiveCode}>
                  刷新共享码
                </button>
              </div>
            </div>
          {:else if shareMode === "lan" && ui?.companion?.running}
            <div class="group-row stack">
              <div class="share-grid">
                {#if qrDataUrl}
                  <div class="qr-box">
                    <img src={qrDataUrl} alt="设备共享二维码" />
                  </div>
                {/if}
                <div class="share-side">
                  <div class="pin-block">
                    <span class="pin-caption">6 位配对码</span>
                    <span class="pin-value">{fmtPin(ui.companion.token)}</span>
                  </div>
                  <p class="hint">
                    另一台设备输入此配对码连接，或手机扫码在浏览器打开同步页。
                  </p>
                </div>
              </div>

              {#if (ui.companion.candidates ?? []).length > 1}
                <div class="sub-field">
                  <label class="row-label" for="lan-host-select">局域网网卡地址</label>
                  <div class="select-wrap">
                    <select
                      id="lan-host-select"
                      value={ui.companion.host}
                      disabled={companionBusy}
                      onchange={(e) => selectCompanionHost(e.currentTarget.value)}
                    >
                      {#each ui.companion.candidates as opt (opt.ip)}
                        <option value={opt.ip}>{opt.label}</option>
                      {/each}
                    </select>
                    <svg class="select-arrow" viewBox="0 0 12 12" aria-hidden="true">
                      <path d="M3 4.5l3 3 3-3" />
                    </svg>
                  </div>
                </div>
              {/if}

              <div class="url-box" title={ui.companion.url}>{ui.companion.url}</div>
              <div class="qr-actions">
                <button class="action-btn" onclick={copyActiveShareUrl}>
                  {companionCopied ? "已复制链接" : "复制共享链接"}
                </button>
                <button class="action-btn" disabled={companionBusy} onclick={refreshActiveCode}>
                  刷新配对码
                </button>
              </div>
            </div>
          {/if}
        </div>
      </section>

      {#if !remoteSync.active}
        <section class="group">
          <div class="row-between group-head-row">
            <span class="group-title">连接其他设备</span>
            <button class="text-btn" onclick={refreshDiscoveredPeers}>刷新附近</button>
          </div>
          <div class="group-card">
            <div class="group-row stack">
              {#if peerError}
                <p class="err-note">{peerError}</p>
              {/if}
              <input
                class="text-input"
                type="text"
                placeholder="输入 6 位跨网段共享码，或粘贴共享链接 / 局域网地址"
                bind:value={manualAddress}
                onkeydown={(e) => e.key === "Enter" && connectManualPeer()}
              />
              <div class="pin-connect-row">
                <input
                  class="text-input"
                  type="text"
                  inputmode="numeric"
                  maxlength="16"
                  placeholder="局域网配对码（跨网段码或完整链接留空）"
                  bind:value={manualPin}
                  onkeydown={(e) => e.key === "Enter" && connectManualPeer()}
                />
                <button
                  class="action-btn compact-btn accent-btn"
                  disabled={peerBusy}
                  onclick={connectManualPeer}
                >
                  连接
                </button>
              </div>
            </div>

            {#if discoveredPeers.length > 0}
              {#each discoveredPeers as peer (peer.deviceId)}
                <div class="group-row stack">
                  <div class="peer-row">
                    <div class="row-copy">
                      <span class="row-title">
                        {peer.deviceName}
                        {#if peer.deviceName !== platformLabel(peer.platform)}
                          <span class="plat-badge">{platformLabel(peer.platform)}</span>
                        {/if}
                      </span>
                      <span class="row-desc">
                        {peer.trackTitle
                          ? `♪ ${peer.trackTitle}${peer.trackArtist ? ` - ${peer.trackArtist}` : ""}`
                          : `${peer.host}:${peer.port}`}
                      </span>
                    </div>
                    <button
                      class="status-btn"
                      onclick={() => {
                        selectedPeerId = selectedPeerId === peer.deviceId ? null : peer.deviceId;
                        peerPinInput = "";
                        peerError = "";
                      }}
                    >
                      {selectedPeerId === peer.deviceId ? "取消" : "连接"}
                    </button>
                  </div>
                  {#if selectedPeerId === peer.deviceId}
                    <div class="pin-connect-row">
                      <input
                        class="text-input"
                        type="text"
                        inputmode="numeric"
                        maxlength="16"
                        placeholder="输入对方 6 位配对码"
                        bind:value={peerPinInput}
                        onkeydown={(e) => e.key === "Enter" && connectDiscoveredPeer(peer)}
                      />
                      <button
                        class="action-btn compact-btn accent-btn"
                        disabled={peerBusy}
                        onclick={() => connectDiscoveredPeer(peer)}
                      >
                        确认同步
                      </button>
                    </div>
                  {/if}
                </div>
              {/each}
            {:else}
              <div class="group-row">
                <p class="hint">
                  同一无线局域网内正在共享的设备会自动出现在此；不同网段可直接输入 6 位跨网段共享码。
                </p>
              </div>
            {/if}
          </div>
        </section>
      {/if}
    {:else if activeTab === "mobile" && isMobile}
      <section class="group">
        <div class="group-title">跨应用悬浮歌词</div>
        <div class="group-card">
          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">
                {isAndroid ? "系统悬浮歌词窗" : "画中画悬浮歌词"}
              </span>
              <span class="row-desc">
                {isAndroid
                  ? "切换到其他应用时在屏幕上方持续滚动当前歌词"
                  : "切到桌面或其他应用时以系统画中画小窗持续更新歌词"}
              </span>
            </div>
            <span class="switch">
              <input
                type="checkbox"
                checked={!!ui.settings.mobileOverlayEnabled}
                onchange={(e) => toggleMobileOverlay(e.currentTarget.checked)}
              />
              <span class="switch-track"></span>
            </span>
          </label>

          {#if isAndroid}
            <label class="switch-row">
              <div class="row-copy">
                <span class="row-title">悬浮窗触摸穿透</span>
                <span class="row-desc">锁定后点击悬浮条直接穿透到底层应用</span>
              </div>
              <span class="switch">
                <input
                  type="checkbox"
                  checked={!!ui.settings.clickThrough}
                  onchange={(e) =>
                    invoke("set_click_through", { locked: e.currentTarget.checked })}
                />
                <span class="switch-track"></span>
              </span>
            </label>
          {/if}
        </div>
      </section>

      {#if mobileNotice}
        <p class="err-note">{mobileNotice}</p>
      {/if}

      <section class="group">
        <div class="row-between group-head-row">
          <span class="group-title">系统权限状态</span>
          <button class="text-btn" onclick={() => invoke("get_mobile_permissions")}>刷新状态</button>
        </div>
        <div class="group-card">
          <div class="perm-row">
            <div class="row-copy">
              <span class="row-title">麦克风采集</span>
              <span class="row-desc">识别环境音箱与外放歌曲</span>
            </div>
            <button
              class={["status-btn", isGranted(ui?.mobilePermissions?.microphone) ? "granted" : "prompt"]}
              onclick={() => requestMobilePerm("microphone")}
            >
              {#if isGranted(ui?.mobilePermissions?.microphone)}<i class="ok-dot"></i>{/if}
              <span>{permLabel(ui?.mobilePermissions?.microphone)}</span>
            </button>
          </div>

          {#if isAndroid}
            <div class="perm-row">
              <div class="row-copy">
                <span class="row-title">
                  媒体会话读取
                  {#if !isGranted(ui?.mobilePermissions?.mediaListener)}
                    <span class="rec-badge">推荐</span>
                  {/if}
                </span>
                <span class="row-desc">直连本机音乐软件的曲目、暂停与精准进度</span>
              </div>
              <button
                class={["status-btn", isGranted(ui?.mobilePermissions?.mediaListener) ? "granted" : "prompt"]}
                onclick={() => requestMobilePerm("mediaListener")}
              >
                {#if isGranted(ui?.mobilePermissions?.mediaListener)}<i class="ok-dot"></i>{/if}
                <span>{permLabel(ui?.mobilePermissions?.mediaListener)}</span>
              </button>
            </div>

            <div class="perm-row">
              <div class="row-copy">
                <span class="row-title">悬浮窗显示</span>
                <span class="row-desc">在其他应用上方持续展示当前歌词</span>
              </div>
              <button
                class={["status-btn", isGranted(ui?.mobilePermissions?.overlay) ? "granted" : "prompt"]}
                onclick={() => requestMobilePerm("overlay")}
              >
                {#if isGranted(ui?.mobilePermissions?.overlay)}<i class="ok-dot"></i>{/if}
                <span>{permLabel(ui?.mobilePermissions?.overlay)}</span>
              </button>
            </div>

            {#if ui?.mobilePermissions?.playbackCaptureSupported}
              <div class="perm-row">
                <div class="row-copy">
                  <span class="row-title">系统音频内录</span>
                  <span class="row-desc">捕获允许录制的媒体应用内部音频</span>
                </div>
                <button
                  class={["status-btn", ui.mobilePermissions.playbackCaptureGranted ? "granted" : "prompt"]}
                  onclick={() => requestMobilePerm("playback")}
                >
                  {#if ui.mobilePermissions.playbackCaptureGranted}<i class="ok-dot"></i>{/if}
                  <span>{ui.mobilePermissions.playbackCaptureGranted ? "已授权" : "去授权"}</span>
                </button>
              </div>
            {/if}
          {:else if isIos}
            <div class="perm-row">
              <div class="row-copy">
                <span class="row-title">音乐媒体库</span>
                <span class="row-desc">读取系统音乐当前曲目、暂停状态与精准秒数</span>
              </div>
              <button
                class={["status-btn", isGranted(ui?.mobilePermissions?.appleMusic) ? "granted" : "prompt"]}
                onclick={() => requestMobilePerm("appleMusic")}
              >
                {#if isGranted(ui?.mobilePermissions?.appleMusic)}<i class="ok-dot"></i>{/if}
                <span>{permLabel(ui?.mobilePermissions?.appleMusic)}</span>
              </button>
            </div>
          {/if}
        </div>
      </section>
    {:else}
      <section class="group">
        <div class="group-title">全局快捷键</div>
        <div class="group-card">
          <div class="group-row">
            <p class="hint">
              点击右侧键位后，按下组合键（需包含 Ctrl、Alt 或 Shift）即可生效。
            </p>
          </div>
          {#each [
            ["toggleWindow", "显示 / 隐藏悬浮窗"],
            ["togglePause", "暂停 / 恢复持续监听"],
            ["toggleClickThrough", "锁定 / 解锁鼠标穿透"],
            ["offsetMinus", "时间偏移减 0.1 秒"],
            ["offsetPlus", "时间偏移加 0.1 秒"],
          ] as [field, title]}
            <div class="sc-row">
              <span class="row-title">{title}</span>
              <button
                class={["kbd-btn", recordingField === field && "recording"]}
                onclick={() => (recordingField = recordingField === field ? null : field)}
              >
                {recordingField === field ? "按下组合键…" : shortcuts[field] || "未设置"}
              </button>
            </div>
          {/each}
        </div>
        {#if shortcutMessage}
          <p class="hint status-hint">{shortcutMessage}</p>
        {/if}
      </section>
    {/if}
  </div>

  <div class="sheet-foot">
    <button class="ver-btn" onclick={jumpToUpdateSection} title="查看软件更新">
      {#if hasUpdateAvailable}<i class="ver-dot"></i>{/if}
      <span>OKayLyric {ui?.appVersion ?? "0.3.0"} · GPL-3.0</span>
    </button>
    <div class="foot-actions">
      <button class="ghost" onclick={handleClearCache}>
        {cacheCleared ? "已清理" : "清理歌词缓存"}
      </button>
      <button class="primary" onclick={onclose}>完成</button>
    </div>
  </div>
</div>

<style>
  .sheet {
    position: absolute;
    inset: 0;
    z-index: 20;
    display: flex;
    flex-direction: column;
    padding: 16px 16px 13px;
    background: var(--sheet-bg);
    backdrop-filter: blur(28px) saturate(1.25);
    -webkit-backdrop-filter: blur(28px) saturate(1.25);
    border-radius: inherit;
    color: var(--ink);
    overflow: hidden;
  }

  .sheet.mobile-sheet {
    padding-top: calc(16px + env(safe-area-inset-top));
    padding-bottom: calc(16px + env(safe-area-inset-bottom));
  }

  .sheet-ambient {
    position: absolute;
    inset: 0;
    pointer-events: none;
    background:
      radial-gradient(ellipse 80% 42% at 15% -6%, color-mix(in srgb, var(--c1) 22%, transparent), transparent 68%),
      radial-gradient(ellipse 68% 36% at 92% 4%, color-mix(in srgb, var(--c2) 20%, transparent), transparent 65%);
  }

  .sheet.light .sheet-ambient {
    opacity: 0.32;
  }

  .sheet-head,
  .tabs,
  .body,
  .sheet-foot {
    position: relative;
    z-index: 1;
  }

  .sheet-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .head-title {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .head-icon {
    width: 26px;
    height: 26px;
    border-radius: 8px;
    background: var(--accent-soft);
    border: 1px solid var(--accent-border);
    color: var(--ink);
    display: grid;
    place-items: center;
  }

  .head-icon svg {
    width: 14px;
    height: 14px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.5;
    stroke-linecap: round;
  }

  h2 {
    margin: 0;
    font-size: 16px;
    font-weight: 700;
    letter-spacing: -0.01em;
  }

  .close-btn {
    width: 28px;
    height: 28px;
    border: 1px solid var(--border-subtle);
    border-radius: 50%;
    background: var(--sheet-card);
    color: var(--ink-2);
    display: grid;
    place-items: center;
    cursor: pointer;
    transition: background 0.16s, color 0.16s, transform 0.16s;
  }

  .close-btn:hover {
    background: var(--sheet-card-hover);
    color: var(--ink);
  }

  .close-btn svg {
    width: 11px;
    height: 11px;
    stroke: currentColor;
    stroke-width: 1.6;
    stroke-linecap: round;
    fill: none;
  }

  .tabs {
    margin-top: 12px;
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 4px;
    padding: 4px;
    border-radius: 12px;
    background: var(--sheet-card);
    border: 1px solid var(--border-subtle);
  }

  .tabs button {
    border: 1px solid transparent;
    border-radius: 9px;
    padding: 7px 4px;
    font-size: 12px;
    font-weight: 600;
    background: transparent;
    color: var(--ink-2);
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
    cursor: pointer;
    transition: background 0.16s, color 0.16s, border-color 0.16s, box-shadow 0.16s;
  }

  .tabs button svg {
    width: 13px;
    height: 13px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.5;
    stroke-linecap: round;
    stroke-linejoin: round;
    flex: none;
  }

  .tabs button:hover {
    color: var(--ink);
  }

  .tabs button.active {
    background: var(--sheet-card-hover);
    border-color: var(--border-subtle);
    color: var(--ink);
    box-shadow: 0 2px 8px rgba(0, 0, 0, 0.14);
  }

  .sheet.light .tabs button.active {
    background: #ffffff;
    box-shadow: 0 1px 6px rgba(22, 20, 29, 0.08);
  }

  .body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    margin-top: 12px;
    padding-right: 2px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  /* 顶部实时歌词预览卡 */
  .preview-card {
    position: relative;
    overflow: hidden;
    border-radius: 14px;
    padding: 13px 15px;
    background: linear-gradient(135deg, rgba(28, 16, 36, 0.94), rgba(18, 13, 28, 0.96));
    border: 1px solid rgba(255, 255, 255, 0.12);
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08);
  }

  .preview-card.preview-light {
    background: linear-gradient(135deg, rgba(255, 255, 255, 0.96), rgba(240, 238, 248, 0.96));
    border-color: rgba(22, 20, 29, 0.1);
    color: #16141d;
  }

  .preview-card.preview-minimal {
    background:
      linear-gradient(135deg, rgba(24, 22, 32, 0.72), rgba(14, 13, 20, 0.82)),
      repeating-conic-gradient(rgba(255, 255, 255, 0.06) 0% 25%, transparent 0% 50%) 50% / 12px 12px;
  }

  .preview-glow {
    position: absolute;
    inset: -40%;
    pointer-events: none;
    background:
      radial-gradient(circle at 22% 35%, color-mix(in srgb, var(--c1) 46%, transparent), transparent 55%),
      radial-gradient(circle at 82% 70%, color-mix(in srgb, var(--c2) 42%, transparent), transparent 55%);
    filter: blur(26px);
    opacity: 0.65;
  }

  .preview-card.preview-light .preview-glow {
    opacity: 0.22;
  }

  .preview-inner {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .preview-prev {
    font-size: 11.5px;
    font-weight: 600;
    opacity: 0.36;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .preview-main {
    font-weight: 700;
    line-height: 1.25;
    letter-spacing: -0.012em;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .preview-trans {
    font-size: 11.5px;
    opacity: 0.68;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* 分组卡片系统 */
  .group {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .group-head-row {
    padding: 0 2px;
  }

  .group-title {
    padding: 0 2px;
    font-size: 11.5px;
    font-weight: 600;
    letter-spacing: 0.02em;
    color: var(--ink-2);
  }

  .group-head-row .group-title {
    padding: 0;
  }

  .group-card {
    border-radius: 14px;
    background: var(--sheet-card);
    border: 1px solid var(--border-subtle);
    overflow: hidden;
  }

  .sheet.light .group-card {
    box-shadow: 0 1px 4px rgba(22, 20, 29, 0.04);
  }

  .group-row,
  .switch-row,
  .perm-row,
  .sc-row {
    padding: 11px 13px;
  }

  .group-card > * + * {
    border-top: 1px solid var(--border-subtle);
  }

  .group-row.stack {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .sub-field {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .row-between {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .row-label {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--ink);
  }

  .row-copy {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .row-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--ink);
  }

  .row-desc {
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--ink-2);
  }

  .metric-pill {
    font-size: 11.5px;
    font-family: var(--font-mono);
    font-weight: 600;
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--sheet-card-hover);
    color: var(--ink-2);
    flex: none;
  }

  .metric-pill.accent {
    background: var(--accent-soft);
    color: var(--ink);
    border: 1px solid var(--accent-border);
  }

  /* 柔和分段选择器 */
  .seg {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 6px;
  }

  .seg.seg-2 {
    grid-template-columns: repeat(2, 1fr);
  }

  .seg button {
    border: 1px solid var(--border-subtle);
    border-radius: 10px;
    padding: 8px 6px;
    font-size: 12.5px;
    font-weight: 500;
    background: var(--sheet-input);
    color: var(--ink-2);
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    cursor: pointer;
    transition: background 0.16s, border-color 0.16s, color 0.16s, box-shadow 0.16s;
  }

  .seg button:hover {
    background: var(--sheet-card-hover);
    color: var(--ink);
  }

  .seg button.on {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--ink);
    font-weight: 600;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.14);
  }

  .mini-glyph {
    display: inline-flex;
    flex-direction: column;
    justify-content: center;
    gap: 2px;
    width: 12px;
    height: 12px;
    flex: none;
  }

  .mini-glyph i {
    display: block;
    height: 2px;
    border-radius: 2px;
    background: currentColor;
  }

  .mini-glyph.g-single i {
    width: 12px;
  }

  .mini-glyph.g-compact i:first-child {
    width: 12px;
  }
  .mini-glyph.g-compact i:last-child {
    width: 8px;
    opacity: 0.6;
  }

  .mini-glyph.g-multi i:nth-child(1) {
    width: 8px;
    opacity: 0.45;
  }
  .mini-glyph.g-multi i:nth-child(2) {
    width: 12px;
  }
  .mini-glyph.g-multi i:nth-child(3) {
    width: 9px;
    opacity: 0.45;
  }

  .swatch {
    width: 10px;
    height: 10px;
    border-radius: 50%;
    flex: none;
    border: 1px solid rgba(255, 255, 255, 0.28);
  }

  .swatch-ambient {
    background: linear-gradient(135deg, #e0566f, #52296e);
  }

  .swatch-frost {
    background: linear-gradient(135deg, #ffffff, #d9d6e8);
    border-color: rgba(22, 20, 29, 0.2);
  }

  .swatch-minimal {
    background: linear-gradient(135deg, rgba(255, 255, 255, 0.35) 50%, rgba(20, 16, 28, 0.8) 50%);
  }

  /* 定制下拉框 */
  .select-wrap {
    position: relative;
  }

  select {
    width: 100%;
    appearance: none;
    -webkit-appearance: none;
    padding: 8px 30px 8px 11px;
    border-radius: 10px;
    border: 1px solid var(--border-subtle);
    background: var(--sheet-input);
    color: var(--ink);
    font-size: 12.5px;
    cursor: pointer;
    transition: border-color 0.16s, background 0.16s;
  }

  select:hover {
    border-color: var(--accent-border);
  }

  select option {
    background: #1d1627;
    color: #ffffff;
  }

  .sheet.light select option {
    background: #ffffff;
    color: #16141d;
  }

  .select-arrow {
    position: absolute;
    right: 10px;
    top: 50%;
    transform: translateY(-50%);
    width: 12px;
    height: 12px;
    pointer-events: none;
    fill: none;
    stroke: var(--ink-2);
    stroke-width: 1.6;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* 精致渐进轨道滑块 */
  .slider {
    -webkit-appearance: none;
    appearance: none;
    width: 100%;
    height: 5px;
    border-radius: 999px;
    background: linear-gradient(
      90deg,
      var(--accent) 0%,
      var(--accent) var(--pct, 50%),
      var(--surface-card-active) var(--pct, 50%),
      var(--surface-card-active) 100%
    );
    outline: none;
    cursor: pointer;
    margin: 4px 0 2px;
  }

  .slider::-webkit-slider-thumb {
    -webkit-appearance: none;
    appearance: none;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: #ffffff;
    border: 2px solid var(--accent);
    box-shadow: 0 1px 6px rgba(0, 0, 0, 0.35);
    transition: transform 0.14s ease;
  }

  .slider::-webkit-slider-thumb:hover {
    transform: scale(1.12);
  }

  .slider::-moz-range-thumb {
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: #ffffff;
    border: 2px solid var(--accent);
    box-shadow: 0 1px 6px rgba(0, 0, 0, 0.35);
  }

  /* 定制滑动开关 */
  .switch-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    cursor: pointer;
    transition: background 0.15s;
  }

  .switch-row:hover {
    background: var(--sheet-card-hover);
  }

  .switch {
    position: relative;
    display: inline-flex;
    align-items: center;
    flex: none;
  }

  .switch input {
    position: absolute;
    opacity: 0;
    width: 40px;
    height: 24px;
    margin: 0;
    cursor: pointer;
  }

  .switch-track {
    width: 40px;
    height: 23px;
    border-radius: 999px;
    background: var(--surface-card-active);
    border: 1px solid var(--border-subtle);
    position: relative;
    transition: background 0.2s ease, border-color 0.2s ease;
  }

  .switch-track::after {
    content: "";
    position: absolute;
    top: 2px;
    left: 2px;
    width: 17px;
    height: 17px;
    border-radius: 50%;
    background: #ffffff;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.28);
    transition: transform 0.2s cubic-bezier(0.22, 1, 0.36, 1);
  }

  .switch input:checked + .switch-track {
    background: var(--accent);
    border-color: transparent;
  }

  .switch input:checked + .switch-track::after {
    transform: translateX(17px);
  }

  .switch input:focus-visible + .switch-track {
    outline: 2px solid var(--ink);
    outline-offset: 2px;
  }

  .switch input:disabled + .switch-track {
    opacity: 0.5;
  }

  /* 同步与共享模块 */
  .sync-active-card {
    padding: 12px 13px;
    border-radius: 14px;
    border: 1px solid rgba(74, 222, 128, 0.36);
    background: rgba(74, 222, 128, 0.08);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .peer-active-name {
    font-size: 14.5px;
    font-weight: 700;
    color: var(--ink);
  }

  .pill-group {
    display: flex;
    align-items: center;
    gap: 5px;
  }

  .conn-pill {
    font-size: 11px;
    font-weight: 600;
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--sheet-card-hover);
    color: var(--ink-2);
  }

  .conn-pill.ok {
    background: rgba(74, 222, 128, 0.2);
    color: #4ade80;
  }

  .sheet.light .conn-pill.ok {
    background: rgba(22, 163, 74, 0.14);
    color: #15803d;
  }

  .conn-pill.accent {
    background: var(--accent-soft);
    color: var(--ink);
    border: 1px solid var(--accent-border);
  }

  .update-notes {
    padding: 8px 10px;
    border-radius: 10px;
    background: var(--sheet-input);
    border: 1px solid var(--border-subtle);
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--ink-2);
    white-space: pre-wrap;
    max-height: 82px;
    overflow-y: auto;
  }

  .progress-track {
    width: 100%;
    height: 6px;
    border-radius: 999px;
    background: var(--surface-card-active);
    overflow: hidden;
  }

  .progress-fill {
    height: 100%;
    border-radius: 999px;
    background: var(--accent);
    transition: width 0.2s ease;
  }

  .update-actions {
    display: flex;
    align-items: center;
    gap: 7px;
  }

  .update-actions .action-btn {
    flex: 1;
  }

  .share-grid {
    display: flex;
    align-items: center;
    gap: 12px;
  }

  .share-side {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .pin-block {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 8px 11px;
    border-radius: 10px;
    background: var(--sheet-input);
    border: 1px solid var(--border-subtle);
  }

  .pin-caption {
    font-size: 11px;
    color: var(--ink-2);
  }

  .pin-value {
    font-size: 21px;
    font-weight: 700;
    letter-spacing: 0.08em;
    font-family: var(--font-mono);
    color: var(--ink);
  }

  .qr-box {
    flex: none;
    padding: 6px;
    border-radius: 11px;
    background: #ffffff;
    box-shadow: 0 4px 16px rgba(0, 0, 0, 0.22);
  }

  .qr-box img {
    display: block;
    width: 104px;
    height: 104px;
  }

  .peer-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .plat-badge,
  .rec-badge {
    display: inline-block;
    margin-left: 5px;
    padding: 1px 6px;
    border-radius: 999px;
    font-size: 10.5px;
    font-weight: 600;
    vertical-align: middle;
  }

  .plat-badge {
    background: var(--sheet-card-hover);
    color: var(--ink-2);
  }

  .rec-badge {
    background: var(--accent-soft);
    color: var(--ink);
    border: 1px solid var(--accent-border);
  }

  .pin-connect-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .text-input {
    width: 100%;
    min-width: 0;
    flex: 1;
    padding: 8px 10px;
    border-radius: 10px;
    border: 1px solid var(--border-subtle);
    background: var(--sheet-input);
    color: var(--ink);
    font-size: 12px;
    font-family: var(--font-mono);
    outline: none;
    transition: border-color 0.16s;
  }

  .text-input:focus {
    border-color: var(--accent-border);
  }

  .text-input::placeholder {
    color: var(--ink-3);
    font-family: var(--font-default);
  }

  .url-box {
    font-size: 11.5px;
    font-family: var(--font-mono);
    color: var(--ink-2);
    padding: 7px 10px;
    border-radius: 9px;
    background: var(--sheet-input);
    border: 1px solid var(--border-subtle);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .qr-actions {
    display: grid;
    grid-template-columns: repeat(2, 1fr);
    gap: 7px;
  }

  .action-btn {
    border: 1px solid var(--border-subtle);
    border-radius: 10px;
    padding: 8px 10px;
    font-size: 12px;
    font-weight: 600;
    background: var(--sheet-card-hover);
    color: var(--ink);
    cursor: pointer;
    transition: background 0.15s, border-color 0.15s;
  }

  .seg button:disabled,
  .action-btn:disabled {
    opacity: 0.48;
    cursor: not-allowed;
  }

  .action-btn:hover:not(:disabled) {
    border-color: var(--accent-border);
  }

  .action-btn.accent-btn {
    background: var(--accent-soft);
    border-color: var(--accent-border);
  }

  .action-btn.danger-soft {
    background: rgba(239, 68, 68, 0.14);
    border-color: rgba(239, 68, 68, 0.34);
  }

  .compact-btn {
    flex: none;
    padding: 8px 14px;
  }

  /* 权限与状态胶囊按钮 */
  .perm-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .status-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    border: 1px solid var(--border-subtle);
    border-radius: 999px;
    padding: 5px 11px;
    font-size: 11.5px;
    font-weight: 600;
    background: var(--sheet-card-hover);
    color: var(--ink);
    cursor: pointer;
    flex: none;
    transition: background 0.15s, border-color 0.15s;
  }

  .status-btn.granted {
    background: rgba(74, 222, 128, 0.16);
    border-color: rgba(74, 222, 128, 0.34);
    color: #86efac;
  }

  .sheet.light .status-btn.granted {
    background: rgba(22, 163, 74, 0.12);
    border-color: rgba(22, 163, 74, 0.3);
    color: #15803d;
  }

  .status-btn.prompt {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--ink);
  }

  .ok-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
  }

  .dev-note {
    font-size: 12px;
    color: var(--ink-2);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .offset-row {
    display: grid;
    grid-template-columns: repeat(5, 1fr);
    gap: 6px;
  }

  .offset-row button {
    border: 1px solid var(--border-subtle);
    border-radius: 9px;
    padding: 7px 0;
    font-size: 12px;
    font-family: var(--font-mono);
    font-weight: 600;
    background: var(--sheet-input);
    color: var(--ink);
    cursor: pointer;
    transition: background 0.14s, border-color 0.14s;
  }

  .offset-row button:hover {
    background: var(--sheet-card-hover);
    border-color: var(--accent-border);
  }

  .offset-row button.reset-btn {
    font-family: var(--font-default);
    background: var(--sheet-card-hover);
  }

  .hint {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.48;
    color: var(--ink-2);
  }

  .status-hint {
    padding: 0 2px;
  }

  .err-note {
    margin: 0;
    font-size: 12px;
    line-height: 1.45;
    color: #fca5a5;
  }

  .sheet.light .err-note {
    color: #dc2626;
  }

  .text-btn {
    border: 0;
    background: none;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--accent);
    cursor: pointer;
    padding: 0;
  }

  .text-btn:hover {
    text-decoration: underline;
  }

  .sc-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .kbd-btn {
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
    padding: 5px 10px;
    font-size: 11.5px;
    font-family: var(--font-mono);
    font-weight: 600;
    background: var(--sheet-input);
    box-shadow: inset 0 -1px 0 rgba(0, 0, 0, 0.2);
    color: var(--ink);
    cursor: pointer;
    flex: none;
    transition: border-color 0.15s, background 0.15s;
  }

  .kbd-btn:hover {
    border-color: var(--accent-border);
  }

  .kbd-btn.recording {
    border-color: var(--accent);
    background: var(--accent-soft);
  }

  .sheet-foot {
    margin-top: 12px;
    padding-top: 10px;
    border-top: 1px solid var(--border-subtle);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .ver-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    border: 0;
    background: none;
    padding: 0;
    font-size: 11.5px;
    color: var(--ink-3);
    cursor: pointer;
    transition: color 0.15s;
  }

  .ver-btn:hover {
    color: var(--ink-2);
  }

  .ver-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent);
  }

  .foot-actions {
    display: flex;
    gap: 7px;
  }

  .ghost,
  .primary {
    border-radius: 999px;
    padding: 6px 14px;
    font-size: 12.5px;
    font-weight: 600;
    cursor: pointer;
    transition: opacity 0.15s, background 0.15s;
  }

  .ghost {
    border: 1px solid var(--border-subtle);
    background: var(--sheet-card);
    color: var(--ink-2);
  }

  .ghost:hover {
    background: var(--sheet-card-hover);
    color: var(--ink);
  }

  .primary {
    border: 0;
    background: var(--accent);
    color: #ffffff;
    padding: 6px 18px;
  }

  .primary:hover {
    opacity: 0.92;
  }
</style>
