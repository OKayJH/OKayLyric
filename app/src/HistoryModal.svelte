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
  <div class="sheet-head" data-tauri-drag-region>
    <h2 id="history-heading">听歌历史</h2>
    <div class="head-actions">
      {#if currentLineText}
        <button class="chip" onclick={() => handleCopy(currentLineText, "cur-line")}>
          {copiedKey === "cur-line" ? "已复制歌词" : "复制当前句"}
        </button>
      {/if}
      {#if items.length > 0}
        <button class="chip danger" onclick={clearAll}>清空</button>
      {/if}
      <button class="close-btn" onclick={onclose} aria-label="关闭">
        <svg viewBox="0 0 12 12"><path d="M2 2l8 8M10 2l-8 8" /></svg>
      </button>
    </div>
  </div>

  <div class="list">
    {#if loading}
      <div class="empty">正在读取记录…</div>
    {:else if items.length === 0}
      <div class="empty">暂未记录识别曲目</div>
    {:else}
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
              <span>{formatTime(item.recognizedAt)}</span>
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
    padding: calc(18px + env(safe-area-inset-top)) 18px calc(14px + env(safe-area-inset-bottom));
    background: var(--sheet-bg);
    border-radius: inherit;
    color: var(--ink);
  }

  .sheet-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding-bottom: 12px;
    border-bottom: 1px solid var(--border-subtle);
  }

  h2 {
    margin: 0;
    font-size: 17px;
    font-weight: 700;
  }

  .head-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .chip {
    border: 0;
    border-radius: 999px;
    padding: 4px 10px;
    font-size: 12px;
    background: var(--surface-card);
    cursor: pointer;
    transition: background 0.15s;
  }

  .chip:hover {
    background: var(--surface-card-active);
  }

  .chip.danger:hover {
    background: rgba(235, 87, 87, 0.25);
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

  .list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    margin-top: 10px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .empty {
    margin: auto;
    font-size: 13px;
    color: var(--ink-2);
  }

  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 10px;
    border-radius: 10px;
    background: var(--surface-card);
    transition: background 0.15s;
  }

  .row:hover {
    background: var(--surface-card-active);
  }

  .cover {
    width: 36px;
    height: 36px;
    border-radius: 7px;
    object-fit: cover;
    flex: none;
  }

  .cover.placeholder {
    display: grid;
    place-items: center;
    background: linear-gradient(135deg, var(--c1), var(--c2));
    color: #fff;
    font-size: 15px;
    font-weight: 700;
  }

  .meta {
    flex: 1;
    min-width: 0;
  }

  .song {
    font-size: 13.5px;
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .artist {
    margin-top: 2px;
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 11.5px;
    color: var(--ink-2);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .sep {
    opacity: 0.5;
  }

  .badge {
    margin-left: 2px;
    padding: 0 5px;
    border-radius: 4px;
    background: var(--surface-card-active);
    font-size: 10.5px;
  }

  .row-actions {
    display: flex;
    gap: 4px;
    flex: none;
  }

  .mini-btn {
    border: 0;
    border-radius: 6px;
    padding: 4px 7px;
    font-size: 11.5px;
    background: transparent;
    color: var(--ink-2);
    cursor: pointer;
  }

  .mini-btn:hover {
    background: var(--surface-card-active);
    color: var(--ink);
  }

  .mini-btn.del:hover {
    background: rgba(235, 87, 87, 0.24);
  }
</style>
