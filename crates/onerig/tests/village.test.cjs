// Run with node --test crates/onerig/tests/village.test.cjs. No browser or
// package install is needed for the canvas regression checks.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const filename = require.resolve("../src/remote/village.js");
const scene = {};
vm.runInNewContext(fs.readFileSync(filename, "utf8"), scene, { filename });

function image(plots) {
  const pixels = new Uint32Array(480 * 300);
  const context = {
    fillRect(x, y, w, h) {
      const color = parseInt(this.fillStyle.slice(1), 16);
      for (let row = Math.max(0, y); row < Math.min(y + h, 300); row++) {
        pixels.fill(color, row * 480 + Math.max(0, x), row * 480 + Math.min(480, x + w));
      }
    }
  };
  scene.paintVillage({ getContext: () => context }, plots);
  return pixels;
}

test("a new house replaces a garden and keeps the other house in place", () => {
  const first = image([{}]);
  const second = image([{}, {}]);
  assert.notDeepEqual(first, second);
  assert.deepEqual(first.slice(103 * 480, 103 * 480 + 200), second.slice(103 * 480, 103 * 480 + 200));
  assert.deepEqual(first, image([{}]));
});

test("active windows and pending decisions have separate signals", () => {
  const pixels = image([{ working: true }, { waiting: true }, {}, {}]);
  assert.equal(pixels[84 * 480 + 83], 0xffb63b);
  assert.equal(pixels[84 * 480 + 328], 0x589ba2);
  assert.equal(pixels[64 * 480 + 388], 0xffe097);
  assert.notEqual(pixels[64 * 480 + 143], 0xffe097);
});
