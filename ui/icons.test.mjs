import test from "node:test";
import assert from "node:assert/strict";

import { ICON_NAMES, icon } from "./icons.mjs";

test("每个图标都是 currentColor 着色的内联 SVG", () => {
  for (const name of ICON_NAMES) {
    const svg = icon(name);
    assert.match(svg, /^<svg class="ui-icon ui-icon-/);
    assert.match(svg, /viewBox="0 0 24 24"/);
    assert.match(svg, /fill="currentColor"/);
    assert.match(svg, /aria-hidden="true"/);
    assert.match(svg, /<path /);
  }
});

test("朗读图标的声波带独立类名，供播放状态做动效", () => {
  const svg = icon("speak");
  assert.match(svg, /class="tts-wave tts-wave-outer"/);
  assert.match(svg, /class="tts-wave tts-wave-inner"/);
});

test("未知图标名直接报错，避免模板里静默渲染空白", () => {
  assert.throws(() => icon("not-an-icon"), /unknown icon/);
});
