<script>
  import { untrack } from "svelte";
  import { copyToClipboard, invoke } from "./lib/bridge.js";

  let { ui, initialTab = "display", focusUpdateSeq = 0, onclose } = $props();

  const initial = untrack(() => ui?.settings ?? {});
  const initTab = untrack(() => initialTab);
  let activeTab = $state(initTab);
  let bodyEl = $state(null);
  let updateSectionEl = $state(null);
  let handledFocusSeq = 0;
  let pendingUpdateScroll = false;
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
  let diagBusy = $state(false);
  let diagMessage = $state("");
  let liveActivityBusy = $state(false);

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
  const opacityPct = $derived(Math.max(0, Math.min(100, Number(opacity) * 100)));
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

  // 切换标签页时独立重置滚动位置回顶部，避免不同分组页共享同一滚动偏移
  $effect(() => {
    void activeTab;
    if (pendingUpdateScroll) {
      pendingUpdateScroll = false;
      return;
    }
    if (bodyEl) {
      bodyEl.scrollTop = 0;
    }
  });

  $effect(() => {
    if (focusUpdateSeq > handledFocusSeq) {
      handledFocusSeq = focusUpdateSeq;
      if (activeTab !== "display") {
        pendingUpdateScroll = true;
        activeTab = "display";
      }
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

  function selectTab(tab) {
    if (activeTab === tab) {
      if (bodyEl) bodyEl.scrollTop = 0;
      return;
    }
    activeTab = tab;
    if (bodyEl) bodyEl.scrollTop = 0;
  }

  const discoveredPeers = $derived(ui?.discoveredPeers ?? []);
  const update = $derived(
    ui?.update ?? {
      stage: "idle",
      currentVersion: ui?.appVersion ?? "0.4.10",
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
    return { label: `v${ui?.appVersion ?? "0.4.10"}`, cls: "" };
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
    return `当前版本 v${ui?.appVersion ?? "0.4.10"}`;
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
    if (update.stage === "latest") return `v${ui?.appVersion ?? "0.4.10"} 已是当前最新正式版本`;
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
    if (activeTab !== "display") {
      pendingUpdateScroll = true;
      activeTab = "display";
    }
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
      autoTranslateMissing:
        patch.autoTranslateMissing ?? (ui.settings.autoTranslateMissing ?? true),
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

  async function toggleLiveActivity(enabled, restart = false) {
    mobileNotice = "";
    liveActivityBusy = true;
    try {
      if (restart) await invoke("set_live_activity", { enabled: false });
      await invoke("set_live_activity", { enabled });
    } catch (err) {
      mobileNotice = String(err);
    } finally {
      liveActivityBusy = false;
    }
  }

  async function handleDiagnosticReport(share = false) {
    diagBusy = true;
    diagMessage = "";
    try {
      if (isIos) {
        const bytes = await invoke("send_diagnostics", { share });
        diagMessage = bytes ? `已${share ? "导出" : "复制"}日志（${(bytes / 1024).toFixed(1)} KB）` : "已取消导出";
        return;
      }
      const report = await invoke("export_diagnostic_report");
      const text = typeof report === "string" ? report : JSON.stringify(report, null, 2);
      const ok = await copyToClipboard(text);
      const kb = (new Blob([text]).size / 1024).toFixed(1);
      diagMessage = ok ? `已复制日志（${kb} KB）` : "复制未完成，可通过局域网共享获取日志";
    } catch (err) {
      diagMessage = String(err);
    } finally {
      diagBusy = false;
    }
  }

  async function handleOpenLogFolder() {
    diagMessage = "";
    try {
      await invoke("open_log_folder");
    } catch (err) {
      diagMessage = String(err);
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

  <!-- 经典 iOS 17/18 顶部拉手与毛玻璃导航栏 -->
  <div class="nav-shell" data-tauri-drag-region>
    <div class="grabber" aria-hidden="true"></div>

    <div class="sheet-head" data-tauri-drag-region>
      <div class="nav-side left">
        <button class="nav-text-btn muted" onclick={handleClearCache}>
          {cacheCleared ? "已清理" : "清缓存"}
        </button>
      </div>
      <h2 id="prefs-title" data-tauri-drag-region>偏好设置</h2>
      <div class="nav-side right">
        <button class="nav-text-btn done" onclick={onclose}>完成</button>
      </div>
    </div>

    <div class="ios-seg-tabs" role="tablist">
      <button
        role="tab"
        aria-selected={activeTab === "display"}
        class={activeTab === "display" ? "active" : ""}
        onclick={() => selectTab("display")}
      >
        <span>外观</span>
      </button>
      <button
        role="tab"
        aria-selected={activeTab === "audio"}
        class={activeTab === "audio" ? "active" : ""}
        onclick={() => selectTab("audio")}
      >
        <span>音频</span>
      </button>
      <button
        role="tab"
        aria-selected={activeTab === "companion"}
        class={activeTab === "companion" ? "active" : ""}
        onclick={() => selectTab("companion")}
      >
        <span>共享</span>
      </button>
      {#if isMobile}
        <button
          role="tab"
          aria-selected={activeTab === "mobile"}
          class={activeTab === "mobile" ? "active" : ""}
          onclick={() => selectTab("mobile")}
        >
          <span>权限</span>
        </button>
      {:else}
        <button
          role="tab"
          aria-selected={activeTab === "shortcuts"}
          class={activeTab === "shortcuts" ? "active" : ""}
          onclick={() => selectTab("shortcuts")}
        >
          <span>快捷键</span>
        </button>
      {/if}
    </div>
  </div>

  <div class="body" bind:this={bodyEl}>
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
          <div class="group-row stack">
            <span class="row-label">显示布局</span>
            <div class="ios-seg">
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

          <div class="group-row stack">
            <span class="row-label">界面主题</span>
            <div class={["ios-seg", isMobile && "seg-2"]}>
              <button
                class={ui.settings.theme === "frost-light" ? "on" : ""}
                onclick={() => invoke("set_theme", { theme: "frost-light" })}
              >
                <span class="swatch swatch-frost" aria-hidden="true"></span>
                <span>浅色磨砂</span>
              </button>
              <button
                class={ui.settings.theme === "ambient" ? "on" : ""}
                onclick={() => invoke("set_theme", { theme: "ambient" })}
              >
                <span class="swatch swatch-ambient" aria-hidden="true"></span>
                <span>深色流光</span>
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
        {#if isMobile}
          <p class="group-footer">
            {isAndroid
              ? "显示布局会同时应用于应用主界面与系统悬浮歌词窗。"
              : "显示布局会同时应用于应用主界面与画中画悬浮歌词。"}
          </p>
        {/if}
      </section>

      <section class="group">
        <div class="group-title">排版与透明度</div>
        <div class="group-card">
          {#if !isMobile}
            <div class="group-row select-row">
              <label class="row-label" for="font-select">歌词字体</label>
              <div class="select-wrap inline-select">
                <select id="font-select" bind:value={fontFamily} onchange={applyAppearance}>
                  <option value="default">系统默认</option>
                  <option value="harmony">鸿蒙黑体</option>
                  <option value="yahei">微软雅黑</option>
                  <option value="noto">思源黑体</option>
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
              <span class="metric-value">{fontSize} px</span>
            </div>
            <input
              id="size-range"
              class="ios-slider"
              style="--pct:{fontSizePct}%"
              type="range"
              min="16"
              max="42"
              step="1"
              bind:value={fontSize}
              oninput={applyAppearance}
            />
          </div>

          {#if !isIos}
            <div class="group-row stack">
              <div class="row-between">
                <label class="row-label" for="opacity-range">
                  {isAndroid ? "悬浮窗背景不透明度" : "背景不透明度"}
                </label>
                <span class="metric-value">
                  {Math.round(opacity * 100) === 0 ? "0%（纯透明）" : `${Math.round(opacity * 100)}%`}
                </span>
              </div>
              <input
                id="opacity-range"
                class="ios-slider"
                style="--pct:{opacityPct}%"
                type="range"
                min="0"
                max="1"
                step="0.05"
                bind:value={opacity}
                oninput={applyAppearance}
              />
            </div>
          {/if}
        </div>
        {#if !isIos}
          <p class="group-footer">调至 0% 时完全隐藏背景底板，仅保留清晰歌词文字。</p>
        {/if}
      </section>

      <section class="group">
        <div class="group-title">歌词与翻译</div>
        <div class="group-card">
          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">显示双语翻译</span>
              <span class="row-desc">在主歌词下方呈现规范简体中文译文</span>
            </div>
            <span class="ios-switch">
              <input
                type="checkbox"
                checked={ui.settings.showTranslation}
                onchange={(e) => toggleLyricsOption({ showTranslation: e.currentTarget.checked })}
              />
              <span class="switch-track"></span>
            </span>
          </label>

          {#if ui.settings.showTranslation}
            <label class="switch-row">
              <div class="row-copy">
                <span class="row-title">自动补全外语歌词翻译</span>
                <span class="row-desc">外语歌缺少或部分缺译文时自动逐句补全并本地缓存</span>
              </div>
              <span class="ios-switch">
                <input
                  type="checkbox"
                  checked={ui.settings.autoTranslateMissing ?? true}
                  onchange={(e) =>
                    toggleLyricsOption({ autoTranslateMissing: e.currentTarget.checked })}
                />
                <span class="switch-track"></span>
              </span>
            </label>
          {/if}

          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">启用中文歌词源补充</span>
              <span class="row-desc">并发匹配中文曲库、逐字时间轴与简体双语译文</span>
            </div>
            <span class="ios-switch">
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
              <span class="ios-switch">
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
              <div
                class="progress-track"
                role="progressbar"
                aria-valuenow={update.percent ?? 0}
                aria-valuemin="0"
                aria-valuemax="100"
              >
                <div
                  class="progress-fill"
                  style="width:{Math.max(2, Math.min(100, update.percent ?? 0))}%"
                ></div>
              </div>
            {/if}

            {#if update.error || updateActionError}
              <p class="err-note">{update.error || updateActionError}</p>
            {/if}

            <div class="update-actions">
              {#if update.stage === "checking"}
                <button class="ios-btn" disabled>正在检查…</button>
              {:else if update.stage === "downloading"}
                <button class="ios-btn danger-soft" onclick={handleCancelUpdate}>取消下载</button>
              {:else if update.stage === "applying"}
                <button class="ios-btn accent-btn" disabled>正在更新…</button>
              {:else if update.stage === "ready"}
                {#if isIos}
                  <button class="ios-btn accent-btn" onclick={handleApplyUpdate}>前往下载新版</button>
                  <button class="ios-btn" onclick={handleCopyUpdateUrl}>
                    {updateCopied ? "已复制链接" : "复制下载链接"}
                  </button>
                {:else}
                  <button class="ios-btn accent-btn" onclick={handleApplyUpdate}>
                    {isAndroid ? "安装新版本" : "立即更新并重启"}
                  </button>
                  <button class="ios-btn" onclick={handleCheckUpdates}>重新检查</button>
                {/if}
              {:else if update.stage === "available"}
                {#if isIos}
                  <button class="ios-btn accent-btn" onclick={handleApplyUpdate}>前往下载新版</button>
                  <button class="ios-btn" onclick={handleCopyUpdateUrl}>
                    {updateCopied ? "已复制链接" : "复制下载链接"}
                  </button>
                {:else}
                  <button class="ios-btn accent-btn" onclick={handleDownloadUpdate}>下载新版本</button>
                  <button class="ios-btn" onclick={handleCheckUpdates}>重新检查</button>
                {/if}
              {:else}
                <button class="ios-btn" onclick={handleCheckUpdates}>检查更新</button>
              {/if}
            </div>
          </div>

          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">启动时自动检查更新</span>
              <span class="row-desc">打开软件后自动检测是否有新版本可用</span>
            </div>
            <span class="ios-switch">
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
            <div class={["ios-seg", isIos && "seg-2"]}>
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
        <p class="group-footer">
          {#if isIos}
            智能模式优先读取系统音乐播放进度，其余播放场景自动通过麦克风实时识曲。
          {:else if isAndroid}
            智能模式优先读取本机播放器媒体信息，无媒体信息时通过系统内录或麦克风持续识曲。
          {:else}
            智能模式优先直连支持媒体控制的播放器，无媒体标签时自动切入系统内录声纹识别。
          {/if}
        </p>
      </section>

      <section class="group">
        <div class="group-title">识曲与切换</div>
        <div class="group-card">
          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">网易云识曲</span>
              <span class="row-desc">开启后会向网易云音乐发送音频指纹，帮助识别更多歌曲</span>
            </div>
            <span class="ios-switch">
              <input
                type="checkbox"
                checked={ui.settings.neteaseRecognitionEnabled ?? false}
                onchange={(e) =>
                  invoke("set_netease_recognition", { enabled: e.currentTarget.checked })}
              />
              <span class="switch-track"></span>
            </span>
          </label>
          <label class="switch-row">
            <div class="row-copy">
              <span class="row-title">换歌前保持当前歌词</span>
              <span class="row-desc">暂停或播完时冻结进度并保留画面，识别到下一首后自动切换</span>
            </div>
            <span class="ios-switch">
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
              <span class={["metric-value", ui.manualOffsetMs !== 0 && "accent"]}>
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

      <section class="group">
        <div class="group-title">运行日志</div>
        <div class="group-card">
          <div class="group-row stack">
            <div class="row-copy">
              <span class="row-title">导出运行状态与日志</span>
              <span class="row-desc">
                复制当前运行状态与本机保留的日志，包含识别过的歌曲和音频输入信息
              </span>
            </div>
            {#if diagMessage}
              <p class="hint">{diagMessage}</p>
            {/if}
            <div class="update-actions">
              <button
                class="ios-btn accent-btn"
                disabled={diagBusy}
                onclick={() => handleDiagnosticReport()}
              >
                {diagBusy ? "正在整理…" : "复制日志"}
              </button>
              {#if isIos}
                <button class="ios-btn" disabled={diagBusy} onclick={() => handleDiagnosticReport(true)}>导出日志</button>
              {:else if !isMobile}
                <button class="ios-btn" onclick={handleOpenLogFolder}>打开日志目录</button>
              {/if}
            </div>
          </div>
        </div>
        <p class="group-footer">
          开启局域网共享后，同一无线网络下也可在电脑端获取本机运行日志。
        </p>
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
            <button class="ios-btn danger-soft" disabled={peerBusy} onclick={disconnectRemotePeer}>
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
            <div class="ios-seg seg-2">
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
            <span class="ios-switch">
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
                <button class="ios-btn" onclick={copyActiveShareUrl}>
                  {companionCopied ? "已复制链接" : "复制共享链接"}
                </button>
                <button class="ios-btn" disabled={companionBusy} onclick={refreshActiveCode}>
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
                <button class="ios-btn" onclick={copyActiveShareUrl}>
                  {companionCopied ? "已复制链接" : "复制共享链接"}
                </button>
                <button class="ios-btn" disabled={companionBusy} onclick={refreshActiveCode}>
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
                  class="ios-btn compact-btn accent-btn"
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
                        class="ios-btn compact-btn accent-btn"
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
                  ? "轻点悬浮窗展开或收起快捷工具栏，点右上角箭头返回应用，拖向左右边缘贴边收起"
                  : "切到桌面或其他应用时以宽幅画中画持续显示当前歌词，切回应用自动同步开关状态"}
              </span>
            </div>
            <span class="ios-switch">
              <input
                type="checkbox"
                checked={!!ui.settings.mobileOverlayEnabled}
                onchange={(e) => toggleMobileOverlay(e.currentTarget.checked)}
              />
              <span class="switch-track"></span>
            </span>
          </label>

          {#if isIos}
            <label class="switch-row">
              <div class="row-copy">
                <span class="row-title">
                  灵动岛与锁屏实时歌词
                  {#if ui?.mobilePermissions?.liveActivity === "granted"}
                    <span class="rec-badge">可用</span>
                  {/if}
                </span>
                <span class="row-desc">
                  左侧显示封面，右侧滚动歌词，展开或锁屏时显示译文
                </span>
              </div>
              <span class="ios-switch">
                <input
                  type="checkbox"
                  disabled={liveActivityBusy}
                  checked={!!ui.settings.liveActivityEnabled}
                  onchange={(e) => toggleLiveActivity(e.currentTarget.checked)}
                />
                <span class="switch-track"></span>
              </span>
            </label>
            {#if ui.settings.liveActivityEnabled}
              <div class="group-row">
                <button class="text-btn" disabled={liveActivityBusy} onclick={() => toggleLiveActivity(true, true)}>
                  重新显示灵动岛歌词
                </button>
              </div>
            {/if}
          {/if}

          {#if isAndroid}
            <label class="switch-row">
              <div class="row-copy">
                <span class="row-title">悬浮窗触摸穿透</span>
                <span class="row-desc">锁定后点击悬浮窗穿透到底层应用，下拉通知栏点「解除穿透」可一键恢复</span>
              </div>
              <span class="ios-switch">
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
        {#if isIos}
          <p class="group-footer">
            灵动岛实时歌词需 iOS 16.2 及以上系统，且在系统设置中允许实时活动；侧载安装时请勾选保留扩展组件。
          </p>
        {/if}
      </section>

      {#if mobileNotice}
        <p class="err-note pad-side">{mobileNotice}</p>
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
        <p class="group-footer">
          {shortcutMessage || "点击右侧键位后按下组合键（需包含 Ctrl、Alt 或 Shift）即可生效。"}
        </p>
      </section>
    {/if}

    <div class="body-footer">
      <button class="ver-btn" onclick={jumpToUpdateSection} title="查看软件更新">
        {#if hasUpdateAvailable}<i class="ver-dot"></i>{/if}
        <span>OKayLyric {ui?.appVersion ?? "0.4.10"} · GPL-3.0</span>
      </button>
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
    background: var(--sheet-bg);
    backdrop-filter: blur(32px) saturate(1.45);
    -webkit-backdrop-filter: blur(32px) saturate(1.45);
    border-radius: inherit;
    color: var(--ink);
    overflow: hidden;
  }

  .sheet.light {
    --ink: #16141d;
    --ink-2: rgba(22, 20, 29, 0.6);
    --ink-3: rgba(22, 20, 29, 0.34);
    --sheet-bg: rgba(242, 242, 247, 0.96);
    --sheet-bar: rgba(248, 247, 252, 0.86);
    --sheet-card: rgba(255, 255, 255, 0.94);
    --sheet-card-hover: rgba(22, 20, 29, 0.045);
    --sheet-input: rgba(118, 118, 128, 0.12);
    --ios-sep: rgba(60, 60, 67, 0.22);
    --ios-seg-track: rgba(118, 118, 128, 0.13);
    --ios-seg-thumb: #ffffff;
    --ios-switch-off: rgba(120, 120, 128, 0.2);
    --ios-grabber: rgba(60, 60, 67, 0.28);
    color: #16141d;
  }

  .sheet-ambient {
    position: absolute;
    inset: 0;
    pointer-events: none;
    background:
      radial-gradient(ellipse 84% 38% at 18% -6%, color-mix(in srgb, var(--c1) 18%, transparent), transparent 66%),
      radial-gradient(ellipse 70% 34% at 90% 2%, color-mix(in srgb, var(--c2) 16%, transparent), transparent 64%);
  }

  .sheet.light .sheet-ambient {
    opacity: 0.22;
  }

  /* 顶部 iOS 毛玻璃导航容器 */
  .nav-shell {
    position: relative;
    z-index: 3;
    flex: none;
    padding: 8px 16px 11px;
    background: var(--sheet-bar);
    backdrop-filter: blur(24px) saturate(1.5);
    -webkit-backdrop-filter: blur(24px) saturate(1.5);
    border-bottom: 0.5px solid var(--ios-sep);
  }

  .sheet.mobile-sheet .nav-shell {
    padding-top: calc(10px + env(safe-area-inset-top));
  }

  .grabber {
    width: 36px;
    height: 4.5px;
    margin: 0 auto 8px;
    border-radius: 999px;
    background: var(--ios-grabber);
  }

  .sheet-head {
    display: grid;
    grid-template-columns: 1fr auto 1fr;
    align-items: center;
    min-height: 30px;
  }

  .nav-side {
    display: flex;
    align-items: center;
  }

  .nav-side.right {
    justify-content: flex-end;
  }

  h2 {
    margin: 0;
    font-size: 16.5px;
    font-weight: 600;
    letter-spacing: -0.015em;
    text-align: center;
    color: var(--ink);
  }

  .nav-text-btn {
    border: 0;
    background: transparent;
    padding: 6px 4px;
    min-height: 32px;
    font-size: 15px;
    font-weight: 400;
    color: var(--accent);
    cursor: pointer;
    transition: opacity 0.16s var(--spring-snappy);
  }

  .sheet.mobile-sheet .nav-text-btn {
    min-height: 44px;
    min-width: 44px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 16px;
  }

  .nav-text-btn.done {
    font-weight: 600;
  }

  .nav-text-btn.muted {
    font-size: 13.5px;
    color: var(--ink-2);
  }

  .nav-text-btn:active {
    opacity: 0.45;
  }

  /* 经典 iOS 17/18 分段控件（顶部分组标签 + 选项分段通用） */
  .ios-seg-tabs,
  .ios-seg {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    padding: 2px;
    border-radius: 9px;
    background: var(--ios-seg-track);
    gap: 2px;
  }

  .ios-seg-tabs {
    margin-top: 10px;
  }

  .ios-seg {
    grid-template-columns: repeat(3, 1fr);
  }

  .ios-seg.seg-2 {
    grid-template-columns: repeat(2, 1fr);
  }

  .ios-seg-tabs button,
  .ios-seg button {
    border: 0;
    border-radius: 7px;
    min-height: 30px;
    padding: 5px 6px;
    font-size: 13px;
    font-weight: 500;
    background: transparent;
    color: var(--ink-2);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
    cursor: pointer;
    transition:
      background 0.24s var(--spring-snappy),
      color 0.2s ease,
      box-shadow 0.24s var(--spring-snappy),
      transform 0.18s var(--spring-snappy);
  }

  .sheet.mobile-sheet .ios-seg-tabs button,
  .sheet.mobile-sheet .ios-seg button {
    min-height: 34px;
    font-size: 13.5px;
  }

  .ios-seg-tabs button:active,
  .ios-seg button:active {
    transform: scale(0.97);
  }

  .ios-seg-tabs button.active,
  .ios-seg button.on {
    background: var(--ios-seg-thumb);
    color: var(--ink);
    font-weight: 600;
    box-shadow:
      0 2px 6px rgba(0, 0, 0, 0.14),
      0 0.5px 1px rgba(0, 0, 0, 0.08);
  }

  .sheet:not(.light) .ios-seg-tabs button.active,
  .sheet:not(.light) .ios-seg button.on {
    box-shadow:
      0 2px 8px rgba(0, 0, 0, 0.34),
      inset 0 0.5px 0 rgba(255, 255, 255, 0.12);
  }

  /* 滚动内容区 */
  .body {
    position: relative;
    z-index: 1;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    -webkit-overflow-scrolling: touch;
    padding: 14px 16px calc(18px + env(safe-area-inset-bottom));
    display: flex;
    flex-direction: column;
    gap: 18px;
  }

  /* 顶部实时歌词预览卡（连续圆角） */
  .preview-card {
    flex: none;
    position: relative;
    overflow: hidden;
    border-radius: 16px;
    padding: 14px 16px;
    background: linear-gradient(135deg, rgba(28, 16, 36, 0.94), rgba(18, 13, 28, 0.96));
    box-shadow: 0 2px 12px rgba(0, 0, 0, 0.18);
  }

  .preview-card.preview-light {
    background: linear-gradient(135deg, rgba(255, 255, 255, 0.98), rgba(242, 240, 250, 0.98));
    color: #16141d;
    box-shadow: 0 1px 6px rgba(22, 20, 29, 0.06);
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
    opacity: 0.24;
  }

  .preview-inner {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .preview-prev {
    font-size: 12px;
    font-weight: 600;
    opacity: 0.38;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .preview-main {
    font-weight: 700;
    line-height: 1.26;
    letter-spacing: -0.015em;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .preview-trans {
    font-size: 12px;
    opacity: 0.68;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* 经典 iOS 17/18 Inset Grouped List 分组列表 */
  .group {
    flex: none;
    display: flex;
    flex-direction: column;
  }

  .group-head-row {
    padding: 0 14px 6px;
  }

  .group-title {
    padding: 0 14px 6px;
    font-size: 12.5px;
    font-weight: 500;
    color: var(--ink-2);
  }

  .group-head-row .group-title {
    padding: 0;
  }

  .group-footer {
    margin: 6px 14px 0;
    font-size: 12px;
    line-height: 1.45;
    color: var(--ink-2);
  }

  .group-card {
    border-radius: 12px;
    background: var(--sheet-card);
    overflow: hidden;
  }

  .sheet:not(.light) .group-card {
    box-shadow: inset 0 0.5px 0 rgba(255, 255, 255, 0.06);
  }

  .group-row,
  .switch-row,
  .perm-row,
  .sc-row {
    position: relative;
    padding: 11px 16px;
    min-height: 44px;
  }

  /* iOS 标志性缩进 0.5px 细分隔线（不撑满左右边缘） */
  .group-card > * + *::before {
    content: "";
    position: absolute;
    top: 0;
    left: 16px;
    right: 0;
    height: 0.5px;
    background: var(--ios-sep);
  }

  .group-row.stack {
    display: flex;
    flex-direction: column;
    gap: 9px;
  }

  .select-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }

  .inline-select {
    min-width: 128px;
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
    font-size: 14px;
    font-weight: 500;
    color: var(--ink);
  }

  .row-copy {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .row-title {
    font-size: 14px;
    font-weight: 500;
    color: var(--ink);
  }

  .row-desc {
    font-size: 12px;
    line-height: 1.4;
    color: var(--ink-2);
  }

  .metric-value {
    font-size: 13.5px;
    font-variant-numeric: tabular-nums;
    font-weight: 500;
    color: var(--ink-2);
    flex: none;
  }

  .metric-value.accent {
    color: var(--accent);
    font-weight: 600;
  }

  .mini-glyph {
    display: inline-flex;
    flex-direction: column;
    justify-content: center;
    gap: 2px;
    width: 11px;
    height: 11px;
    flex: none;
  }

  .mini-glyph i {
    display: block;
    height: 1.8px;
    border-radius: 2px;
    background: currentColor;
  }

  .mini-glyph.g-single i {
    width: 11px;
  }
  .mini-glyph.g-compact i:first-child {
    width: 11px;
  }
  .mini-glyph.g-compact i:last-child {
    width: 7px;
    opacity: 0.6;
  }
  .mini-glyph.g-multi i:nth-child(1) {
    width: 7px;
    opacity: 0.45;
  }
  .mini-glyph.g-multi i:nth-child(2) {
    width: 11px;
  }
  .mini-glyph.g-multi i:nth-child(3) {
    width: 8px;
    opacity: 0.45;
  }

  .swatch {
    width: 10px;
    height: 10px;
    border-radius: 50%;
    flex: none;
    border: 0.5px solid rgba(128, 128, 128, 0.35);
  }

  .swatch-ambient {
    background: linear-gradient(135deg, #e0566f, #52296e);
  }

  .swatch-frost {
    background: linear-gradient(135deg, #ffffff, #dcd8ea);
  }

  .swatch-minimal {
    background: linear-gradient(135deg, rgba(255, 255, 255, 0.45) 50%, rgba(20, 16, 28, 0.85) 50%);
  }

  /* iOS 风格选择器 */
  .select-wrap {
    position: relative;
  }

  select {
    width: 100%;
    appearance: none;
    -webkit-appearance: none;
    padding: 7px 26px 7px 10px;
    border-radius: 9px;
    border: 0;
    background: var(--sheet-input);
    color: var(--ink);
    font-size: 13.5px;
    cursor: pointer;
    transition: opacity 0.15s ease;
  }

  .inline-select select {
    background: transparent;
    color: var(--ink-2);
    text-align: right;
    text-align-last: right;
    padding: 4px 20px 4px 4px;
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
    right: 8px;
    top: 50%;
    transform: translateY(-50%);
    width: 11px;
    height: 11px;
    pointer-events: none;
    fill: none;
    stroke: var(--ink-3);
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .inline-select .select-arrow {
    right: 2px;
  }

  /* 经典 iOS 17/18 原生滑块（纯白圆形手柄 + 柔和阴影，无彩色描边环） */
  .ios-slider {
    -webkit-appearance: none;
    appearance: none;
    width: 100%;
    height: 4px;
    border-radius: 999px;
    background: linear-gradient(
      90deg,
      var(--accent) 0%,
      var(--accent) var(--pct, 50%),
      var(--ios-seg-track) var(--pct, 50%),
      var(--ios-seg-track) 100%
    );
    outline: none;
    cursor: pointer;
    margin: 6px 0 4px;
  }

  .ios-slider::-webkit-slider-thumb {
    -webkit-appearance: none;
    appearance: none;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    background: #ffffff;
    border: 0;
    box-shadow:
      0 2px 6px rgba(0, 0, 0, 0.22),
      0 0 0 0.5px rgba(0, 0, 0, 0.06);
    transition: transform 0.2s var(--spring-snappy);
  }

  .sheet.mobile-sheet .ios-slider::-webkit-slider-thumb {
    width: 26px;
    height: 26px;
  }

  .ios-slider::-webkit-slider-thumb:active {
    transform: scale(1.08);
  }

  .ios-slider::-moz-range-thumb {
    width: 22px;
    height: 22px;
    border-radius: 50%;
    background: #ffffff;
    border: 0;
    box-shadow:
      0 2px 6px rgba(0, 0, 0, 0.22),
      0 0 0 0.5px rgba(0, 0, 0, 0.06);
  }

  /* 经典原生 iOS UISwitch 开关 */
  .switch-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
    cursor: pointer;
    transition: background 0.15s ease;
  }

  .switch-row:active {
    background: var(--sheet-card-hover);
  }

  .ios-switch {
    position: relative;
    display: inline-flex;
    align-items: center;
    flex: none;
  }

  .ios-switch input {
    position: absolute;
    opacity: 0;
    width: 46px;
    height: 28px;
    margin: 0;
    cursor: pointer;
  }

  .switch-track {
    width: 44px;
    height: 26px;
    border-radius: 999px;
    background: var(--ios-switch-off);
    position: relative;
    transition: background 0.26s var(--spring-snappy);
  }

  .switch-track::after {
    content: "";
    position: absolute;
    top: 2px;
    left: 2px;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    background: #ffffff;
    box-shadow:
      0 2px 5px rgba(0, 0, 0, 0.22),
      0 0.5px 1px rgba(0, 0, 0, 0.1);
    transition: transform 0.28s var(--spring-snappy);
  }

  .ios-switch input:checked + .switch-track {
    background: var(--accent);
  }

  .ios-switch input:checked + .switch-track::after {
    transform: translateX(18px);
  }

  .sheet.mobile-sheet .ios-switch input {
    width: 51px;
    height: 31px;
  }

  .sheet.mobile-sheet .switch-track {
    width: 51px;
    height: 31px;
  }

  .sheet.mobile-sheet .switch-track::after {
    width: 27px;
    height: 27px;
  }

  .sheet.mobile-sheet .ios-switch input:checked + .switch-track::after {
    transform: translateX(20px);
  }

  .ios-switch input:focus-visible + .switch-track {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .ios-switch input:disabled + .switch-track {
    opacity: 0.45;
  }

  /* 同步与状态卡片 */
  .sync-active-card {
    padding: 13px 16px;
    border-radius: 12px;
    background: var(--ios-green-soft);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .peer-active-name {
    font-size: 15px;
    font-weight: 600;
    color: var(--ink);
  }

  .pill-group {
    display: flex;
    align-items: center;
    gap: 5px;
  }

  .conn-pill {
    font-size: 11.5px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--ios-seg-track);
    color: var(--ink-2);
  }

  .conn-pill.ok {
    background: var(--ios-green-soft);
    color: var(--ios-green);
  }

  .sheet.light .conn-pill.ok {
    color: #1c943c;
  }

  .conn-pill.accent {
    background: var(--accent-soft);
    color: var(--accent);
  }

  .update-notes {
    padding: 9px 11px;
    border-radius: 10px;
    background: var(--sheet-input);
    font-size: 12px;
    line-height: 1.5;
    color: var(--ink-2);
    white-space: pre-wrap;
    max-height: 86px;
    overflow-y: auto;
  }

  .progress-track {
    width: 100%;
    height: 5px;
    border-radius: 999px;
    background: var(--ios-seg-track);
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
    gap: 8px;
  }

  .update-actions .ios-btn {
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
    padding: 9px 12px;
    border-radius: 10px;
    background: var(--sheet-input);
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
    font-variant-numeric: tabular-nums;
    color: var(--ink);
  }

  .qr-box {
    flex: none;
    padding: 6px;
    border-radius: 12px;
    background: #ffffff;
    box-shadow: 0 2px 10px rgba(0, 0, 0, 0.14);
  }

  .qr-box img {
    display: block;
    width: 102px;
    height: 102px;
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
    background: var(--ios-seg-track);
    color: var(--ink-2);
  }

  .rec-badge {
    background: var(--accent-soft);
    color: var(--accent);
  }

  .pin-connect-row {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .text-input {
    width: 100%;
    min-width: 0;
    flex: 1;
    padding: 9px 11px;
    border-radius: 10px;
    border: 0;
    background: var(--sheet-input);
    color: var(--ink);
    font-size: 13px;
    font-family: var(--font-mono);
    outline: none;
  }

  .text-input:focus {
    box-shadow: 0 0 0 2px var(--accent-border);
  }

  .text-input::placeholder {
    color: var(--ink-3);
    font-family: var(--font-default);
  }

  .url-box {
    font-size: 11.5px;
    font-family: var(--font-mono);
    color: var(--ink-2);
    padding: 8px 11px;
    border-radius: 9px;
    background: var(--sheet-input);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .qr-actions {
    display: grid;
    grid-template-columns: repeat(2, 1fr);
    gap: 8px;
  }

  .ios-btn {
    border: 0;
    border-radius: 10px;
    min-height: 36px;
    padding: 8px 12px;
    font-size: 13.5px;
    font-weight: 600;
    background: var(--sheet-input);
    color: var(--ink);
    cursor: pointer;
    transition: opacity 0.16s ease, transform 0.18s var(--spring-snappy);
  }

  .sheet.mobile-sheet .ios-btn {
    min-height: 44px;
    font-size: 14.5px;
  }

  .ios-btn:active:not(:disabled) {
    transform: scale(0.97);
    opacity: 0.72;
  }

  .ios-seg button:disabled,
  .ios-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .ios-btn.accent-btn {
    background: var(--accent);
    color: #ffffff;
  }

  .ios-btn.danger-soft {
    background: var(--ios-red-soft);
    color: var(--ios-red);
  }

  .compact-btn {
    flex: none;
    padding: 8px 16px;
  }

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
    border: 0;
    border-radius: 999px;
    min-height: 30px;
    padding: 5px 12px;
    font-size: 12.5px;
    font-weight: 600;
    background: var(--sheet-input);
    color: var(--ink);
    cursor: pointer;
    flex: none;
    transition: opacity 0.15s ease, transform 0.18s var(--spring-snappy);
  }

  .status-btn:active {
    transform: scale(0.96);
    opacity: 0.65;
  }

  .status-btn.granted {
    background: var(--ios-green-soft);
    color: var(--ios-green);
  }

  .sheet.light .status-btn.granted {
    color: #1c943c;
  }

  .status-btn.prompt {
    background: var(--accent);
    color: #ffffff;
  }

  .ok-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
  }

  .dev-note {
    font-size: 12.5px;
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
    border: 0;
    border-radius: 9px;
    min-height: 34px;
    padding: 6px 0;
    font-size: 12.5px;
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    font-weight: 600;
    background: var(--sheet-input);
    color: var(--ink);
    cursor: pointer;
    transition: transform 0.16s var(--spring-snappy), opacity 0.15s ease;
  }

  .sheet.mobile-sheet .offset-row button {
    min-height: 40px;
  }

  .offset-row button:active {
    transform: scale(0.95);
    opacity: 0.65;
  }

  .offset-row button.reset-btn {
    font-family: var(--font-default);
    color: var(--accent);
  }

  .hint {
    margin: 0;
    font-size: 12px;
    line-height: 1.48;
    color: var(--ink-2);
  }

  .err-note {
    margin: 0;
    font-size: 12.5px;
    line-height: 1.45;
    color: var(--ios-red);
  }

  .pad-side {
    padding: 0 14px;
  }

  .text-btn {
    border: 0;
    background: none;
    font-size: 13px;
    font-weight: 500;
    color: var(--accent);
    cursor: pointer;
    padding: 2px 0;
    transition: opacity 0.15s ease;
  }

  .text-btn:active {
    opacity: 0.5;
  }

  .sc-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .kbd-btn {
    border: 0;
    border-radius: 8px;
    min-height: 30px;
    padding: 5px 11px;
    font-size: 12px;
    font-family: var(--font-mono);
    font-weight: 600;
    background: var(--sheet-input);
    color: var(--ink);
    cursor: pointer;
    flex: none;
    transition: background 0.16s ease, color 0.16s ease, transform 0.16s var(--spring-snappy);
  }

  .kbd-btn:active {
    transform: scale(0.96);
  }

  .kbd-btn.recording {
    background: var(--accent);
    color: #ffffff;
  }

  .body-footer {
    flex: none;
    display: flex;
    justify-content: center;
    padding: 4px 0 8px;
  }

  .ver-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    border: 0;
    background: none;
    padding: 6px 10px;
    font-size: 12px;
    font-variant-numeric: tabular-nums;
    color: var(--ink-3);
    cursor: pointer;
    transition: opacity 0.15s ease;
  }

  .ver-btn:active {
    opacity: 0.55;
  }

  .ver-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent);
  }
</style>
