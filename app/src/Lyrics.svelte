<script>
  // Cadence 风格同步歌词组件：支持多行/双行/单行布局、40% 锚点平滑滚动、
  // 邻近句柔和淡出微模糊、逐字卡拉 OK 扫色与双语翻译同步展示。
  let {
    lines = [],
    pos = 0,
    layout = "multi",
    fontSize = 26,
    showTranslation = true,
    theme = "frost-light",
    transparent = false,
    mobile = false,
    songKey = "",
  } = $props();

  let viewport = $state();
  let track = $state();
  let height = $state(0);
  let offsets = $state({});

  const isCompact = $derived(layout === "compact");
  const isSingle = $derived(layout === "single");
  const isMulti = $derived(layout === "multi");

  // 二分查找当前播放秒数对应的行下标（首句前为 -1）
  const index = $derived.by(() => {
    let lo = 0;
    let hi = lines.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (lines[mid].time <= pos) lo = mid + 1;
      else hi = mid;
    }
    return lo - 1;
  });

  // 逐字时间优先。普通逐行歌词按字形分配句内时长，换行后依然从上一行接着唱。
  const segmenter = typeof Intl.Segmenter === "function"
    ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;
  const activeWords = $derived.by(() => {
    const line = lines[index];
    if (!line?.text.trim()) return [];
    if (line.words?.length) return line.words;
    if (!mobile) return [];
    const chars = segmenter
      ? Array.from(segmenter.segment(line.text), (item) => item.segment) : Array.from(line.text);
    const next = lines[index + 1]?.time ?? Infinity;
    const end = Math.min(line.endTime ?? next, next);
    const span = end - line.time;
    const duration = !Number.isFinite(span) || span <= 0 ? 5 : span > 10 ? 6 : span;
    const step = duration / chars.length;
    return chars.map((text, i) => ({
      text, start: line.time + step * i, end: line.time + step * (i + 1),
    }));
  });

  const isBlank = (i) => !lines[i] || lines[i].text.trim() === "";

  // 长前奏与长间奏三点呼吸进度指示
  const gap = $derived.by(() => {
    const cur = lines[index];
    const next = lines[index + 1];
    if (index < 0) {
      return lines[0] && lines[0].time - pos > 2.0
        ? { from: 0, to: lines[0].time, at: -1, inline: false }
        : null;
    }
    if (!next) return null;
    if (isBlank(index) && next.time - cur.time > 3.0) {
      return { from: cur.time, to: next.time, at: index, inline: true };
    }
    if (next.time - cur.time > 10.0 && pos - cur.time > 6.0) {
      return { from: cur.time + 6.0, to: next.time, at: index, inline: false };
    }
    return null;
  });

  const gapProgress = $derived(
    gap ? Math.min(1, Math.max(0, (pos - gap.from) / Math.max(0.1, gap.to - gap.from))) : 0,
  );

  const gapSlots = $derived.by(() => {
    const set = new Set();
    if (lines[0] && lines[0].time > 2.0) set.add(-1);
    for (let i = 0; i + 1 < lines.length; i++) {
      if (!isBlank(i) && lines[i + 1].time - lines[i].time > 10.0) {
        set.add(i);
      }
    }
    return set;
  });

  const rowActive = (at) => !!gap && !gap.inline && gap.at === at;
  const rowProgress = (at) => (rowActive(at) ? gapProgress : at < index ? 1 : 0);
  const anchorKey = $derived(gap && !gap.inline ? `g${gap.at}` : `l${Math.max(index, 0)}`);

  function wordFillPct(word) {
    if (pos >= word.end) return 100;
    if (pos <= word.start) return 0;
    const span = Math.max(0.03, word.end - word.start);
    return Math.min(100, Math.max(0, ((pos - word.start) / span) * 100));
  }

  function measure() {
    if (!track) return;
    const nextOffsets = {};
    for (const el of track.querySelectorAll("[data-k]")) {
      nextOffsets[el.dataset.k] = el.offsetTop + el.offsetHeight / 2;
    }
    offsets = nextOffsets;
    height = viewport?.clientHeight ?? 0;
  }

  $effect(() => {
    lines;
    layout;
    fontSize;
    showTranslation;
    anchorKey;
    const frame = requestAnimationFrame(measure);
    return () => cancelAnimationFrame(frame);
  });

  const anchorRatio = $derived(isMulti ? 0.42 : isCompact ? 0.34 : 0.5);
  const shift = $derived(height * anchorRatio - (offsets[anchorKey] ?? 0));
  const scrollable = $derived(mobile && isMulti);
  let browsing = $state(false);
  let touching = $state(false);
  let returnTimer;
  let lastTarget;

  // 页面隐藏时系统可能中断触摸，返回后立即按当前句定位，保留正常浏览的四秒等待。
  $effect(() => {
    if (!mobile) return;
    function restore() {
      clearTimeout(returnTimer);
      touching = false;
      browsing = false;
      lastTarget = undefined;
      measure();
    }
    window.addEventListener("okaylyric-follow", restore);
    return () => window.removeEventListener("okaylyric-follow", restore);
  });

  function resumeFollowing() {
    clearTimeout(returnTimer);
    returnTimer = setTimeout(() => { browsing = false; }, 4000);
  }

  function beginTouch() {
    if (!scrollable) return;
    touching = true;
    clearTimeout(returnTimer);
  }

  function browse() {
    if (!scrollable) return;
    lastTarget = null;
    browsing = true;
    if (!touching) resumeFollowing();
  }

  function endTouch() {
    touching = false;
    if (browsing) resumeFollowing();
  }

  $effect(() => {
    songKey;
    scrollable;
    browsing = false;
    touching = false;
    lastTarget = undefined;
    return () => clearTimeout(returnTimer);
  });

  $effect(() => {
    if (!viewport) return;
    if (!scrollable) {
      viewport.scrollTop = 0;
      return;
    }
    if (browsing || touching || !height || !offsets[anchorKey]) return;
    const target = offsets[anchorKey];
    if (lastTarget === target) return;
    const smooth = lastTarget !== undefined && !matchMedia("(prefers-reduced-motion: reduce)").matches;
    lastTarget = target;
    viewport.scrollTo({ top: target, behavior: smooth ? "smooth" : "auto" });
  });
</script>

<svelte:window onresize={measure} />

{#snippet dots(p = gapProgress)}
  <span class="dots" style="--p:{p}"><i></i><i></i><i></i></span>
{/snippet}

{#snippet gapRow(at)}
  <div
    class={["gaprow", rowActive(at) && "on", at < index && !rowActive(at) && "past"]}
    data-k={`g${at}`}
    style="--d:{Math.min(Math.abs(at + 0.5 - Math.max(index, 0)), 5)}"
  >
    {@render dots(rowProgress(at))}
  </div>
{/snippet}

<div
  class={[
    "viewport",
    isMulti && "multi",
    isCompact && "compact",
    isSingle && "single",
    theme === "frost-light" && "light",
    theme === "minimal" && "minimal",
    transparent && "pure-transparent",
    mobile && "mobile",
    browsing && "browsing",
  ]}
  style="--fs:{fontSize}px"
  role="region"
  aria-label="歌词"
  bind:this={viewport}
  ontouchstart={beginTouch}
  ontouchmove={browse}
  ontouchend={endTouch}
  ontouchcancel={endTouch}
  onwheel={browse}
  onscroll={() => { if (browsing || touching) browse(); }}
>
  <div class="track" bind:this={track} style={scrollable
    ? `margin-top:${height * anchorRatio}px; padding-bottom:${height * (1 - anchorRatio)}px`
    : `transform: translateY(${shift}px)`}>
    {#if gapSlots.has(-1) && (isMulti || rowActive(-1))}
      {@render gapRow(-1)}
    {/if}

    {#each lines as line, i (i)}
      <div
        class={[
          "line",
          i === index && !(gap && gap.inline) && "on",
          i < index && "past",
          ((isCompact && (i < Math.max(index, 0) || i > Math.max(index, 0) + 1)) ||
            (isSingle && i !== Math.max(index, 0))) &&
            "hidden",
          gap && gap.inline && gap.at === i && "gapline",
        ]}
        data-k={`l${i}`}
        style="--d:{Math.min(Math.abs(i - Math.max(index, 0)), 5)}"
      >
        <p class={["main-text", i === index && activeWords.length > 0 && "has-words"]}>
          {#if isBlank(i)}
            {#if gap && gap.inline && gap.at === i}
              {@render dots()}
            {:else}
              &nbsp;
            {/if}
          {:else if i === index && !(gap && gap.inline) && activeWords.length > 0}
            {#each activeWords as word, wi (wi)}
              <span class="word" style="--w:{wordFillPct(word).toFixed(1)}%">{word.text}</span>
            {/each}
          {:else}
            {line.text}
          {/if}
        </p>
        {#if showTranslation && line.translation && !isBlank(i) && (!isCompact || i === Math.max(index, 0))}
          <p class="trans-text">{line.translation}</p>
        {/if}
      </div>

      {#if gapSlots.has(i) && (isMulti || rowActive(i))}
        {@render gapRow(i)}
      {/if}
    {/each}
  </div>
</div>

<style>
  .viewport {
    position: absolute;
    inset: 0;
    overflow: hidden;
  }

  .viewport.multi {
    -webkit-mask: linear-gradient(transparent, #000 14%, #000 76%, transparent);
    mask: linear-gradient(transparent, #000 14%, #000 76%, transparent);
  }

  .track {
    padding: 0 34px 0 28px;
    transition: transform 0.72s cubic-bezier(0.22, 1, 0.36, 1);
    will-change: transform;
  }

  .mobile.multi {
    overflow-y: auto;
    overscroll-behavior-y: contain;
    touch-action: pan-y;
    overflow-anchor: none;
    scrollbar-width: none;
  }

  .mobile.multi::-webkit-scrollbar {
    display: none;
  }

  .mobile.multi .track {
    position: relative;
    transition: none;
    will-change: auto;
  }

  .mobile.multi.browsing .line:not(.on) {
    opacity: 0.72;
    filter: none;
  }

  .compact .track,
  .single .track {
    padding: 0 22px;
  }

  .line {
    padding: 8px 0;
    transform-origin: left center;
    opacity: calc(0.42 - var(--d) * 0.055);
    filter: blur(calc(var(--d) * 0.45px));
    transition:
      opacity 0.45s ease,
      filter 0.45s ease,
      transform 0.45s cubic-bezier(0.22, 1, 0.36, 1);
  }

  .line.past {
    opacity: calc(0.3 - var(--d) * 0.045);
  }

  .line.gapline {
    opacity: 1;
    filter: none;
  }

  .line.on {
    opacity: 1;
    filter: none;
    transform: scale(1.025);
  }

  .line.hidden {
    visibility: hidden;
  }

  .main-text {
    margin: 0;
    font-size: var(--fs, 26px);
    line-height: 1.26;
    font-weight: 700;
    letter-spacing: -0.012em;
    color: var(--ink);
    overflow-wrap: anywhere;
    word-break: break-word;
  }

  .line.on .main-text:not(.has-words) {
    text-shadow: var(--active-shadow);
  }

  .line.on .main-text.has-words {
    text-shadow: none;
    filter: drop-shadow(0 0 10px rgba(255, 255, 255, 0.2));
  }

  .light .line.on .main-text.has-words {
    filter: none;
  }

  .minimal .main-text,
  .pure-transparent .main-text {
    text-shadow:
      0 2px 10px rgba(0, 0, 0, 0.78),
      0 0 2px rgba(0, 0, 0, 0.92);
  }

  .minimal .line.on .main-text.has-words,
  .pure-transparent .line.on .main-text.has-words {
    filter: drop-shadow(0 1px 4px rgba(0, 0, 0, 0.92))
      drop-shadow(0 0 2px rgba(0, 0, 0, 0.95));
  }

  .minimal .trans-text,
  .pure-transparent .trans-text {
    text-shadow:
      0 1px 8px rgba(0, 0, 0, 0.75),
      0 0 2px rgba(0, 0, 0, 0.88);
  }

  .pure-transparent.light .main-text {
    color: #ffffff;
    text-shadow:
      0 2px 10px rgba(0, 0, 0, 0.84),
      0 0 3px rgba(0, 0, 0, 0.96);
  }

  .pure-transparent.light .trans-text {
    color: rgba(255, 255, 255, 0.86);
    text-shadow:
      0 1px 8px rgba(0, 0, 0, 0.82),
      0 0 2px rgba(0, 0, 0, 0.94);
  }

  .pure-transparent.light .word {
    background-image: linear-gradient(
      90deg,
      #ffffff 0%,
      #ffffff var(--w, 0%),
      rgba(255, 255, 255, 0.45) var(--w, 0%),
      rgba(255, 255, 255, 0.45) 100%
    );
    filter: drop-shadow(0 1px 4px rgba(0, 0, 0, 0.9));
  }

  .trans-text {
    margin: 3px 0 0;
    font-size: calc(var(--fs, 26px) * 0.54);
    line-height: 1.35;
    font-weight: 500;
    color: var(--ink-2);
  }

  /* 逐字卡拉 OK 扫色高亮 */
  .word {
    background-image: linear-gradient(
      90deg,
      var(--ink) 0%,
      var(--ink) var(--w, 0%),
      var(--ink-3) var(--w, 0%),
      var(--ink-3) 100%
    );
    -webkit-background-clip: text;
    background-clip: text;
    color: transparent;
    -webkit-text-fill-color: transparent;
  }

  .light .word {
    background-image: linear-gradient(
      90deg,
      #16141d 0%,
      #16141d var(--w, 0%),
      rgba(22, 20, 29, 0.34) var(--w, 0%),
      rgba(22, 20, 29, 0.34) 100%
    );
  }

  .compact .line {
    padding: 3px 0;
  }

  .compact .main-text {
    font-size: clamp(18px, calc(var(--fs, 26px) * 0.8), 24px);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .compact .trans-text {
    font-size: 12.5px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .single .line {
    padding: 2px 0;
    text-align: center;
    transform-origin: center center;
  }

  .single .main-text {
    font-size: clamp(19px, calc(var(--fs, 26px) * 0.88), 28px);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .single .trans-text {
    font-size: 12.5px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* 手机竖屏单行/双行布局自动换行显示完整歌词，避免被裁切省略 */
  .mobile.compact .main-text,
  .mobile.compact .trans-text,
  .mobile.single .main-text,
  .mobile.single .trans-text {
    white-space: normal;
    overflow: visible;
    text-overflow: clip;
    overflow-wrap: anywhere;
  }

  .mobile.compact .main-text {
    font-size: clamp(20px, calc(var(--fs, 26px) * 0.96), 30px);
    line-height: 1.3;
  }

  .mobile.compact .trans-text {
    font-size: calc(var(--fs, 26px) * 0.54);
  }

  .mobile.single .main-text {
    font-size: clamp(22px, calc(var(--fs, 26px) * 1.05), 34px);
    line-height: 1.32;
  }

  .mobile.single .trans-text {
    font-size: calc(var(--fs, 26px) * 0.56);
    margin-top: 6px;
  }

  .gaprow {
    padding: 8px 0;
    height: calc(var(--fs, 26px) * 1.24 + 16px);
    display: flex;
    align-items: center;
    opacity: calc(0.42 - var(--d) * 0.055);
    transition: opacity 0.45s ease;
  }

  .gaprow.past {
    opacity: calc(0.3 - var(--d) * 0.045);
  }

  .gaprow.on {
    opacity: 1;
  }

  .single .gaprow {
    justify-content: center;
  }

  .dots {
    display: inline-flex;
    padding: 0 2px;
    gap: 8px;
    align-items: center;
  }

  .dots i {
    width: 10px;
    height: 10px;
    border-radius: 50%;
    background: var(--ink);
    animation: breath 2.4s ease-in-out infinite;
  }

  .dots i:nth-child(1) {
    opacity: calc(0.28 + 0.72 * min(1, var(--p) * 3));
  }
  .dots i:nth-child(2) {
    opacity: calc(0.28 + 0.72 * clamp(0, var(--p) * 3 - 1, 1));
  }
  .dots i:nth-child(3) {
    opacity: calc(0.28 + 0.72 * clamp(0, var(--p) * 3 - 2, 1));
  }

  @keyframes breath {
    50% {
      transform: scale(1.18);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .track,
    .line {
      transition: none;
    }
    .dots i {
      animation: none;
    }
  }
</style>
