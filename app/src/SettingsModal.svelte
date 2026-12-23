<script>
  import { untrack } from "svelte";
  import { invoke } from "./lib/bridge.js";

  let { ui, onclose } = $props();

  const initial = untrack(() => ui?.settings ?? {});
  let activeTab = $state("display");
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

  const playbackDevices = $derived(
    (ui?.devices ?? []).filter((d) => d.kind === "system-loopback"),
  );
  const micDevices = $derived((ui?.devices ?? []).filter((d) => d.kind === "microphone"));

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
</script>

<svelte:window onkeydown={handleKeyCapture} />

<div class="sheet" role="dialog" aria-modal="true" aria-labelledby="prefs-title">
  <div class="sheet-head" data-tauri-drag-region>
    <h2 id="prefs-title">偏好设置</h2>
    <button class="close-btn" onclick={onclose} aria-label="关闭">
      <svg viewBox="0 0 12 12"><path d="M2 2l8 8M10 2l-8 8" /></svg>
    </button>
  </div>

  <div class="tabs" role="tablist">
    <button class={activeTab === "display" ? "active" : ""} onclick={() => (activeTab = "display")}>
      外观与歌词
    </button>
    <button class={activeTab === "audio" ? "active" : ""} onclick={() => (activeTab = "audio")}>
      音频与偏移
    </button>
    <button class={activeTab === "shortcuts" ? "active" : ""} onclick={() => (activeTab = "shortcuts")}>
      快捷键
    </button>
  </div>

  <div class="body">
    {#if activeTab === "display"}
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

      <div class="field">
        <span class="label">窗口风格</span>
        <div class="seg">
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
          <button
            class={ui.settings.theme === "minimal" ? "on" : ""}
            onclick={() => invoke("set_theme", { theme: "minimal" })}
          >
            纯净悬浮
          </button>
        </div>
      </div>

      <div class="field">
        <label class="label" for="font-select">歌词字体</label>
        <select id="font-select" bind:value={fontFamily} onchange={applyAppearance}>
          <option value="default">系统默认（鸿蒙 / 微软雅黑）</option>
          <option value="harmony">鸿蒙黑体 (HarmonyOS Sans SC)</option>
          <option value="yahei">微软雅黑 (Microsoft YaHei)</option>
          <option value="noto">思源黑体 (Noto Sans SC)</option>
        </select>
      </div>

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

      <label class="toggle">
        <span>开机自动启动</span>
        <input
          type="checkbox"
          checked={ui.settings.launchAtStartup}
          onchange={(e) =>
            invoke("set_launch_at_startup", { enabled: e.currentTarget.checked })}
        />
      </label>
    {:else if activeTab === "audio"}
      <div class="field">
        <span class="label">音频输入模式</span>
        <div class="seg">
          <button
            class={ui.settings.audioMode === "auto" ? "on" : ""}
            onclick={() => invoke("set_capture_mode", { mode: "auto" })}
          >
            智能模式
          </button>
          <button
            class={ui.settings.audioMode === "system-loopback" ? "on" : ""}
            onclick={() => invoke("set_capture_mode", { mode: "system-loopback" })}
          >
            系统内录
          </button>
          <button
            class={ui.settings.audioMode === "microphone" ? "on" : ""}
            onclick={() => invoke("set_capture_mode", { mode: "microphone" })}
          >
            麦克风
          </button>
        </div>
        <p class="hint">
          智能模式优先直连支持媒体控制的播放器，无媒体标签时自动切入系统内录声纹识别。
        </p>
      </div>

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

  .tabs button {
    border: 0;
    border-radius: 8px;
    padding: 6px 0;
    font-size: 12.5px;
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
  }

  .seg {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 6px;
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

  .card {
    padding: 10px 12px;
    border-radius: 10px;
    background: var(--surface-card);
    display: flex;
    flex-direction: column;
    gap: 8px;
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
