import { test } from "node:test";
import assert from "node:assert/strict";
import { estimateWords, phraseFollower } from "./lyricTiming.js";

test("混合语言保留字符，空格不分配时长，末尾贴合下一行", () => {
  const text = "Don't wait, 风起了 🎵";
  const words = estimateWords({ time: 3, endTime: 7, text }, 6);
  assert.equal(words.map(w => w.text).join(""), text);
  assert.equal(words[0].text, "Don't");
  assert.equal(words[0].start, 3);
  assert.equal(words.at(-1).end, 6);
  for (const [i, w] of words.entries()) {
    if (!w.text.trim()) assert.equal(w.start, w.end);
    if (i) assert.equal(words[i - 1].end, w.start);
  }
});

test("音量变化只小幅调整当前句，暂停稳定，跳转重置", () => {
  const words = estimateWords({ text: "晚风轻轻吹过", time: 10 }, 13);
  const follow = phraseFollower();
  let prev = 10;
  for (let i = 0; i <= 150; i++) {
    const pos = 10 + i * 0.02;
    const filled = follow("a", words, pos, i % 10 ? 0.01 : 0.05);
    assert.ok(filled >= prev && Math.abs(filled - pos) < 0.07);
    assert.equal(follow("a", words, pos, 0), filled);
    prev = filled;
  }
  assert.equal(prev, 13);
  assert.equal(follow("a", words, 10.1, 0.04), 10.1);
  assert.equal(follow("b", words, 10, 0.05), 10);
});

test("末行与长间奏采用有限时长，标点行保留原文显示", () => {
  assert.equal(estimateWords({ time: 3, text: "Hello" }).at(-1).end, 8);
  assert.equal(estimateWords({ time: 3, text: "晚安" }, 30).at(-1).end, 9);
  assert.deepEqual(estimateWords({ time: 3, text: "……" }), []);
});
