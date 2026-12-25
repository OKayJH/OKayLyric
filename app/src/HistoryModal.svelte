<script>
  import { onMount } from "svelte";
  import { invoke, copyToClipboard } from "./lib/bridge.js";

  let { currentLineText = "", onclose } = $props();

  let items = $state([]);
  let loading = $state(true);
  let copiedKey = $state("");

  async function refresh() {
    loading = true;
    try {
      items = (await invoke("list_history", { limit: 100 })) ?? [];
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    refresh();
  });

  async function handleCopy(text, key) {
    if (await copyToClipboard(text)) {
      copiedKey = key;
      setTimeout(() => {
        if (copiedKey === key) copiedKey = "";
      }, 1400);
    }
  }

  async function removeOne(id) {
    await invoke("delete_history_item", { id });
    items = items.filter((item) => item.id !== id);
  }

  async function clearAll() {
    await invoke("clear_history");
    items = [];
  }

  function formatTime(epochSec) {
    const d = new Date(epochSec * 1000);
    const now = new Date();
    const hh = String(d.getHours()).padStart(2, "0");
    const mm = String(d.getMinutes()).padStart(2, "0");
    if (d.toDateString() === now.toDateString()) {
      return `${hh}:${mm}`;
    }
    const mon = String(d.getMonth() + 1).padStart(2, "0");
    const day = String(d.getDate()).padStart(2, "0");
    return `${mon}-${day} ${hh}:${mm}`;
  }

  function sourceLabel(src) {
    if (src === "smtc") return "播放器";
    return "声纹识别";
  }

  function onKeydown(e) {
    if (e.key === "Escape") onclose();
  }
</script>

<svelte:window onkeydown={onKeydown} />

<div class="sheet" role="dialog" aria-modal="true" aria-labelledby="history-heading">
  <div class="nav-shell" data-tauri-drag-region>
    <div class="grabber" aria-hidden="true"></div>
    <div class="sheet-head" data-tauri-drag-region>
      <div class="nav-side left">
        {#if items.length > 0}
          <button class="nav-text-btn danger" onclick={clearAll}>清空</button>
        {/if}
      </div>
      <h2 id="history-heading" data-tauri-drag-region>听歌历史</h2>
      <div class="nav-side right">
        <button class="nav-text-btn done" onclick={onclose}>完成</button>
      </div>
    </div>
  </div>

  <div class="body">
    {#if currentLineText}
      <div class="quick-copy-card">
        <span class="quick-copy-text">{currentLineText}</span>
        <button class="copy-pill" onclick={() => handleCopy(currentLineText, "cur-line")}>
          {copiedKey === "cur-line" ? "已复制" : "复制当前句"}
        </button>
      </div>
    {/if}

    {#if loading}
      <div class="empty">正在读取记录…</div>
    {:else if items.length === 0}
      <div class="empty">暂未记录识别曲目</div>
    {:else}
      <div class="ios-list">
        {#each items as item (item.id)}
          <div class="row">
            {#if item.coverUrl}
              <img class="cover" src={item.coverUrl} alt="" />
            {:else}
              <div class="cover placeholder" aria-hidden="true">♪</div>
            {/if}
            <div class="meta">
              <div class="song">{item.title}</div>
              <div class="artist">
                <span>{item.artist || "未知歌手"}</span>
                <span class="sep">·</span>
                <span class="time-num">{formatTime(item.recognizedAt)}</span>
                <span class="badge">{sourceLabel(item.source)}</span>
              </div>
            </div>
            <div class="row-actions">
              <button
                class="mini-btn"
                onclick={() => handleCopy(`${item.title} - ${item.artist}`, `item-${item.id}`)}
                title="复制歌名与歌手"
              >
                {copiedKey === `item-${item.id}` ? "已复制" : "复制"}
              </button>
              <button class="mini-btn del" onclick={() => removeOne(item.id)} title="删除记录">
                删除
              </button>
            </div>
          </div>
        {/each}
      </div>
    {/if}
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

  .nav-shell {
    flex: none;
    padding: calc(8px + env(safe-area-inset-top)) 16px 10px;
    background: var(--sheet-bar);
    backdrop-filter: blur(24px) saturate(1.5);
    -webkit-backdrop-filter: blur(24px) saturate(1.5);
    border-bottom: 0.5px solid var(--ios-sep);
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
    font-weight: 500;
    color: var(--accent);
    cursor: pointer;
    transition: opacity 0.16s ease;
  }

  .nav-text-btn.done {
    font-weight: 600;
  }

  .nav-text-btn.danger {
    font-size: 14px;
    color: var(--ios-red);
  }

  .nav-text-btn:active {
    opacity: 0.45;
  }

  .body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    -webkit-overflow-scrolling: touch;
    padding: 14px 16px calc(18px + env(safe-area-inset-bottom));
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .quick-copy-card {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 10px 14px;
    border-radius: 12px;
    background: var(--sheet-card);
  }

  .quick-copy-text {
    font-size: 13px;
    color: var(--ink-2);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .copy-pill {
    flex: none;
    border: 0;
    border-radius: 999px;
    padding: 5px 11px;
    font-size: 12px;
    font-weight: 600;
    background: var(--accent-soft);
    color: var(--accent);
    cursor: pointer;
  }

  .copy-pill:active {
    opacity: 0.6;
  }

  .empty {
    margin: auto;
    font-size: 14px;
    color: var(--ink-2);
  }

  .ios-list {
    flex: none;
    border-radius: 12px;
    background: var(--sheet-card);
    overflow: hidden;
  }

  .row {
    position: relative;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 14px;
    min-height: 54px;
    transition: background 0.15s ease;
  }

  .ios-list > .row + .row::before {
    content: "";
    position: absolute;
    top: 0;
    left: 64px;
    right: 0;
    height: 0.5px;
    background: var(--ios-sep);
  }

  .row:active {
    background: var(--sheet-card-hover);
  }

  .cover {
    width: 38px;
    height: 38px;
    border-radius: 8px;
    object-fit: cover;
    flex: none;
  }

  .cover.placeholder {
    display: grid;
    place-items: center;
    background: linear-gradient(135deg, var(--c1), var(--c2));
    color: #fff;
    font-size: 16px;
    font-weight: 700;
  }

  .meta {
    flex: 1;
    min-width: 0;
  }

  .song {
    font-size: 14px;
    font-weight: 600;
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .artist {
    margin-top: 2px;
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 12px;
    color: var(--ink-2);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .time-num {
    font-variant-numeric: tabular-nums;
  }

  .sep {
    opacity: 0.5;
  }

  .badge {
    margin-left: 2px;
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--ios-seg-track);
    font-size: 10.5px;
  }

  .row-actions {
    display: flex;
    gap: 4px;
    flex: none;
  }

  .mini-btn {
    border: 0;
    border-radius: 8px;
    padding: 5px 8px;
    font-size: 12px;
    font-weight: 500;
    background: transparent;
    color: var(--accent);
    cursor: pointer;
    transition: opacity 0.15s ease;
  }

  .mini-btn:active {
    opacity: 0.5;
  }

  .mini-btn.del {
    color: var(--ios-red);
  }
</style>
