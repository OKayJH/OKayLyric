<script>
  import { untrack } from "svelte";
  import { copyToClipboard, invoke } from "./lib/bridge.js";

  let { ui, initialTab = "display", onclose } = $props();

  const initial = untrack(() => ui?.settings ?? {});
  const initTab = untrack(() => initialTab);
  let activeTab = $state(initTab);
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
  let mobileNotice = $state("");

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

  async function refreshCompanionToken() {
    companionBusy = true;
    companionError = "";
    try {
      await invoke("refresh_companion_token");
    } catch (err) {
      companionError = String(err);
    } finally {
      companionBusy = false;
    }
  }

  async function copyCompanionUrl() {
    if (!ui?.companion?.url) return;
    if (await copyToClipboard(ui.companion.url)) {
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
    return "未授权";
  }
</script>

<svelte:window onkeydown={handleKeyCapture} />

<div class={["sheet", isMobile && "mobile-sheet"]} role="dialog" aria-modal="true" aria-labelledby="prefs-title">
  <div class="sheet-head" data-tauri-drag-region>
    <h2 id="prefs-title">偏好设置</h2>
    <button class="close-btn" onclick={onclose} aria-label="关闭">
      <svg viewBox="0 0 12 12"><path d="M2 2l8 8M10 2l-8 8" /></svg>
    </button>
  </div>

  <div class={["tabs", !isMobile && "tabs-4"]} role="tablist">
    <button class={activeTab === "display" ? "active" : ""} onclick={() => (activeTab = "display")}>
      外观与歌词
    </button>
    <button class={activeTab === "audio" ? "active" : ""} onclick={() => (activeTab = "audio")}>
      音频与偏移
    </button>
    {#if isMobile}
      <button class={activeTab === "mobile" ? "active" : ""} onclick={() => (activeTab = "mobile")}>
        权限与悬浮
      </button>
    {:else}
      <button
        class={activeTab === "companion" ? "active" : ""}
        onclick={() => (activeTab = "companion")}
      >
        手机副屏
      </button>
      <button
        class={activeTab === "shortcuts" ? "active" : ""}
        onclick={() => (activeTab = "shortcuts")}
      >
        快捷键
      </button>
    {/if}
  </div>

  <div class="body">
    {#if activeTab === "display"}
      {#if !isMobile}
        <div class="field">
          <span class="label">显示布局</span>
          <div class="seg">
            <button
              class={ui.settings.layout === "single" ? "on" : ""}
              onclick={() => invoke("set_layout", { layout: "single" })}
            >
              单行
            </button>
            <button
              class={ui.settings.layout === "compact" ? "on" : ""}
              onclick={() => invoke("set_layout", { layout: "compact" })}
            >
              双行
            </button>
            <button
              class={ui.settings.layout === "multi" ? "on" : ""}
              onclick={() => invoke("set_layout", { layout: "multi" })}
            >
              多行
            </button>
          </div>
        </div>
      {/if}

      <div class="field">
        <span class="label">界面风格</span>
        <div class={["seg", isMobile && "seg-2"]}>
          <button
            class={ui.settings.theme === "ambient" ? "on" : ""}
            onclick={() => invoke("set_theme", { theme: "ambient" })}
          >
            深色流光
          </button>
          <button
            class={ui.settings.theme === "frost-light" ? "on" : ""}
            onclick={() => invoke("set_theme", { theme: "frost-light" })}
          >
            浅色磨砂
          </button>
          {#if !isMobile}
            <button
              class={ui.settings.theme === "minimal" ? "on" : ""}
              onclick={() => invoke("set_theme", { theme: "minimal" })}
            >
              纯净悬浮
            </button>
          {/if}
        </div>
      </div>

      {#if !isMobile}
        <div class="field">
          <label class="label" for="font-select">歌词字体</label>
          <select id="font-select" bind:value={fontFamily} onchange={applyAppearance}>
            <option value="default">系统默认（鸿蒙 / 微软雅黑）</option>
            <option value="harmony">鸿蒙黑体 (HarmonyOS Sans SC)</option>
            <option value="yahei">微软雅黑 (Microsoft YaHei)</option>
            <option value="noto">思源黑体 (Noto Sans SC)</option>
          </select>
        </div>
      {/if}

      <div class="field">
        <div class="row-between">
          <label class="label" for="size-range">字号</label>
          <span class="val">{fontSize} px</span>
        </div>
        <input
          id="size-range"
          type="range"
          min="16"
          max="42"
          step="1"
          bind:value={fontSize}
          oninput={applyAppearance}
        />
      </div>

      {#if !isMobile}
        <div class="field">
          <div class="row-between">
            <label class="label" for="opacity-range">背景不透明度</label>
            <span class="val">{Math.round(opacity * 100)}%</span>
          </div>
          <input
            id="opacity-range"
            type="range"
            min="0.25"
            max="1"
            step="0.05"
            bind:value={opacity}
            oninput={applyAppearance}
          />
        </div>
      {/if}

      <label class="toggle">
        <span>显示双语翻译</span>
        <input
          type="checkbox"
          checked={ui.settings.showTranslation}
          onchange={(e) => toggleLyricsOption({ showTranslation: e.currentTarget.checked })}
        />
      </label>

      <label class="toggle">
        <span>启用中文歌词源补充</span>
        <input
          type="checkbox"
          checked={ui.settings.chineseLyricsEnabled}
          onchange={(e) => toggleLyricsOption({ chineseLyricsEnabled: e.currentTarget.checked })}
        />
      </label>

      {#if !isMobile}
        <label class="toggle">
          <span>开机自动启动</span>
          <input
            type="checkbox"
            checked={ui.settings.launchAtStartup}
            onchange={(e) =>
              invoke("set_launch_at_startup", { enabled: e.currentTarget.checked })}
          />
        </label>
      {/if}
    {:else if activeTab === "audio"}
      <div class="field">
        <span class="label">音频输入模式</span>
        <div class={["seg", isIos && "seg-2"]}>
          <button
            class={ui.settings.audioMode === "auto" ? "on" : ""}
            onclick={() => invoke("set_capture_mode", { mode: "auto" })}
          >
            智能模式
          </button>
          {#if !isIos}
            <button
              class={ui.settings.audioMode === "system-loopback" ? "on" : ""}
              onclick={() => invoke("set_capture_mode", { mode: "system-loopback" })}
            >
              系统内录
            </button>
          {/if}
          <button
            class={ui.settings.audioMode === "microphone" ? "on" : ""}
            onclick={() => invoke("set_capture_mode", { mode: "microphone" })}
          >
            麦克风
          </button>
        </div>
        <p class="hint">
          {#if isIos}
            智能模式优先读取系统音乐播放进度，其余播放场景自动通过麦克风进行实时识曲。
          {:else if isAndroid}
            智能模式优先读取本机播放器媒体信息，无媒体信息时通过麦克风或已授权的系统内录持续识曲。
          {:else}
            智能模式优先直连支持媒体控制的播放器，无媒体标签时自动切入系统内录声纹识别。
          {/if}
        </p>
      </div>

      {#if !isMobile}
        <div class="field">
          <div class="row-between">
            <label class="label" for="pb-select">播放设备（系统内录）</label>
            <button class="text-btn" onclick={() => invoke("refresh_audio_devices")}>刷新设备</button>
          </div>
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
        </div>

        <div class="field">
          <label class="label" for="mic-select">麦克风设备（环境监听）</label>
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
        </div>
      {/if}

      <div class="card">
        <div class="row-between">
          <span class="label">当前设备时间偏移</span>
          <span class="val">{fmtOffset(ui.manualOffsetMs)}</span>
        </div>
        <div class="dev-note">
          {ui.activeDeviceName || "默认音频设备"}{ui.isBluetooth ? "（蓝牙延迟已自动补偿）" : ""}
        </div>
        <div class="offset-row">
          <button onclick={() => invoke("adjust_offset", { deltaMs: -500 })}>-0.5s</button>
          <button onclick={() => invoke("adjust_offset", { deltaMs: -100 })}>-0.1s</button>
          <button onclick={() => invoke("reset_offset")}>归零</button>
          <button onclick={() => invoke("adjust_offset", { deltaMs: 100 })}>+0.1s</button>
          <button onclick={() => invoke("adjust_offset", { deltaMs: 500 })}>+0.5s</button>
        </div>
      </div>
    {:else if activeTab === "companion" && !isMobile}
      <label class="toggle">
        <span>开启局域网手机副屏</span>
        <input
          type="checkbox"
          disabled={companionBusy}
          checked={!!ui?.companion?.running}
          onchange={(e) => toggleCompanion(e.currentTarget.checked)}
        />
      </label>

      <p class="hint">
        手机与电脑处于同一局域网时，使用手机相机或浏览器扫描下方二维码即可全屏同步当前歌词，并支持远程暂停与时间偏移微调。
      </p>

      {#if companionError}
        <p class="err-note">{companionError}</p>
      {/if}

      {#if ui?.companion?.running}
        <div class="qr-card">
          <div class="row-between">
            <span class="label">扫码打开手机同步副屏</span>
            <span class="conn-pill">
              {ui.companion.clientCount > 0 ? `已连接 ${ui.companion.clientCount} 台` : "等待连接"}
            </span>
          </div>
          {#if qrDataUrl}
            <div class="qr-box">
              <img src={qrDataUrl} alt="手机扫码连接二维码" />
            </div>
          {/if}
          {#if (ui.companion.candidates ?? []).length > 1}
            <div class="field">
              <label class="label" for="lan-host-select">局域网网卡地址</label>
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
            </div>
          {/if}
          <div class="url-box" title={ui.companion.url}>{ui.companion.url}</div>
          <div class="qr-actions">
            <button class="action-btn" onclick={copyCompanionUrl}>
              {companionCopied ? "已复制链接" : "复制访问地址"}
            </button>
            <button class="action-btn" disabled={companionBusy} onclick={refreshCompanionToken}>
              刷新配对口令
            </button>
          </div>
        </div>
      {:else}
        <div class="card">
          <p class="hint">
            开启后将在局域网启动本地歌词同步服务并生成随机配对口令，仅持有当前二维码或链接的设备可查看与控制。
          </p>
        </div>
      {/if}
    {:else if activeTab === "mobile" && isMobile}
      <label class="toggle">
        <span>{isAndroid ? "开启系统悬浮歌词窗" : "开启画中画悬浮歌词"}</span>
        <input
          type="checkbox"
          checked={!!ui.settings.mobileOverlayEnabled}
          onchange={(e) => toggleMobileOverlay(e.currentTarget.checked)}
        />
      </label>

      {#if isAndroid}
        <label class="toggle">
          <span>悬浮歌词窗触摸穿透</span>
          <input
            type="checkbox"
            checked={!!ui.settings.clickThrough}
            onchange={(e) => invoke("set_click_through", { locked: e.currentTarget.checked })}
          />
        </label>
      {/if}

      {#if mobileNotice}
        <p class="err-note">{mobileNotice}</p>
      {/if}

      <div class="card">
        <div class="row-between">
          <span class="label">系统权限状态</span>
          <button class="text-btn" onclick={() => invoke("get_mobile_permissions")}>刷新状态</button>
        </div>

        <div class="perm-row">
          <div class="perm-info">
            <span class="perm-title">麦克风采集</span>
            <span class="perm-desc">识别环境与外放歌曲</span>
          </div>
          <button class="sc-btn" onclick={() => requestMobilePerm("microphone")}>
            {permLabel(ui?.mobilePermissions?.microphone)}
          </button>
        </div>

        {#if isAndroid}
          <div class="perm-row">
            <div class="perm-info">
              <span class="perm-title">悬浮窗显示</span>
              <span class="perm-desc">在其他应用上方持续显示当前歌词</span>
            </div>
            <button class="sc-btn" onclick={() => requestMobilePerm("overlay")}>
              {permLabel(ui?.mobilePermissions?.overlay)}
            </button>
          </div>

          <div class="perm-row">
            <div class="perm-info">
              <span class="perm-title">媒体会话读取</span>
              <span class="perm-desc">直连本机音乐播放器的曲目与进度</span>
            </div>
            <button class="sc-btn" onclick={() => requestMobilePerm("mediaListener")}>
              {permLabel(ui?.mobilePermissions?.mediaListener)}
            </button>
          </div>

          {#if ui?.mobilePermissions?.playbackCaptureSupported}
            <div class="perm-row">
              <div class="perm-info">
                <span class="perm-title">系统音频内录</span>
                <span class="perm-desc">捕获允许录制的媒体应用内部音频</span>
              </div>
              <button class="sc-btn" onclick={() => requestMobilePerm("playback")}>
                {ui.mobilePermissions.playbackCaptureGranted ? "已授权" : "去授权"}
              </button>
            </div>
          {/if}
        {:else if isIos}
          <div class="perm-row">
            <div class="perm-info">
              <span class="perm-title">音乐媒体库</span>
              <span class="perm-desc">读取系统音乐当前曲目与精准秒数</span>
            </div>
            <button class="sc-btn" onclick={() => requestMobilePerm("appleMusic")}>
              {permLabel(ui?.mobilePermissions?.appleMusic)}
            </button>
          </div>
        {/if}
      </div>
    {:else}
      <p class="hint">点击任意快捷键按钮后，按下组合键（需包含 Ctrl、Alt 或 Shift）即可生效。</p>
      {#each [
        ["toggleWindow", "显示 / 隐藏悬浮窗"],
        ["togglePause", "暂停 / 恢复持续监听"],
        ["toggleClickThrough", "锁定 / 解锁鼠标穿透"],
        ["offsetMinus", "时间偏移减 0.1 秒"],
        ["offsetPlus", "时间偏移加 0.1 秒"],
      ] as [field, title]}
        <div class="sc-row">
          <span>{title}</span>
          <button
            class={["sc-btn", recordingField === field && "recording"]}
            onclick={() => (recordingField = recordingField === field ? null : field)}
          >
            {recordingField === field ? "请按下组合键…" : shortcuts[field] || "未设置"}
          </button>
        </div>
      {/each}
      {#if shortcutMessage}
        <p class="hint">{shortcutMessage}</p>
      {/if}
    {/if}
  </div>

  <div class="sheet-foot">
    <span class="ver">OKayLyric {ui?.appVersion ?? "0.1.0"} · GPL-3.0</span>
    <div class="foot-actions">
      <button class="ghost" onclick={handleClearCache}>
        {cacheCleared ? "已清理缓存" : "清理歌词缓存"}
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
    padding: 18px 18px 14px;
    background: var(--sheet-bg);
    border-radius: inherit;
    color: var(--ink);
  }

  .sheet.mobile-sheet {
    padding-top: calc(18px + env(safe-area-inset-top));
    padding-bottom: calc(16px + env(safe-area-inset-bottom));
  }

  .sheet-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  h2 {
    margin: 0;
    font-size: 17px;
    font-weight: 700;
  }

  .close-btn {
    width: 28px;
    height: 28px;
    border: 0;
    border-radius: 50%;
    background: var(--surface-card);
    display: grid;
    place-items: center;
    cursor: pointer;
  }

  .close-btn:hover {
    background: var(--surface-card-active);
  }

  .close-btn svg {
    width: 11px;
    height: 11px;
    stroke: currentColor;
    stroke-width: 1.5;
    fill: none;
  }

  .tabs {
    margin-top: 12px;
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 4px;
    padding: 3px;
    border-radius: 10px;
    background: var(--surface-card);
  }

  .tabs.tabs-4 {
    grid-template-columns: repeat(4, 1fr);
  }

  .tabs button {
    border: 0;
    border-radius: 8px;
    padding: 6px 0;
    font-size: 12px;
    font-weight: 600;
    background: transparent;
    color: var(--ink-2);
    cursor: pointer;
    transition: background 0.15s, color 0.15s;
  }

  .tabs button.active {
    background: var(--surface-card-active);
    color: var(--ink);
  }

  .body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    margin-top: 12px;
    padding-right: 2px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .label {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--ink-2);
  }

  .val {
    font-size: 12px;
    font-family: var(--font-mono);
    color: var(--ink-2);
  }

  .row-between {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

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
    border-radius: 8px;
    padding: 7px 6px;
    font-size: 12.5px;
    background: var(--surface-card);
    cursor: pointer;
    transition: background 0.15s;
  }

  .seg button.on {
    background: var(--ink);
    color: var(--sheet-bg);
    font-weight: 600;
    border-color: transparent;
  }

  select {
    width: 100%;
    padding: 7px 10px;
    border-radius: 8px;
    border: 1px solid var(--border-subtle);
    background: var(--surface-card);
    color: var(--ink);
    font-size: 12.5px;
  }

  select option {
    background: #1f1928;
    color: #fff;
  }

  input[type="range"] {
    width: 100%;
    accent-color: #e0566f;
    cursor: pointer;
  }

  .toggle {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 10px;
    border-radius: 9px;
    background: var(--surface-card);
    font-size: 13px;
    cursor: pointer;
  }

  .toggle input {
    width: 16px;
    height: 16px;
    accent-color: #e0566f;
    cursor: pointer;
  }

  .card,
  .qr-card {
    padding: 9px 11px;
    border-radius: 10px;
    background: var(--surface-card);
    display: flex;
    flex-direction: column;
    gap: 7px;
  }

  .conn-pill {
    font-size: 11px;
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--surface-card-active);
    color: var(--ink);
  }

  .qr-box {
    align-self: center;
    padding: 6px;
    border-radius: 10px;
    background: #ffffff;
    box-shadow: 0 4px 14px rgba(0, 0, 0, 0.24);
  }

  .qr-box img {
    display: block;
    width: 132px;
    height: 132px;
  }

  .url-box {
    font-size: 11.5px;
    font-family: var(--font-mono);
    color: var(--ink-2);
    padding: 6px 8px;
    border-radius: 7px;
    background: var(--surface-card-active);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .qr-actions {
    display: grid;
    grid-template-columns: repeat(2, 1fr);
    gap: 6px;
  }

  .action-btn {
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
    padding: 7px 8px;
    font-size: 12px;
    font-weight: 600;
    background: var(--surface-card-active);
    color: var(--ink);
    cursor: pointer;
  }

  .action-btn:hover {
    opacity: 0.9;
  }

  .perm-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 6px 0;
    border-top: 1px solid var(--border-subtle);
  }

  .perm-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .perm-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--ink);
  }

  .perm-desc {
    font-size: 11.5px;
    color: var(--ink-2);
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
    gap: 4px;
  }

  .offset-row button {
    border: 0;
    border-radius: 7px;
    padding: 6px 0;
    font-size: 12px;
    font-family: var(--font-mono);
    background: var(--surface-card-active);
    cursor: pointer;
  }

  .offset-row button:hover {
    opacity: 0.9;
  }

  .hint {
    margin: 0;
    font-size: 12px;
    line-height: 1.45;
    color: var(--ink-2);
  }

  .err-note {
    margin: 0;
    font-size: 12px;
    line-height: 1.45;
    color: #fca5a5;
  }

  .text-btn {
    border: 0;
    background: none;
    font-size: 12px;
    color: var(--ink-2);
    text-decoration: underline;
    cursor: pointer;
    padding: 0;
  }

  .sc-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 10px;
    border-radius: 9px;
    background: var(--surface-card);
    font-size: 12.5px;
  }

  .sc-btn {
    border: 1px solid var(--border-subtle);
    border-radius: 7px;
    padding: 4px 10px;
    font-size: 12px;
    font-family: var(--font-mono);
    background: var(--surface-card-active);
    cursor: pointer;
    flex: none;
  }

  .sc-btn.recording {
    border-color: #e0566f;
    background: rgba(224, 86, 111, 0.28);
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

  .ver {
    font-size: 11.5px;
    color: var(--ink-3);
  }

  .foot-actions {
    display: flex;
    gap: 6px;
  }

  .ghost,
  .primary {
    border: 0;
    border-radius: 999px;
    padding: 6px 14px;
    font-size: 12.5px;
    font-weight: 600;
    cursor: pointer;
  }

  .ghost {
    background: var(--surface-card);
    color: var(--ink-2);
  }

  .ghost:hover {
    background: var(--surface-card-active);
    color: var(--ink);
  }

  .primary {
    background: var(--ink);
    color: var(--sheet-bg);
  }
</style>
