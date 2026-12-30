<script>
  import { onMount } from "svelte";
  import {
    invoke,
    onState,
    onOpenSettings,
    onOpenCompanion,
    onOpenHistory,
    onOpenUpdate,
    windowAction,
  } from "./lib/bridge.js";
  import Lyrics from "./Lyrics.svelte";
  import HistoryModal from "./HistoryModal.svelte";
  import SettingsModal from "./SettingsModal.svelte";

  let ui = $state(null);
  let clockBase = { pos: 0, t: 0, rate: 0 };
  let pos = $state(0);
  let hover = $state(
    typeof location !== "undefined" && new URLSearchParams(location.search).get("hover") === "1",
  );
  let hideTimer;
  let activeModal = $state(null); // null | "settings" | "history"
  let settingsInitialTab = $state("display");
  let settingsFocusUpdateSeq = $state(0);
  let dismissedUpdateVer = $state("");
  let quickStyleOpen = $state(false);
  let mainEl = $state(null);
  let bgEl = $state(null);
  let controlsEl = $state(null);
  let lastDiagAtByTag = {};
  let stateRevision = 0;
  let restoreFrame = 0;
  let restoreRequest = 0;

  function restoreLyrics(reason) {
    if (document.visibilityState === "hidden" || activeModal || restoreFrame) return;
    const start = performance.now();
    restoreFrame = requestAnimationFrame(() => {
      restoreFrame = 0;
      if (activeModal || document.visibilityState === "hidden") return;
      const request = ++restoreRequest;
      const prior = stateRevision;
      const mobile = ui?.platformKind === "ios" || ui?.platformKind === "android";
      if (mobile) window.dispatchEvent(new Event("okaylyric-follow"));
      // 实时推送可能比主动查询先到。迟到的查询不得覆盖已经更新的播放状态。
      invoke("get_ui_state").then((fresh) => {
        if (request !== restoreRequest || activeModal || document.visibilityState === "hidden") return;
        if (stateRevision === prior) applyUiState(fresh);
        if (mobile) {
          invoke("report_client_diag", {
            category: "lyrics",
            message: JSON.stringify({ reason, refreshMs: Math.round(performance.now() - start),
              paused: !!ui?.playbackPaused, position: Math.round(pos * 100) / 100 }),
          }).catch(() => {});
        }
      }).catch(() => {});
    });
  }

  function applyUiState(next) {
    if (!next) return;
    stateRevision++;
    ui = next;
    if (next.positionSecs != null) {
      if (next.platformKind === "ios" || next.platformKind === "android") pos = Math.max(0, next.positionSecs);
      clockBase = {
        pos: next.positionSecs,
        t: performance.now(),
        rate: next.rate ?? 0,
      };
    }
    const colors = next.palette?.colors;
    const root = document.documentElement.style;
    if (colors?.length >= 3) {
      root.setProperty("--c1", colors[0]);
      root.setProperty("--c2", colors[1]);
      root.setProperty("--c3", colors[2]);
    } else {
      root.setProperty("--c1", "#e0566f");
      root.setProperty("--c2", "#6a2f7a");
      root.setProperty("--c3", "#f0a35e");
    }
  }

  function reportClientLayoutDiag(tag) {
    try {
      const nowMs = performance.now();
      if (nowMs - (lastDiagAtByTag[tag] ?? -Infinity) < 220) {
        return;
      }
      lastDiagAtByTag[tag] = nowMs;
      const vv = window.visualViewport;
      const mRect = mainEl?.getBoundingClientRect();
      const bRect = bgEl?.getBoundingClientRect();
      const cRect = controlsEl?.getBoundingClientRect();
      const cs = mainEl ? getComputedStyle(mainEl) : null;
      const payload = {
        tag,
        dpr: Number((window.devicePixelRatio || 1).toFixed(2)),
        inner: `${window.innerWidth}x${window.innerHeight}`,
        client: `${document.documentElement.clientWidth}x${document.documentElement.clientHeight}`,
        screen: `${window.screen?.width ?? 0}x${window.screen?.height ?? 0}`,
        vv: vv ? `${Math.round(vv.width)}x${Math.round(vv.height)}@${Math.round(vv.offsetTop)}` : "none",
        main: mRect ? `${Math.round(mRect.left)},${Math.round(mRect.top)},${Math.round(mRect.width)}x${Math.round(mRect.height)}` : "none",
        bg: bRect ? `${Math.round(bRect.left)},${Math.round(bRect.top)},${Math.round(bRect.width)}x${Math.round(bRect.height)}` : "none",
        controls: cRect ? `${Math.round(cRect.left)},${Math.round(cRect.top)},${Math.round(cRect.width)}x${Math.round(cRect.height)}` : "none",
        padTop: cs?.paddingTop ?? "",
        padBottom: cs?.paddingBottom ?? "",
      };
      invoke("report_client_diag", {
        category: "layout",
        message: JSON.stringify(payload),
      }).catch(() => {});
    } catch {
      // 诊断采样异常不影响主界面渲染
    }
  }

  onMount(() => {
    let unState;
    let unSettings;
    let unCompanion;
    let unHistory;
    let unUpdate;

    onState((next) => {
      applyUiState(next);
    }).then((u) => (unState = u));

    onOpenSettings((tab) => openModal("settings", tab || "display", false)).then((u) => (unSettings = u));
    onOpenCompanion(() => openModal("settings", "companion", false)).then((u) => (unCompanion = u));
    onOpenHistory(() => openModal("history")).then((u) => (unHistory = u));
    onOpenUpdate(() => openModal("settings", "display", true)).then((u) => (unUpdate = u));

    let rafId;
    const frame = (now) => {
      pos = Math.max(0, clockBase.pos + (clockBase.rate * (now - clockBase.t)) / 1000);
      rafId = requestAnimationFrame(frame);
    };
    rafId = requestAnimationFrame(frame);

    const t1 = setTimeout(() => reportClientLayoutDiag("mount_150ms"), 150);
    const t2 = setTimeout(() => reportClientLayoutDiag("mount_800ms"), 800);

    const refreshOnVisible = () => {
      if (document.visibilityState === "hidden") {
        cancelAnimationFrame(restoreFrame);
        restoreFrame = 0;
        restoreRequest++;
        return;
      }
      restoreLyrics("visible");
      const p = ui?.platformKind;
      if (p === "android" || p === "ios") {
        invoke("get_mobile_permissions").catch(() => {});
        reportClientLayoutDiag("visible");
      }
    };
    const onResize = () => reportClientLayoutDiag("resize");
    document.addEventListener("visibilitychange", refreshOnVisible);
    window.addEventListener("focus", refreshOnVisible);
    window.addEventListener("pageshow", refreshOnVisible);
    window.addEventListener("resize", onResize);

    return () => {
      clearTimeout(t1);
      clearTimeout(t2);
      cancelAnimationFrame(rafId);
      document.removeEventListener("visibilitychange", refreshOnVisible);
      window.removeEventListener("focus", refreshOnVisible);
      window.removeEventListener("pageshow", refreshOnVisible);
      restoreRequest++;
      cancelAnimationFrame(restoreFrame);
      window.removeEventListener("resize", onResize);
      unState?.();
      unSettings?.();
      unCompanion?.();
      unHistory?.();
      unUpdate?.();
    };
  });

  const platformKind = $derived(ui?.platformKind ?? "windows");
  const isAndroid = $derived(platformKind === "android");
  const isIos = $derived(platformKind === "ios");
  const isMobile = $derived(isAndroid || isIos);
  const engineState = $derived(ui?.state ?? "idle");
  const settings = $derived(ui?.settings ?? {});
  const layout = $derived(settings.layout ?? "multi");
  const theme = $derived(settings.theme ?? "frost-light");
  const lines = $derived(ui?.lyrics?.synced ?? []);
  const hasSynced = $derived(lines.length > 0);
  const hasTrack = $derived(!!ui?.track && (engineState === "synced" || engineState === "resyncing"));
  const noSyncedLyrics = $derived(hasTrack && !hasSynced && !ui?.lyricsLoading);
  const isCompact = $derived(layout === "compact");
  const isSingle = $derived(layout === "single");
  const fontSize = $derived(settings.fontSize ?? 26);
  const opacity = $derived(settings.opacity ?? 0.88);
  const pureTransparent = $derived(!isMobile && opacity <= 0.01 && !activeModal);
  const alwaysOnTop = $derived(settings.alwaysOnTop ?? true);
  const showTranslation = $derived(settings.showTranslation ?? true);
  const clickThrough = $derived(!!settings.clickThrough);
  const mobileOverlayOn = $derived(!!settings.mobileOverlayEnabled);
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
  const isRemote = $derived(!!remoteSync.active);
  const shareActive = $derived(!!ui?.companion?.running || !!ui?.relay?.running || isRemote);
  const updateInfo = $derived(ui?.update ?? null);
  const hasPendingUpdate = $derived(
    updateInfo?.stage === "available" || updateInfo?.stage === "ready",
  );
  const showUpdateBanner = $derived(
    hasPendingUpdate &&
      layout === "multi" &&
      !activeModal &&
      dismissedUpdateVer !== (updateInfo?.release?.version ?? ""),
  );
  const micNeedsPermission = $derived(
    !isRemote &&
      isMobile &&
      ui?.mobilePermissions?.microphone &&
      ui.mobilePermissions.microphone !== "granted",
  );
  const androidMediaListenerRecommended = $derived(
    !isRemote &&
      isAndroid &&
      !micNeedsPermission &&
      (ui?.mode ?? "auto") === "auto" &&
      ui?.mobilePermissions?.mediaListener &&
      ui.mobilePermissions.mediaListener !== "granted",
  );

  const fontStack = $derived.by(() => {
    switch (settings.fontFamily) {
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

  const currentLineText = $derived.by(() => {
    if (!lines.length) return "";
    let lo = 0;
    let hi = lines.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (lines[mid].time <= pos) lo = mid + 1;
      else hi = mid;
    }
    const idx = lo - 1;
    return idx >= 0 ? lines[idx]?.text ?? "" : "";
  });

  const stateMeta = $derived.by(() => {
    if (isRemote && !remoteSync.connected) return { label: "连接中", cls: "recognizing" };
    if (ui?.monitoringPaused) return { label: "已暂停", cls: "idle" };
    switch (engineState) {
      case "listening":
        return { label: "监听中", cls: "listening" };
      case "recognizing":
        return { label: "识别中", cls: "recognizing" };
      case "synced":
        return ui?.playbackPaused
          ? { label: "已暂停", cls: "idle" }
          : { label: "已同步", cls: "synced" };
      case "resyncing":
        return { label: "纠偏中", cls: "resyncing" };
      default:
        return { label: "待机", cls: "idle" };
    }
  });

  const listeningStatus = $derived(
    !isRemote && !ui?.monitoringPaused && ["正在确认歌曲", "正在重新识别", "声音较弱"].includes(ui?.notice)
      ? ui.notice
      : ui?.track && engineState === "recognizing" && !isRemote && !ui?.monitoringPaused ? "正在识别" : ""
  );

  const modeLabel = $derived.by(() => {
    switch (ui?.mode) {
      case "system-loopback":
        return "内录";
      case "microphone":
        return "麦克风";
      default:
        return "智能";
    }
  });

  const layoutLabel = $derived.by(() => {
    if (layout === "single") return "单行";
    if (layout === "compact") return "双行";
    return "多行";
  });

  $effect(() => {
    if (typeof document === "undefined") return;
    if (isMobile) {
      const bg = theme === "frost-light" ? "#f4f3f8" : "#1c1020";
      document.documentElement.style.backgroundColor = bg;
      document.body.style.backgroundColor = bg;
    } else {
      document.documentElement.style.backgroundColor = "transparent";
      document.body.style.backgroundColor = "transparent";
    }
  });

  function openModal(kind, tab = "display", focusUpdate = false) {
    quickStyleOpen = false;
    if (kind === "settings") {
      settingsInitialTab = tab;
      if (focusUpdate) {
        settingsFocusUpdateSeq += 1;
      }
    }
    restoreRequest++;
    activeModal = kind;
    invoke("set_modal_expanded", { expanded: true });
  }

  function closeModal() {
    const previous = activeModal;
    activeModal = null;
    if (isMobile) restoreLyrics(previous);
    invoke("set_modal_expanded", { expanded: false });
  }

  function wakeHover() {
    if (clickThrough && !isMobile) return;
    hover = true;
    clearTimeout(hideTimer);
    hideTimer = setTimeout(() => {
      if (!activeModal && !quickStyleOpen) hover = false;
    }, isMobile ? 4200 : 2400);
  }

  function onMouseLeave() {
    if (isMobile) return;
    if (!activeModal && !quickStyleOpen) {
      hover = false;
    }
  }

  function onStageClick(e) {
    if (!isMobile || activeModal) return;
    if (e.target.closest("button, input, select, .quick-pop")) return;
    if (hover && !quickStyleOpen) {
      hover = false;
    } else {
      wakeHover();
    }
  }

  function cycleMode() {
    const order = isIos ? ["auto", "microphone"] : ["auto", "system-loopback", "microphone"];
    const idx = order.indexOf(ui?.mode ?? "auto");
    const next = order[(idx + 1) % order.length];
    invoke("set_capture_mode", { mode: next });
  }

  function cycleLayout() {
    const order = ["multi", "compact", "single"];
    const idx = order.indexOf(layout);
    invoke("set_layout", { layout: order[(idx + 1) % order.length] });
  }

  async function toggleMobileOverlay() {
    if (isAndroid && !mobileOverlayOn && ui?.mobilePermissions?.overlay !== "granted") {
      await invoke("request_mobile_permission", { kind: "overlay" });
      return;
    }
    try {
      await invoke("set_mobile_overlay", { enabled: !mobileOverlayOn });
    } catch {
      openModal("settings", "mobile");
    }
  }

  function adjustOffset(deltaMs) {
    invoke("adjust_offset", { deltaMs });
  }

  function fmtOffset(ms) {
    if (!ms) return "0.0s";
    return `${ms > 0 ? "+" : "−"}${(Math.abs(ms) / 1000).toFixed(1)}s`;
  }

  function onQuickFontChange(e) {
    invoke("set_appearance", {
      fontFamily: settings.fontFamily ?? "default",
      fontSize: Number(e.currentTarget.value),
      opacity: Number(opacity),
    });
  }

  function onQuickOpacityChange(e) {
    invoke("set_appearance", {
      fontFamily: settings.fontFamily ?? "default",
      fontSize: Number(fontSize),
      opacity: Number(e.currentTarget.value),
    });
  }

  function onWindowKeydown(e) {
    if (activeModal) return;
    if (e.code === "BracketLeft" || e.key === "[" || e.key === "{") {
      adjustOffset(e.shiftKey ? -500 : -100);
    }
    if (e.code === "BracketRight" || e.key === "]" || e.key === "}") {
      adjustOffset(e.shiftKey ? 500 : 100);
    }
    if ((e.key === "r" || e.key === "R") && !e.ctrlKey && !e.altKey && !e.metaKey) {
      invoke("retry_recognition");
    }
  }

  function onMainMousedown(e) {
    if (isMobile || e.button !== 0 || activeModal) return;
    if (e.target.closest("button, input, select, .quick-pop")) return;
    windowAction("drag");
  }
</script>

<svelte:window onkeydown={onWindowKeydown} />

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<!-- svelte-ignore a11y_click_events_have_key_events -->
<main
  bind:this={mainEl}
  class={[
    theme === "ambient" && "theme-ambient",
    theme === "frost-light" && "theme-frost",
    theme === "minimal" && "theme-minimal",
    layout === "multi" && "layout-multi",
    isCompact && "layout-compact",
    isSingle && "layout-single",
    isMobile && "mobile",
    pureTransparent && "pure-transparent",
    (hover || !!activeModal || quickStyleOpen) && (!clickThrough || isMobile) && "awake",
    (ui?.playbackPaused || ui?.monitoringPaused) && "still",
  ]}
  style="--bg-alpha:{opacity}; font-family:{fontStack}"
  onmousemove={isMobile ? undefined : wakeHover}
  onmouseleave={onMouseLeave}
  onmousedown={onMainMousedown}
  onclick={onStageClick}
>
  <!-- 封面三主色慢漂移流光底 -->
  <div class="bg-layer" bind:this={bgEl} aria-hidden="true">
    <div class="glow"><i></i><i></i><i></i></div>
    <div class="veil"></div>
  </div>

  <!-- 顶部极简曲目栏与状态呼吸点 -->
  <header class={["topbar", !!activeModal && "behind-modal"]} data-tauri-drag-region>
    <div class="track-pill" data-tauri-drag-region>
      <span class="status-dot {stateMeta.cls}" title={stateMeta.label}></span>
      {#if ui?.track}
        {#if ui.track.coverUrl}
          <img class="mini-cover" src={ui.track.coverUrl} alt="" />
        {/if}
        <span class="track-name" data-tauri-drag-region>
          {ui.track.title}{ui.track.artist ? ` - ${ui.track.artist}` : ""}
        </span>
      {:else}
        <span class="track-name muted" data-tauri-drag-region>{stateMeta.label}</span>
      {/if}
      {#if listeningStatus}
        <span role="status" class="remote-tag">{listeningStatus}</span>
      {/if}
      {#if isRemote}
        <span class="remote-tag" title={`正在同步「${remoteSync.peerName || "远程设备"}」的实时歌词`}>
          同步自 {remoteSync.peerName || "远程设备"}
        </span>
      {/if}
    </div>

    {#if !isMobile}
      <div class="caption">
        <button
          class={["pin-btn", alwaysOnTop && "pinned"]}
          onclick={() => invoke("set_always_on_top", { pinned: !alwaysOnTop })}
          aria-label={alwaysOnTop ? "取消始终置顶" : "始终置顶"}
          title={alwaysOnTop ? "已始终置顶（点击取消）" : "始终置顶"}
        >
          <svg viewBox="0 0 14 14">
            <path d="M4.6 2.3h4.8l-.6 3.1 1.7 1.7v1.1H3.5V7.1l1.7-1.7-.6-3.1Z" />
            <path d="M7 8.2v3.6" />
          </svg>
        </button>
        <button onclick={() => windowAction("minimize")} aria-label="最小化" title="最小化">
          <svg viewBox="0 0 10 10"><path d="M1.5 5h7" /></svg>
        </button>
        <button onclick={() => windowAction("close")} aria-label="隐藏到托盘" title="隐藏到托盘">
          <svg viewBox="0 0 10 10"><path d="M2 2l6 6M8 2l-6 6" /></svg>
        </button>
      </div>
    {/if}
  </header>

  <!-- 核心歌词舞台 -->
  <section class={["stage", !!activeModal && "behind-modal"]}>
    {#if hasTrack && hasSynced}
      <Lyrics
        {lines}
        {pos}
        {layout}
        {fontSize}
        {showTranslation}
        {theme}
        transparent={pureTransparent}
        mobile={isMobile}
        level={isMobile && !ui.playbackPaused ? ui.level : 0}
        songKey={JSON.stringify([ui.track.artist, ui.track.title, ui.track.providerTrackId])}
      />
    {:else if hasTrack && ui?.lyricsLoading}
      <div class="center">
        <div class="wave busy"><i></i><i></i><i></i><i></i><i></i></div>
        {#if layout === "multi"}
          <p class="sub">正在获取歌词…</p>
        {/if}
      </div>
    {:else if noSyncedLyrics}
      <!-- 识别到歌名但暂无同步歌词：柔和单行克制呈现 -->
      <div class="center nolyrics">
        <p class="soft-line">
          ♪ {ui.track.title}{ui.track.artist ? ` - ${ui.track.artist}` : ""}（暂无同步歌词）
        </p>
      </div>
    {:else}
      <div class="center">
        <div
          class={["wave", (engineState === "recognizing" || engineState === "listening") && "busy"]}
          style="--lvl:{Math.min(1, (ui?.level ?? 0) * 8)}"
        >
          <i></i><i></i><i></i><i></i><i></i>
        </div>
        <p class="lead">
          {#if isRemote && !remoteSync.connected}
            正在连接共享设备…
          {:else if ui?.monitoringPaused}
            {isRemote ? "对方已暂停监听" : "已暂停监听"}
          {:else if micNeedsPermission}
            需要麦克风权限
          {:else if engineState === "recognizing"}
            {isRemote ? "对方正在识别曲目…" : "正在识别曲目…"}
          {:else if engineState === "listening"}
            {isRemote ? "对方正在监听音频…" : "正在监听音频…"}
          {:else}
            {isRemote ? "等待对方播放音乐" : "等待播放音乐"}
          {/if}
        </p>
        {#if layout === "multi"}
          <p class="sub">
            {#if isRemote}
              {remoteSync.error
                ? remoteSync.error
                : `正在同步「${remoteSync.peerName || "其他设备"}」的实时歌词，点击下方可随时断开并切回本机独立识曲`}
            {:else if ui?.monitoringPaused}
              {isMobile ? "轻触屏幕并点击下方按钮恢复持续监听" : "点击下方恢复监听或通过托盘菜单重新开启"}
            {:else if micNeedsPermission}
              授予麦克风权限后即可自动识别周围环境或扬声器播放的歌曲
            {:else if ui?.notFoundHint}
              暂未匹配到曲目，将在持续播放时自动再次识别
            {:else if isMobile}
              播放手机音乐或靠近声源，软件将自动识别并实时滚动歌词
            {:else if ui?.mode === "microphone"}
              正在监听环境音乐，播放外放歌曲即可自动同步
            {:else}
              播放电脑任意音乐或视频背景声，自动识别并滚动歌词
            {/if}
          </p>
          {#if micNeedsPermission}
            <button
              class="perm-cta"
              onclick={() => invoke("request_mobile_permission", { kind: "microphone" })}
            >
              授予麦克风权限
            </button>
          {:else if androidMediaListenerRecommended}
            <button
              class="perm-cta subtle"
              onclick={() => invoke("request_mobile_permission", { kind: "mediaListener" })}
            >
              开启本机播放器直连
            </button>
          {/if}
        {/if}
      </div>
    {/if}
  </section>

  <!-- 克制的非侵入状态/提示条（瞬时状态与告警优先于新版本提示） -->
  {#if ui?.toast || (ui?.notice && ui.notice !== listeningStatus)}
    <div class="toast">{ui.toast ?? ui.notice}</div>
  {:else if showUpdateBanner}
    <div class="update-banner">
      <span class="update-dot" aria-hidden="true"></span>
      <span class="update-text">
        {updateInfo.stage === "ready"
          ? `新版本 v${updateInfo.release?.version} 已就绪`
          : `发现新版本 v${updateInfo.release?.version}`}
      </span>
      <button
        class="update-cta"
        onclick={() => openModal("settings", "display", true)}
      >
        {updateInfo.stage === "ready" ? "立即更新" : "查看"}
      </button>
      <button
        class="update-close"
        onclick={() => (dismissedUpdateVer = updateInfo.release?.version ?? "")}
        aria-label="稍后提醒"
        title="稍后提醒"
      >
        <svg viewBox="0 0 10 10"><path d="M2 2l6 6M8 2l-6 6" /></svg>
      </button>
    </div>
  {/if}

  <!-- 字号与透明度快捷微调气泡 -->
  {#if quickStyleOpen && !activeModal}
    <div class="quick-pop">
      <div class="q-row">
        <span>字号</span>
        <input type="range" min="16" max="42" step="1" value={fontSize} oninput={onQuickFontChange} />
        <span class="q-val">{fontSize}</span>
      </div>
      {#if !isIos}
        <div class="q-row">
          <span>{isAndroid ? "悬浮透明" : "透明"}</span>
          <input
            type="range"
            min="0"
            max="1"
            step="0.05"
            value={opacity}
            oninput={onQuickOpacityChange}
          />
          <span class="q-val">{Math.round(opacity * 100)}%</span>
        </div>
      {/if}
    </div>
  {/if}

  <!-- 悬停 / 轻触控制条 -->
  <footer class={["controls", !!activeModal && "behind-modal"]} bind:this={controlsEl}>
    {#if isRemote}
      <button
        class="pill-btn on"
        onclick={() => invoke("disconnect_remote_peer")}
        title={`断开「${remoteSync.peerName || "其他设备"}」并恢复本机独立识曲`}
      >
        {isMobile ? "断开" : "断开同步"}
      </button>
    {:else}
      <button
        class="pill-btn"
        onclick={cycleMode}
        title={`切换音频源（当前：${modeLabel} · ${ui?.activeDeviceName || "默认设备"}）`}
      >
        {modeLabel}
      </button>
    {/if}

    {#if isMobile}
      <button
        class={["pill-btn", mobileOverlayOn && "on"]}
        onclick={toggleMobileOverlay}
        title={isAndroid
          ? (mobileOverlayOn ? "关闭系统悬浮歌词窗" : "开启系统悬浮歌词窗")
          : (mobileOverlayOn ? "退出画中画悬浮歌词" : "开启画中画悬浮歌词")}
      >
        {isAndroid ? "悬浮窗" : "画中画"}
      </button>
    {/if}

    <button
      class={["icon", ui?.monitoringPaused && "on"]}
      onclick={() => invoke("toggle_monitoring_paused")}
      aria-label={ui?.monitoringPaused ? "恢复监听" : "暂停监听"}
      title={ui?.monitoringPaused ? "恢复监听" : "暂停监听"}
    >
      {#if ui?.monitoringPaused}
        <svg viewBox="0 0 16 16"><path d="M5 3.5l8 4.5-8 4.5z" fill="currentColor" stroke="none" /></svg>
      {:else}
        <svg viewBox="0 0 16 16"><path d="M5.5 3.5v9M10.5 3.5v9" /></svg>
      {/if}
    </button>

    {#if hasTrack}
      <button
        class="icon"
        onclick={() => invoke("retry_recognition")}
        aria-label="重新识别"
        title="重新识别 (R)"
      >
        <svg viewBox="0 0 16 16">
          <path d="M13 8a5 5 0 1 1-1.5-3.6M13 2.2v2.6h-2.6" />
        </svg>
      </button>
    {/if}

    {#if hasSynced && !isSingle}
      <div class="nudge" title="时间偏移微调（点击数值归零）">
        <button onclick={() => adjustOffset(-100)} aria-label="延迟 0.1 秒">−</button>
        <button class="nudge-val" onclick={() => invoke("reset_offset")}>
          {fmtOffset(ui?.manualOffsetMs ?? 0)}
        </button>
        <button onclick={() => adjustOffset(100)} aria-label="提前 0.1 秒">+</button>
      </div>
    {/if}

    <button
      class={["icon", quickStyleOpen && "on"]}
      onclick={() => (quickStyleOpen = !quickStyleOpen)}
      aria-label="字号与透明度"
      title={isIos ? "调节字号" : "字号与透明度"}
    >
      <svg viewBox="0 0 16 16">
        <path d="M3 12L6.5 4h1L11 12M4.4 9.2h5.2M12.5 5v6M11 8h3" />
      </svg>
    </button>

    <button
      class="icon"
      onclick={cycleLayout}
      aria-label="切换显示布局"
      title={`切换单行 / 双行 / 多行（当前：${layoutLabel}）`}
    >
      <svg viewBox="0 0 16 16">
        <rect x="2.5" y="3" width="11" height="10" rx="2" />
        <path d="M5 7h6M5 9.8h4" />
      </svg>
    </button>

    {#if !isMobile}
      <button
        class={["icon", clickThrough && "on"]}
        onclick={() => invoke("set_click_through", { locked: !clickThrough })}
        aria-label="锁定鼠标穿透"
        title={`锁定鼠标穿透 (${settings.shortcuts?.toggleClickThrough ?? "Ctrl+Alt+K"} 解锁)`}
      >
        <svg viewBox="0 0 16 16">
          <rect x="3.5" y="7" width="9" height="6.5" rx="1.6" />
          <path d="M5.5 7V5.2a2.5 2.5 0 0 1 5 0V7" />
        </svg>
      </button>
    {/if}

    <button
      class={["icon", shareActive && "on"]}
      onclick={() => openModal("settings", "companion")}
      aria-label="设备共享"
      title="设备共享（双向同步）"
    >
      <svg viewBox="0 0 16 16">
        <path d="M2.5 5.5h8M8 3l2.5 2.5L8 8" />
        <path d="M13.5 10.5h-8M8 8l-2.5 2.5L8 13" />
      </svg>
    </button>

    <button
      class="icon"
      onclick={() => openModal("history")}
      aria-label="听歌历史"
      title="听歌历史"
    >
      <svg viewBox="0 0 16 16">
        <circle cx="8" cy="8" r="5.5" />
        <path d="M8 5v3.2l2.2 1.3" />
      </svg>
    </button>

    <button
      class="icon has-badge"
      onclick={() => openModal("settings", "display", false)}
      aria-label="偏好设置"
      title={hasPendingUpdate ? `偏好设置（有新版本 v${updateInfo.release?.version}）` : "偏好设置"}
    >
      <svg viewBox="0 0 16 16">
        <path d="M2.5 5h6.5M12 5h1.5M2.5 11h2M7.5 11h6" />
        <circle cx="10.5" cy="5" r="1.5" />
        <circle cx="6" cy="11" r="1.5" />
      </svg>
      {#if hasPendingUpdate}
        <span class="icon-dot" aria-hidden="true"></span>
      {/if}
    </button>
  </footer>

  {#if activeModal === "history"}
    <HistoryModal {currentLineText} onclose={closeModal} />
  {:else if activeModal === "settings" && ui}
    <SettingsModal
      {ui}
      initialTab={settingsInitialTab}
      focusUpdateSeq={settingsFocusUpdateSeq}
      onclose={closeModal}
    />
  {/if}
</main>

<style>
  main {
    position: relative;
    height: 100%;
    width: 100%;
    overflow: hidden;
    border-radius: 12px;
    display: flex;
    flex-direction: column;
  }

  main.mobile {
    position: fixed;
    inset: 0;
    width: 100vw;
    max-width: 100vw;
    height: 100%;
    min-height: 100vh;
    min-height: 100lvh;
    overflow-x: hidden;
    border-radius: 0;
    padding-top: env(safe-area-inset-top);
    padding-bottom: env(safe-area-inset-bottom);
  }

  /* 深色流光与纯净悬浮主题变量 */
  main.theme-ambient,
  main.theme-minimal {
    --ink: #ffffff;
    --ink-inv: #1b1322;
    --ink-2: rgba(235, 235, 245, 0.64);
    --ink-3: rgba(235, 235, 245, 0.36);
    --surface-control: rgba(16, 12, 22, 0.48);
    --surface-control-hover: rgba(255, 255, 255, 0.16);
    --surface-card: rgba(255, 255, 255, 0.08);
    --surface-card-active: rgba(255, 255, 255, 0.16);
    --border-subtle: rgba(255, 255, 255, 0.12);
    --accent: #e5637d;
    --accent-soft: rgba(229, 99, 125, 0.22);
    --accent-border: rgba(229, 99, 125, 0.45);
    --base: #1c1020;
    --sheet-bg: rgba(18, 13, 25, 0.92);
    --sheet-bar: rgba(24, 17, 33, 0.78);
    --sheet-card: rgba(34, 26, 44, 0.82);
    --sheet-card-hover: rgba(48, 38, 60, 0.9);
    --sheet-input: rgba(44, 34, 56, 0.72);
    --ios-sep: rgba(235, 235, 245, 0.14);
    --ios-seg-track: rgba(118, 118, 128, 0.26);
    --ios-seg-thumb: rgba(99, 94, 112, 0.78);
    --ios-switch-off: rgba(120, 120, 128, 0.36);
    --ios-green: #30d158;
    --ios-green-soft: rgba(48, 209, 88, 0.18);
    --ios-red: #ff453a;
    --ios-red-soft: rgba(255, 69, 58, 0.16);
    --ios-grabber: rgba(235, 235, 245, 0.3);
    --active-shadow: 0 0 24px rgba(255, 255, 255, 0.28);
    color-scheme: dark;
  }

  /* 浅色磨砂主题变量（默认） */
  main.theme-frost {
    --ink: #16141d;
    --ink-inv: #ffffff;
    --ink-2: rgba(22, 20, 29, 0.64);
    --ink-3: rgba(22, 20, 29, 0.34);
    --surface-control: rgba(255, 255, 255, 0.72);
    --surface-control-hover: rgba(22, 20, 29, 0.1);
    --surface-card: rgba(22, 20, 29, 0.06);
    --surface-card-active: rgba(22, 20, 29, 0.13);
    --border-subtle: rgba(22, 20, 29, 0.1);
    --sheet-bg: rgba(242, 242, 247, 0.94);
    --sheet-bar: rgba(248, 247, 252, 0.82);
    --sheet-card: rgba(255, 255, 255, 0.92);
    --sheet-card-hover: rgba(22, 20, 29, 0.05);
    --sheet-input: rgba(118, 118, 128, 0.12);
    --ios-sep: rgba(60, 60, 67, 0.22);
    --ios-seg-track: rgba(118, 118, 128, 0.14);
    --ios-seg-thumb: #ffffff;
    --ios-switch-off: rgba(120, 120, 128, 0.2);
    --ios-green: #34c759;
    --ios-green-soft: rgba(52, 199, 89, 0.15);
    --ios-red: #ff3b30;
    --ios-red-soft: rgba(255, 59, 48, 0.12);
    --ios-grabber: rgba(60, 60, 67, 0.28);
    --accent: #d94664;
    --accent-soft: rgba(217, 70, 100, 0.14);
    --accent-border: rgba(217, 70, 100, 0.36);
    --active-shadow: 0 0 18px rgba(255, 255, 255, 0.65);
    color-scheme: light;
  }

  main.theme-minimal {
    --active-shadow: 0 2px 14px rgba(0, 0, 0, 0.85);
  }

  .bg-layer {
    position: absolute;
    inset: 0;
    pointer-events: none;
    border-radius: inherit;
    overflow: hidden;
    opacity: var(--bg-alpha, 0.88);
    transition: opacity 0.28s ease;
  }

  main.mobile .bg-layer {
    position: fixed;
    inset: 0;
    width: 100vw;
    height: 100%;
    min-height: 100vh;
    min-height: 100lvh;
    opacity: 1;
  }

  main.pure-transparent .bg-layer {
    opacity: 0 !important;
  }

  main.pure-transparent.theme-frost {
    --ink: #ffffff;
    --ink-inv: #16141d;
    --ink-2: rgba(255, 255, 255, 0.84);
    --surface-control: rgba(16, 12, 22, 0.56);
    --surface-control-hover: rgba(255, 255, 255, 0.2);
  }

  main.theme-ambient .bg-layer {
    background: var(--base);
  }

  main.theme-frost .bg-layer {
    background: rgba(244, 243, 248, 0.92);
  }

  /* 极净悬浮主题：未悬停完全隐藏背景底板，悬停浮现轻柔暗底 */
  main.theme-minimal .bg-layer {
    background: rgba(18, 14, 24, 0.76);
    opacity: 0;
  }

  main.theme-minimal.awake .bg-layer {
    opacity: calc(var(--bg-alpha, 0.85) * 0.72);
  }

  .glow {
    position: absolute;
    inset: -30%;
    filter: blur(68px) saturate(1.25);
    opacity: 0.78;
  }

  main.theme-frost .glow {
    opacity: 0.24;
  }

  main.theme-minimal .glow {
    opacity: 0.35;
  }

  .glow i {
    position: absolute;
    width: 70%;
    height: 70%;
    border-radius: 50%;
    mix-blend-mode: screen;
    transition: background 2.4s ease;
  }

  .glow i:nth-child(1) {
    background: var(--c1);
    left: 0;
    top: 4%;
    animation: drift1 38s ease-in-out infinite alternate;
  }
  .glow i:nth-child(2) {
    background: var(--c2);
    right: 0;
    bottom: 0;
    animation: drift2 46s ease-in-out infinite alternate;
  }
  .glow i:nth-child(3) {
    background: var(--c3);
    left: 30%;
    top: 35%;
    width: 45%;
    height: 45%;
    opacity: 0.52;
    animation: drift3 52s ease-in-out infinite alternate;
  }

  .veil {
    position: absolute;
    inset: 0;
    background: linear-gradient(180deg, rgba(10, 4, 12, 0.22), rgba(10, 4, 12, 0.52));
  }

  main.theme-frost .veil {
    background: linear-gradient(180deg, rgba(255, 255, 255, 0.42), rgba(242, 240, 248, 0.65));
  }

  .still .glow i {
    animation-play-state: paused;
  }

  .behind-modal {
    visibility: hidden !important;
    pointer-events: none !important;
  }

  @keyframes drift1 {
    to {
      transform: translate(16%, 12%) scale(1.1);
    }
  }
  @keyframes drift2 {
    to {
      transform: translate(-15%, -10%) scale(0.92);
    }
  }
  @keyframes drift3 {
    to {
      transform: translate(-18%, 16%) scale(1.18);
    }
  }

  /* 默认极净态隐藏顶部栏与控制条，悬停或轻触显露 */
  .topbar {
    position: relative;
    z-index: 4;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 12px 14px 4px 18px;
    opacity: 0;
    transform: translateY(-4px);
    transition: opacity 0.22s ease, transform 0.22s ease;
    pointer-events: none;
  }

  main.mobile .topbar {
    opacity: 0.92;
    transform: none;
    pointer-events: auto;
    padding: 14px 18px 6px;
  }

  .awake .topbar {
    opacity: 1;
    transform: none;
    pointer-events: auto;
  }

  main:not(.mobile).layout-single .topbar {
    position: absolute;
    top: 4px;
    left: 10px;
    right: 10px;
    padding: 0;
  }

  .track-pill {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    max-width: 82%;
  }

  .status-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex: none;
    background: var(--ink-3);
  }

  .status-dot.synced {
    background: #4ade80;
    box-shadow: 0 0 8px rgba(74, 222, 128, 0.7);
  }
  .status-dot.listening {
    background: #38bdf8;
    animation: dotPulse 1.8s ease-in-out infinite;
  }
  .status-dot.recognizing {
    background: #fbbf24;
    animation: dotPulse 0.9s ease-in-out infinite;
  }
  .status-dot.resyncing {
    background: #a78bfa;
    animation: dotPulse 1.2s ease-in-out infinite;
  }

  @keyframes dotPulse {
    50% {
      opacity: 0.35;
      transform: scale(0.8);
    }
  }

  .mini-cover {
    width: 22px;
    height: 22px;
    border-radius: 5px;
    object-fit: cover;
    flex: none;
  }

  .track-name {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .track-name.muted {
    color: var(--ink-2);
    font-weight: 500;
  }

  .remote-tag {
    flex: none;
    font-size: 10.5px;
    font-weight: 600;
    padding: 2px 7px;
    border-radius: 999px;
    background: var(--surface-control);
    color: var(--ink-2);
    white-space: nowrap;
    backdrop-filter: blur(8px);
  }

  .caption {
    display: flex;
    gap: 2px;
    flex: none;
  }

  .caption button {
    width: 26px;
    height: 24px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    display: grid;
    place-items: center;
    cursor: pointer;
    color: var(--ink);
  }

  .caption button:hover {
    background: var(--surface-control-hover);
  }

  .caption svg {
    width: 9px;
    height: 9px;
    stroke: currentColor;
    stroke-width: 1.25;
    fill: none;
  }

  .caption button.pin-btn svg {
    width: 12px;
    height: 12px;
    stroke-linecap: round;
    stroke-linejoin: round;
    transition: transform 0.2s var(--spring-snappy), fill 0.18s ease;
  }

  .caption button.pin-btn.pinned {
    color: var(--accent);
    background: var(--accent-soft);
  }

  .caption button.pin-btn.pinned svg path:first-child {
    fill: currentColor;
  }

  .caption button.pin-btn:not(.pinned) svg {
    transform: rotate(35deg);
    opacity: 0.78;
  }

  .stage {
    position: relative;
    z-index: 2;
    flex: 1;
    min-height: 0;
  }

  .center {
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    justify-content: center;
    padding: 0 30px 36px;
    gap: 6px;
  }

  .layout-compact .center,
  .layout-single .center {
    padding: 0 24px;
    align-items: center;
    text-align: center;
    gap: 3px;
  }

  .center.nolyrics {
    align-items: center;
    text-align: center;
    padding: 0 24px;
  }

  .soft-line {
    margin: 0;
    font-size: 17px;
    font-weight: 600;
    color: var(--ink-2);
    line-height: 1.45;
  }

  .lead {
    margin: 8px 0 0;
    font-size: 22px;
    font-weight: 700;
    letter-spacing: -0.01em;
    color: var(--ink);
  }

  .layout-compact .lead,
  .layout-single .lead {
    margin: 0;
    font-size: 17px;
  }

  .sub {
    margin: 0;
    font-size: 13px;
    line-height: 1.45;
    color: var(--ink-2);
    max-width: 30ch;
  }

  .perm-cta {
    margin-top: 12px;
    border: 0;
    border-radius: 999px;
    padding: 10px 18px;
    background: var(--ink);
    color: var(--ink-inv);
    font-size: 13.5px;
    font-weight: 600;
    cursor: pointer;
  }

  .perm-cta.subtle {
    background: var(--surface-card);
    color: var(--ink);
    border: 1px solid var(--border-subtle);
    backdrop-filter: blur(10px);
  }

  .wave {
    display: flex;
    align-items: center;
    gap: 5px;
    height: 30px;
  }

  .layout-compact .wave,
  .layout-single .wave {
    display: none;
  }

  .wave i {
    width: 4.5px;
    border-radius: 3px;
    background: var(--ink);
    height: calc(7px + var(--lvl, 0) * 22px);
    opacity: 0.85;
    animation: breathe 2.6s ease-in-out infinite;
    transition: height 0.16s ease;
  }

  .wave i:nth-child(2) {
    animation-delay: 0.2s;
  }
  .wave i:nth-child(3) {
    animation-delay: 0.4s;
  }
  .wave i:nth-child(4) {
    animation-delay: 0.6s;
  }
  .wave i:nth-child(5) {
    animation-delay: 0.8s;
  }
  .wave.busy i {
    animation: pulse 0.9s ease-in-out infinite;
  }

  @keyframes breathe {
    50% {
      transform: scaleY(1.45);
      opacity: 0.55;
    }
  }
  @keyframes pulse {
    0%,
    100% {
      transform: scaleY(0.6);
    }
    50% {
      transform: scaleY(2.2);
    }
  }

  .toast {
    position: absolute;
    left: 50%;
    bottom: 52px;
    transform: translateX(-50%);
    z-index: 6;
    max-width: 90%;
    padding: 5px 12px;
    border-radius: 999px;
    background: var(--surface-control);
    color: var(--ink);
    font-size: 12px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    pointer-events: none;
    backdrop-filter: blur(10px);
  }

  main:not(.mobile).layout-single .toast {
    bottom: 6px;
  }

  .update-banner {
    position: absolute;
    left: 50%;
    bottom: 52px;
    transform: translateX(-50%);
    z-index: 7;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    max-width: calc(100% - 24px);
    padding: 6px 8px 6px 12px;
    border-radius: 999px;
    background: var(--sheet-bg);
    border: 1px solid var(--accent-border);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.28);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    color: var(--ink);
    font-size: 12px;
  }

  main.mobile .update-banner {
    bottom: calc(64px + env(safe-area-inset-bottom));
  }

  .update-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent);
    flex: none;
  }

  .update-text {
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .update-cta {
    border: 0;
    border-radius: 999px;
    padding: 3px 10px;
    background: var(--accent);
    color: #ffffff;
    font-size: 11.5px;
    font-weight: 600;
    cursor: pointer;
    flex: none;
  }

  .update-cta:hover {
    opacity: 0.92;
  }

  .update-close {
    width: 20px;
    height: 20px;
    border: 0;
    border-radius: 50%;
    background: transparent;
    color: var(--ink-2);
    display: grid;
    place-items: center;
    cursor: pointer;
    flex: none;
  }

  .update-close:hover {
    background: var(--surface-control-hover);
    color: var(--ink);
  }

  .update-close svg {
    width: 8px;
    height: 8px;
    stroke: currentColor;
    stroke-width: 1.5;
    fill: none;
  }

  .icon.has-badge {
    position: relative;
  }

  .icon-dot {
    position: absolute;
    top: 3px;
    right: 3px;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent);
    box-shadow: 0 0 0 1.5px var(--surface-control);
  }

  .quick-pop {
    position: absolute;
    right: 14px;
    bottom: 50px;
    z-index: 8;
    width: 204px;
    padding: 10px 12px;
    border-radius: 12px;
    background: var(--sheet-bg);
    border: 1px solid var(--border-subtle);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.32);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  main.mobile .quick-pop {
    bottom: calc(64px + env(safe-area-inset-bottom));
  }

  .q-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--ink-2);
  }

  .q-row input {
    flex: 1;
    accent-color: var(--accent);
    cursor: pointer;
  }

  .q-val {
    width: 32px;
    text-align: right;
    font-family: var(--font-mono);
    font-size: 11px;
  }

  .controls {
    position: absolute;
    z-index: 5;
    left: 10px;
    right: 10px;
    bottom: 10px;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: 4px;
    opacity: 0;
    transform: translateY(5px);
    transition: opacity 0.22s ease, transform 0.22s ease;
    pointer-events: none;
  }

  main.mobile .controls {
    bottom: calc(14px + env(safe-area-inset-bottom));
    left: 6px;
    right: 6px;
    justify-content: center;
    flex-wrap: nowrap;
    overflow-x: auto;
    scrollbar-width: none;
    gap: 3px;
  }

  main.mobile .controls::-webkit-scrollbar {
    display: none;
  }

  .awake .controls {
    opacity: 1;
    transform: none;
    pointer-events: auto;
  }

  .pill-btn {
    height: 26px;
    padding: 0 8px;
    border: 0;
    border-radius: 999px;
    background: var(--surface-control);
    color: var(--ink);
    font-size: 11.5px;
    font-weight: 600;
    cursor: pointer;
    backdrop-filter: blur(8px);
    white-space: nowrap;
    flex: none;
  }

  main.mobile .pill-btn {
    height: 27px;
    padding: 0 6px;
    font-size: 10.5px;
  }

  .pill-btn:hover {
    background: var(--surface-control-hover);
  }

  .pill-btn.on {
    background: var(--ink);
    color: var(--ink-inv);
  }

  .icon {
    width: 26px;
    height: 26px;
    border: 0;
    border-radius: 50%;
    background: var(--surface-control);
    color: var(--ink);
    display: grid;
    place-items: center;
    cursor: pointer;
    backdrop-filter: blur(8px);
    flex: none;
  }

  main.mobile .icon {
    width: 26px;
    height: 26px;
  }

  .icon:hover {
    background: var(--surface-control-hover);
  }

  .icon.on {
    background: var(--ink);
    color: var(--ink-inv);
  }

  .icon svg {
    width: 13.5px;
    height: 13.5px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.5;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .nudge {
    display: inline-flex;
    align-items: center;
    height: 26px;
    border-radius: 999px;
    background: var(--surface-control);
    backdrop-filter: blur(8px);
    font-size: 11px;
    font-family: var(--font-mono);
    flex: none;
  }

  main.mobile .nudge {
    height: 27px;
    font-size: 10.5px;
  }

  .nudge button {
    border: 0;
    background: none;
    height: 100%;
    padding: 0 6px;
    cursor: pointer;
    border-radius: 999px;
    color: var(--ink);
  }

  main.mobile .nudge button {
    padding: 0 4px;
  }

  .nudge button:hover {
    background: var(--surface-control-hover);
  }

  .nudge .nudge-val {
    min-width: 38px;
    padding: 0 3px;
    color: var(--ink-2);
  }

  main.mobile .nudge .nudge-val {
    min-width: 28px;
    padding: 0 2px;
  }
</style>
