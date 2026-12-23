// Pixel-art regression checks for the village map. Run:
// node --test crates/onerig/tests/village.test.cjs
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const filename = require.resolve("../src/remote/village.js");
const source = fs.readFileSync(filename, "utf8");
const scene = {};
vm.runInNewContext(source, scene, { filename });

const TILE_W = 220;
const TILE_H = 176;

// A fake 2d context that records every filled pixel. fillStyle is always a
// "#rrggbb" string, so each pixel is the plain 24 bit colour.
function makeContext(width, height) {
  const pixels = new Uint32Array(width * height);
  const context = {
    fillStyle: "#000000",
    fillRect(x, y, w, h) {
      const color = parseInt(this.fillStyle.slice(1), 16);
      const left = Math.max(0, Math.round(x));
      const top = Math.max(0, Math.round(y));
      const right = Math.min(width, Math.round(x + w));
      const bottom = Math.min(height, Math.round(y + h));
      for (let row = top; row < bottom; row++) {
        pixels.fill(color, row * width + left, row * width + right);
      }
    }
  };
  return { context, pixels, width, height };
}

function haveSession(id, agents) {
  return {
    id,
    title: id,
    mode: "lead",
    target: false,
    leads: [],
    planners: [],
    workers: [],
    reviewers: [],
    agents: agents || []
  };
}

function worker(lane, state) {
  return { role: "worker", lane, harness: lane, state: state || "idle", task: null, quota: null };
}

function sampleSession() {
  return {
    id: "s1",
    title: "Fix login",
    mode: "lead",
    target: true,
    leads: ["claude"],
    planners: ["opus"],
    workers: ["codex", "opencode", "pi"],
    reviewers: ["claude"],
    agents: [
      { role: "lead", lane: "claude", harness: "claude", state: "idle", task: null, quota: null },
      { role: "planner", lane: "opus", harness: "claude", state: "idle", task: null, quota: "5h 80% left" },
      { role: "worker", lane: "codex", harness: "codex", state: "out_of_quota", task: null, quota: "5h 0%" },
      { role: "worker", lane: "opencode", harness: "opencode", state: "working", task: "Add tests", quota: null },
      { role: "worker", lane: "pi", harness: "pi", state: "idle", task: null, quota: null },
      { role: "reviewer", lane: "claude", harness: "claude", state: "idle", task: null, quota: null }
    ]
  };
}

function tileSlice(frame, tx, ty) {
  const out = new Uint32Array(TILE_W * TILE_H);
  for (let row = 0; row < TILE_H; row++) {
    const start = (ty + row) * frame.width + tx;
    out.set(frame.pixels.subarray(start, start + TILE_W), row * TILE_W);
  }
  return out;
}

test("the village grows with every session and keeps earlier hamlets in place", () => {
  assert.equal(scene.villageColumns(345), 1);
  assert.equal(scene.villageColumns(809), 2);
  assert.equal(scene.villageColumns(5000), 4);
  assert.equal(scene.villageColumns(679), 1);
  assert.equal(scene.villageColumns(680), 2);

  const many = count => Array.from({ length: count }, (_, i) => haveSession("s" + i, []));
  const one = scene.villageLayout(many(1), 2);
  const four = scene.villageLayout(many(4), 2);
  const nine = scene.villageLayout(many(9), 2);

  assert.equal(one.hamlets.length, 1);
  assert.equal(four.hamlets.length, 4);
  assert.equal(nine.hamlets.length, 9);

  assert.equal(one.height, 1 * TILE_H);
  assert.equal(four.height, 2 * TILE_H);
  assert.equal(nine.height, 5 * TILE_H);

  for (let i = 0; i < 4; i++) {
    assert.equal(four.hamlets[i].x, nine.hamlets[i].x, "hamlet " + i + " x");
    assert.equal(four.hamlets[i].y, nine.hamlets[i].y, "hamlet " + i + " y");
  }
  assert.equal(one.hamlets[0].x, four.hamlets[0].x);
  assert.equal(one.hamlets[0].y, four.hamlets[0].y);

  assert.equal(one.spare.length, 1);
  assert.equal(four.spare.length, 0);
  assert.equal(nine.spare.length, 1);
  assert.equal(nine.spare[0].x, TILE_W);
  assert.equal(nine.spare[0].y, 4 * TILE_H);
});

test("every agent has a post inside its hamlet, the lead above the others", () => {
  const layout = scene.villageLayout([sampleSession()], 2);
  const hamlet = layout.hamlets[0];
  const posts = hamlet.posts;

  for (const key of Object.keys(posts)) {
    const post = posts[key];
    assert.ok(post.x >= hamlet.x && post.x < hamlet.x + TILE_W, key + " x");
    assert.ok(post.y >= hamlet.y && post.y < hamlet.y + TILE_H, key + " y");
    assert.ok(post.row === 0 || post.row === 1, key + " row");
  }

  const workers = ["worker:codex", "worker:opencode", "worker:pi"].map(key => posts[key]);
  assert.equal(new Set(workers.map(post => post.x)).size, 3);
  assert.deepEqual(workers.map(post => post.row), [0, 1, 0]);

  for (const post of workers) {
    assert.ok(posts["lead:claude"].y < post.y);
  }
  assert.ok(posts["lead:claude"].y < posts["planner:opus"].y);
  assert.ok(posts["lead:claude"].y < posts["reviewer:claude"].y);
  assert.equal(posts["planner:opus"].row, 0);
  assert.equal(posts["reviewer:claude"].row, 0);

  assert.equal(Object.keys(posts).length, sampleSession().agents.length);
});

test("a walk follows the roads from one building to another", () => {
  const layout = scene.villageLayout([sampleSession()], 2);
  const hamlet = layout.hamlets[0];
  const posts = hamlet.posts;
  const from = posts["lead:claude"];

  function routeLength(route) {
    let total = 0;
    for (let i = 1; i < route.length; i++) {
      total += Math.abs(route[i].x - route[i - 1].x) + Math.abs(route[i].y - route[i - 1].y);
    }
    return total;
  }

  function travelsVertical(route, x) {
    for (let i = 1; i < route.length; i++) {
      const a = route[i - 1];
      const b = route[i];
      if (a.x === x && b.x === x && a.y !== b.y) return true;
    }
    return false;
  }

  function travelsHorizontal(route, y) {
    for (let i = 1; i < route.length; i++) {
      const a = route[i - 1];
      const b = route[i];
      if (a.y === y && b.y === y && a.x !== b.x) return true;
    }
    return false;
  }

  for (const target of ["worker:opencode", "worker:codex", "planner:opus", "reviewer:claude"]) {
    const to = posts[target];
    const route = scene.walkRoute(from, to);
    assert.equal(route[0].x, from.x);
    assert.equal(route[0].y, from.y);
    const last = route[route.length - 1];
    assert.equal(last.x, to.x, target + " end x");
    assert.equal(last.y, to.y, target + " end y");
    for (let i = 0; i < route.length - 1; i++) {
      const a = route[i];
      const b = route[i + 1];
      assert.ok(a.x === b.x || a.y === b.y, target + " segment " + i);
    }
    const start = scene.routePoint(route, 0);
    assert.equal(start.x, from.x);
    assert.equal(start.y, from.y);
    assert.equal(start.done, false);
    const end = scene.routePoint(route, 100000);
    assert.equal(end.done, true);
    assert.equal(end.x, to.x);
    assert.equal(end.y, to.y);

    const total = routeLength(route);
    assert.ok(total > 0, target + " has a length");
    const exact = scene.routePoint(route, total);
    assert.equal(exact.done, true, target + " exact end is done");
    assert.equal(exact.x, last.x, target + " exact end x");
    assert.equal(exact.y, last.y, target + " exact end y");
    assert.equal(scene.routePoint(route, total - 1).done, false, target + " just before end");
  }

  const toPlanner = scene.walkRoute(from, posts["planner:opus"]);
  assert.ok(travelsVertical(toPlanner, hamlet.x + 62), "lead to planner uses the left connector");
  assert.ok(travelsHorizontal(toPlanner, hamlet.y + 76), "lead to planner uses the upper road");

  const toReviewer = scene.walkRoute(from, posts["reviewer:claude"]);
  assert.ok(travelsVertical(toReviewer, hamlet.x + 158), "lead to reviewer uses the right connector");
  assert.ok(travelsHorizontal(toReviewer, hamlet.y + 76), "lead to reviewer uses the upper road");

  for (const start of ["worker:codex", "worker:opencode", "worker:pi"]) {
    const back = scene.walkRoute(posts[start], from);
    assert.ok(travelsHorizontal(back, hamlet.y + 76), start + " back to lead uses the upper road");
  }
});

test("snapshots diff into handoffs and failovers", () => {
  // Objects from the vm context carry another realm's prototypes, so compare
  // through plain JSON values.
  const diff = (previous, next) => JSON.parse(JSON.stringify(scene.villageHandoffs(previous, next)));
  const snap = (id, agents) => ({ id, agents });
  const planner = { role: "planner", lane: "opus", harness: "claude", state: "working" };
  const plannerDead = { role: "planner", lane: "opus", harness: "claude", state: "out_of_quota" };
  const codex = { role: "worker", lane: "codex", harness: "codex", state: "working" };
  const codexDead = { role: "worker", lane: "codex", harness: "codex", state: "out_of_quota" };
  const opencode = { role: "worker", lane: "opencode", harness: "opencode", state: "working" };
  const reviewer = { role: "reviewer", lane: "claude", harness: "claude", state: "working" };

  assert.deepEqual(
    diff([snap("s1", [planner])], [snap("s1", [codex])]),
    [{ session: "s1", from: "planner:opus", to: "worker:codex", kind: "handoff" }]
  );
  assert.deepEqual(
    diff([snap("s1", [codex])], [snap("s1", [codexDead, opencode])]),
    [{ session: "s1", from: "worker:codex", to: "worker:opencode", kind: "failover" }]
  );
  assert.deepEqual(
    diff([snap("s1", [codex])], [snap("s1", [reviewer])]),
    [{ session: "s1", from: "worker:codex", to: "reviewer:claude", kind: "handoff" }]
  );
  assert.deepEqual(
    diff([snap("s1", [planner])], [snap("s1", [plannerDead, codex])]),
    [{ session: "s1", from: "planner:opus", to: "worker:codex", kind: "handoff" }]
  );
  assert.deepEqual(diff([snap("s1", [planner])], [snap("s1", [planner])]), []);
  assert.deepEqual(diff([snap("old", [planner])], [snap("s1", [codex])]), []);
  assert.deepEqual(diff(null, [snap("s1", [codex])]), []);
  assert.deepEqual(diff(undefined, [snap("s1", [codex])]), []);
});

test("a new hamlet leaves the other tiles' pixels unchanged", () => {
  function ground(sessions) {
    const layout = scene.villageLayout(sessions, 2);
    const frame = makeContext(layout.width, layout.height);
    scene.paintGround(frame.context, layout);
    return frame;
  }

  const first = ground([haveSession("s1", [worker("codex")])]);
  const second = ground([haveSession("s1", [worker("codex")]), haveSession("s2", [worker("pi")])]);
  assert.deepEqual(tileSlice(second, 0, 0), tileSlice(first, 0, 0));
  assert.deepEqual(tileSlice(second, 0, 0), tileSlice(first, 0, 0));

  const again = ground([haveSession("s1", [worker("codex")])]);
  assert.deepEqual(again.pixels, first.pixels);

  assert.notDeepEqual(tileSlice(second, TILE_W, 0), new Uint32Array(TILE_W * TILE_H));
});

test("the ground is dark, so only a working agent's window shines", () => {
  const layout = scene.villageLayout([sampleSession()], 1);
  const frame = makeContext(TILE_W, TILE_H);
  const brightest = () => frame.pixels.reduce((most, pixel) =>
    Math.max(most, (pixel >> 16) + ((pixel >> 8) & 255) + (pixel & 255)), 0);
  scene.paintGround(frame.context, layout);
  assert.ok(brightest() < 400, "night ground: " + brightest());
  scene.paintLitWindows(frame.context, "hall", layout.hamlets[0].buildings.hall);
  assert.ok(brightest() > 500, "lit window: " + brightest());
});

test("each state has its own signal", () => {
  const WIDTH = 120;
  const HEIGHT = 160;
  const FEET_X = 60;
  const FEET_Y = 140;

  function robotImage(pose, time) {
    const frame = makeContext(WIDTH, HEIGHT);
    scene.paintRobot(frame.context, { role: "worker", pose, x: FEET_X, y: FEET_Y }, time);
    return frame.pixels;
  }

  // Region above the head, generous enough for a bubble, badge or glyph.
  function aboveHead(pixels, color) {
    for (let y = 96; y < 126; y++) {
      for (let x = 46; x < 74; x++) {
        if (pixels[y * WIDTH + x] === color) return true;
      }
    }
    return false;
  }

  const waiting = robotImage("waiting_for_owner", 0);
  assert.ok(aboveHead(waiting, 0xffe097), "waiting bubble");
  const sleeping = robotImage("out_of_quota", 0);
  assert.ok(aboveHead(sleeping, 0xe8f4ff), "sleeping glyphs");
  const failed = robotImage("failed", 0);
  assert.ok(aboveHead(failed, 0xd84a36), "failed badge");

  const idle = robotImage("idle", 0);
  const working = robotImage("working", 0);
  for (const color of [0xffe097, 0xe8f4ff, 0xd84a36]) {
    assert.equal(aboveHead(idle, color), false, "idle " + color.toString(16));
    assert.equal(aboveHead(working, color), false, "working " + color.toString(16));
  }
  assert.notDeepEqual(robotImage("working", 0), robotImage("working", 220));
});

test("a working robot lights its antenna lamp", () => {
  const WIDTH = 120;
  const HEIGHT = 160;
  const FEET_X = 60;
  const FEET_Y = 140;

  function lampVisible(pose) {
    const frame = makeContext(WIDTH, HEIGHT);
    scene.paintRobot(frame.context, { role: "worker", pose, x: FEET_X, y: FEET_Y }, 0);
    for (let y = FEET_Y - 25; y < FEET_Y - 17; y++) {
      for (let x = FEET_X - 4; x <= FEET_X + 3; x++) {
        if (frame.pixels[y * WIDTH + x] === 0x46d65a) return true;
      }
    }
    return false;
  }

  assert.ok(lampVisible("working"), "working robot has a green antenna lamp");
  assert.equal(lampVisible("idle"), false, "idle robot keeps its body coloured antenna");
});

test("a handed-over robot walks to its post and then works", () => {
  function fakeCanvas() {
    const state = { width: 1, height: 1, pixels: new Uint32Array(1) };
    const context = {
      fillStyle: "#000000",
      fillRect(x, y, w, h) {
        if (state.pixels.length !== state.width * state.height) {
          state.pixels = new Uint32Array(state.width * state.height);
        }
        const color = parseInt(this.fillStyle.slice(1), 16);
        const left = Math.max(0, Math.round(x));
        const top = Math.max(0, Math.round(y));
        const right = Math.min(state.width, Math.round(x + w));
        const bottom = Math.min(state.height, Math.round(y + h));
        for (let row = top; row < bottom; row++) {
          state.pixels.fill(color, row * state.width + left, row * state.width + right);
        }
      },
      drawImage() {},
      clearRect() {}
    };
    const canvas = {
      get width() { return state.width; },
      set width(value) {
        state.width = value;
        state.pixels = new Uint32Array(Math.max(1, state.width * state.height));
      },
      get height() { return state.height; },
      set height(value) {
        state.height = value;
        state.pixels = new Uint32Array(Math.max(1, state.width * state.height));
      },
      getContext() { return context; }
    };
    return { canvas, state };
  }

  let clock = 0;
  let frame = null;
  const main = fakeCanvas();
  const moved = [];
  const sandbox = {
    window: { matchMedia() { return { matches: false, addEventListener() {} }; } },
    document: {
      hidden: false,
      addEventListener() {},
      createElement() { return fakeCanvas().canvas; }
    },
    performance: { now() { return clock; } },
    requestAnimationFrame(callback) { frame = callback; return 1; },
    cancelAnimationFrame() { frame = null; }
  };
  vm.runInNewContext(source, sandbox, { filename });
  const village = sandbox.createVillage(main.canvas, (key, x, y) => moved.push({ key, x, y }));

  const lead = { role: "lead", lane: "claude", harness: "claude", state: "idle" };
  const idlePlanner = { role: "planner", lane: "opus", harness: "claude", state: "idle" };
  const workingPlanner = { role: "planner", lane: "opus", harness: "claude", state: "working" };
  const workingCodex = { role: "worker", lane: "codex", harness: "codex", state: "working" };
  const before = [{ id: "s1", title: "Fix login", mode: "lead", agents: [lead, workingPlanner] }];
  const after = [{ id: "s1", title: "Fix login", mode: "lead", agents: [lead, idlePlanner, workingCodex] }];
  const layout = sandbox.villageLayout(after, 2);
  const posts = layout.hamlets[0].posts;
  const key = "s1|worker:codex";

  village.update(layout, before);
  moved.length = 0;
  village.update(layout, after);
  const first = moved.filter(move => move.key === key);
  assert.ok(first.length > 0, "the receiving robot is reported on update");
  assert.equal(first[0].x, posts["planner:opus"].x);
  assert.equal(first[0].y, posts["planner:opus"].y);

  for (let i = 0; i < 30; i++) {
    clock += 100;
    if (!frame) break;
    const callback = frame;
    frame = null;
    callback(clock);
  }

  const walked = moved.filter(move => move.key === key);
  const onRoad = walked.filter(move => move.y === posts["worker:codex"].y &&
    move.x > posts["planner:opus"].x && move.x < posts["worker:codex"].x);
  assert.ok(onRoad.length > 0, "the robot reports positions along the road");
  const last = walked[walked.length - 1];
  assert.equal(last.x, posts["worker:codex"].x);
  assert.equal(last.y, posts["worker:codex"].y);

  main.state.pixels.fill(0);
  clock += 100;
  const finalFrame = frame;
  assert.ok(finalFrame, "the animation loop keeps running");
  finalFrame(clock);

  const width = main.state.width;
  const headX = posts["worker:codex"].x;
  const headY = posts["worker:codex"].y;
  let body = false;
  let parcel = false;
  for (let y = headY - 46; y < headY - 16; y++) {
    for (let x = headX - 10; x <= headX + 10; x++) {
      if (main.state.pixels[y * width + x] === 0xd9a35b) parcel = true;
    }
  }
  for (let y = headY - 18; y < headY; y++) {
    for (let x = headX - 8; x <= headX + 8; x++) {
      if (main.state.pixels[y * width + x] === 0x4fb3a9) body = true;
    }
  }
  assert.ok(body, "the last frame painted the robot at its post");
  assert.equal(parcel, false, "the finished robot no longer carries the parcel");
});
