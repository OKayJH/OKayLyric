// 在一行内分配演唱时长。原始时间始终独立保存，估计值只用于当前画面。
const segmenter = typeof Intl.Segmenter === "function"
  ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;
const latin = /^\p{Script=Latin}/u;
const voiced = /[\p{L}\p{N}]/u;

export function estimateWords(line, next = Infinity) {
  const glyphs = segmenter
    ? Array.from(segmenter.segment(line.text), part => part.segment) : Array.from(line.text);
  const parts = [];
  for (const glyph of glyphs) {
    const prev = parts.at(-1);
    if (prev?.latin && (latin.test(glyph) || /['’]/u.test(glyph))) {
      prev.text += glyph;
    } else {
      parts.push({ text: glyph, latin: latin.test(glyph) });
    }
  }
  const span = Math.min(line.endTime ?? next, next) - line.time;
  const duration = !Number.isFinite(span) || span <= 0 ? 5 : span > 10 ? 6 : span;
  let last = -1;
  let total = 0;
  for (const [i, part] of parts.entries()) {
    let weight = 0;
    if (voiced.test(part.text)) {
      last = i;
      weight = 1;
      if (part.latin) {
        const stem = part.text.normalize("NFD").toLowerCase().replace(/[^a-z]/g, "").replace(/e$/, "");
        const vowels = stem.match(/[aeiouy]+/g)?.length || 1;
        weight = 0.72 + 0.1 * Math.min(5, stem.length) + 0.52 * (vowels - 1);
      }
    } else if (/[，,、；;。…！？!?:]/u.test(part.text)) {
      weight = 0.35;
    }
    part.weight = weight;
    total += weight;
  }
  if (last < 0) return [];
  // 较慢的乐句常在末音延长，快唱时限制额外时长。
  const hold = Math.min(1.8, Math.max(0, duration / total - 0.23) * 5);
  parts[last].weight += hold;
  total += hold;
  let sum = 0;
  return parts.map(({ text, weight }) => {
    const start = line.time + duration * (sum / total);
    sum += weight;
    return { text, start, end: line.time + duration * Math.min(1, sum / total) };
  });
}

// 仅在预测音节附近利用相对音量起伏，鼓点和底噪不可改变播放时钟。
export function phraseFollower() {
  let key, last, level, shift, painted;
  return (id, words, pos, rms) => {
    const dt = pos - last;
    if (key !== id || !Number.isFinite(dt) || dt < -0.12 || dt > 0.45) {
      key = id;
      shift = 0;
      painted = pos;
    } else if (dt > 0) {
      shift *= Math.exp(-dt * 3);
      if (rms >= 0.003 && level > 0 && rms > level * 1.45) {
        const edge = words.find(w => w.end > w.start && Math.abs(w.start - pos) < 0.115);
        if (edge) shift = 0.55 * (edge.start - pos);
      }
      const end = words.at(-1).end;
      painted = Math.max(painted, pos + shift * Math.max(0, Math.min(1, (end - pos) * 5)));
    }
    last = pos;
    level = rms;
    return painted;
  };
}
