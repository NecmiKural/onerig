"use strict";

// Village map for the web UI: one hamlet per open chat tab. The scene is
// painted with integer fillRect calls only. createVillage is the single
// browser entry point; everything else is pure and can run in a bare context.

const TILE_W = 220;
const TILE_H = 176;

const INK = "#3a2f2c";
const MEADOW = "#a8cf68";
const ROAD_EDGE = "#c99a5a";
const ROAD_FILL = "#f0d08c";
const WINDOW_DARK = "#5d8fa3";
const WINDOW_LIT = "#ffd25a";
const WINDOW_GLOW = "#7d5c22";
// It is always night here: the ground keeps this share of its red, green and
// blue, so a lit window or a lamp says at a glance who is working.
const NIGHT = [0.2, 0.29, 0.38];
// The roads carry the handoffs, so they are drawn as a circuit's traces.
const TRACE = "#23817c";

const BODY = {
  lead: "#f2b134",
  planner: "#a57fd8",
  worker: "#4fb3a9",
  reviewer: "#e9785a"
};

const BODY_LIGHT = {
  lead: "#ffd36a",
  planner: "#c9aef0",
  worker: "#7fd3c9",
  reviewer: "#ffa38a"
};

const BODY_DIM = {
  lead: "#ab8a52",
  planner: "#7d6d9c",
  worker: "#4c7f7b",
  reviewer: "#a66652"
};

const BODY_FAIL = {
  lead: "#b07a23",
  planner: "#7a5aa8",
  worker: "#367f78",
  reviewer: "#b0523a"
};

const LAMP_WORKING = "#46d65a";
const LAMP_WORKING_ODD = "#9dff8a";
const LAMP_WAITING = "#ffb13b";
const LAMP_FAILED = "#ff5a4a";

// ---------------------------------------------------------------- data model

function agentKey(agent) {
  return agent.role + ":" + agent.lane;
}

function villageColumns(width) {
  return Math.max(1, Math.min(4, Math.floor(width / 340)));
}

function buildingBoxes(x, y) {
  return {
    hall: { x: x + 80, y: y + 16, w: 60, h: 40 },
    study: { x: x + 20, y: y + 90, w: 40, h: 32 },
    workshop: { x: x + 76, y: y + 88, w: 68, h: 34 },
    tower: { x: x + 171, y: y + 64, w: 26, h: 58 }
  };
}

function agentPosts(session, x, y) {
  const agents = session.agents || [];
  const workers = agents.filter(function (agent) { return agent.role === "worker"; });
  const count = workers.length;
  const spacing = count < 2 ? 0 : Math.min(24, 72 / (count - 1));
  const posts = {};
  let workerIndex = 0;
  for (const agent of agents) {
    let px;
    let py;
    let row = 0;
    if (agent.role === "lead") {
      px = 110;
      py = 68;
    } else if (agent.role === "planner") {
      px = 40;
      py = 140;
    } else if (agent.role === "reviewer") {
      px = 184;
      py = 140;
    } else {
      const index = workerIndex;
      workerIndex += 1;
      px = Math.round(110 + (index - (count - 1) / 2) * spacing);
      py = 140;
      row = index % 2;
    }
    posts[agentKey(agent)] = { x: x + px, y: y + py, row: row };
  }
  return posts;
}

function villageLayout(sessions, columns) {
  const list = sessions || [];
  const rows = Math.max(1, Math.ceil(list.length / columns));
  const hamlets = [];
  for (let i = 0; i < list.length; i++) {
    const x = (i % columns) * TILE_W;
    const y = Math.floor(i / columns) * TILE_H;
    hamlets.push({
      id: list[i].id,
      index: i,
      x: x,
      y: y,
      buildings: buildingBoxes(x, y),
      posts: agentPosts(list[i], x, y)
    });
  }
  const spare = [];
  const cells = rows * columns;
  for (let i = list.length; i < cells; i++) {
    spare.push({ x: (i % columns) * TILE_W, y: Math.floor(i / columns) * TILE_H });
  }
  return {
    columns: columns,
    width: columns * TILE_W,
    height: rows * TILE_H,
    hamlets: hamlets,
    spare: spare
  };
}

function walkRoute(from, to) {
  const ox = from.x - (from.x % TILE_W);
  const oy = from.y - (from.y % TILE_H);
  const fromUpper = from.y % TILE_H < 100;
  const toUpper = to.y % TILE_H < 100;
  let points;
  if (fromUpper === toUpper) {
    points = [from];
    if (from.y !== to.y) points.push({ x: to.x, y: from.y });
    points.push(to);
  } else if (fromUpper) {
    const gx = to.x - ox < 110 ? 62 : 158;
    points = [
      from,
      { x: from.x, y: oy + 76 },
      { x: ox + gx, y: oy + 76 },
      { x: ox + gx, y: oy + 140 },
      { x: to.x, y: oy + 140 },
      to
    ];
  } else {
    const gx = from.x - ox < 110 ? 62 : 158;
    points = [
      from,
      { x: from.x, y: oy + 140 },
      { x: ox + gx, y: oy + 140 },
      { x: ox + gx, y: oy + 76 },
      { x: to.x, y: oy + 76 },
      to
    ];
  }
  const route = [];
  for (const point of points) {
    const next = { x: Math.round(point.x), y: Math.round(point.y) };
    const last = route[route.length - 1];
    if (!last || last.x !== next.x || last.y !== next.y) route.push(next);
  }
  return route;
}

function routePoint(route, distance) {
  if (!route || route.length === 0) return { x: 0, y: 0, done: true };
  if (route.length === 1) {
    return { x: Math.round(route[0].x), y: Math.round(route[0].y), done: true };
  }
  let left = Math.max(0, distance || 0);
  for (let i = 0; i < route.length - 1; i++) {
    const a = route[i];
    const b = route[i + 1];
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const length = Math.abs(dx) + Math.abs(dy);
    if (left < length) {
      const part = length === 0 ? 0 : left / length;
      return {
        x: Math.round(a.x + dx * part),
        y: Math.round(a.y + dy * part),
        done: false
      };
    }
    left -= length;
  }
  const last = route[route.length - 1];
  return { x: Math.round(last.x), y: Math.round(last.y), done: true };
}

function villageHandoffs(previous, next) {
  const handoffs = [];
  if (!previous) return handoffs;
  const list = next || [];
  for (const before of previous) {
    let after = null;
    for (const candidate of list) {
      if (candidate.id === before.id) after = candidate;
    }
    if (!after) continue;
    const beforeAgents = before.agents || [];
    const afterAgents = after.agents || [];
    const from = beforeAgents.find(function (agent) { return agent.state === "working"; });
    const to = afterAgents.find(function (agent) { return agent.state === "working"; });
    if (!from || !to) continue;
    const fromKey = agentKey(from);
    const toKey = agentKey(to);
    if (fromKey === toKey) continue;
    let kind = "handoff";
    if (from.role === to.role) {
      const old = afterAgents.find(function (agent) { return agentKey(agent) === fromKey; });
      if (old && (old.state === "out_of_quota" || old.state === "failed")) {
        kind = "failover";
      }
    }
    handoffs.push({ session: before.id, from: fromKey, to: toKey, kind: kind });
  }
  return handoffs;
}

// --------------------------------------------------------------- paint tools

function makeRandom(seed) {
  let state = seed % 2147483647;
  if (state <= 0) state += 2147483646;
  return function random() {
    state = (state * 16807) % 2147483647;
    return (state - 1) / 2147483647;
  };
}

function put(ctx, x, y, w, h, color) {
  const rw = Math.round(w);
  const rh = Math.round(h);
  if (rw <= 0 || rh <= 0) return;
  ctx.fillStyle = color;
  ctx.fillRect(Math.round(x), Math.round(y), rw, rh);
}

function ovalPut(ctx, cx, cy, rx, ry, color) {
  for (let i = -ry; i <= ry; i++) {
    const w = Math.floor(rx * Math.sqrt(1 - (i * i) / (ry * ry)));
    put(ctx, cx - w, cy + i, w * 2 + 1, 1, color);
  }
}

function putRound(ctx, cx, cy, r, color) {
  for (let i = -r; i <= r; i++) {
    const w = Math.floor(Math.sqrt(r * r - i * i));
    put(ctx, cx - w, cy + i, w * 2 + 1, 1, color);
  }
}

const nightColors = new Map();
function night(color) {
  if (!nightColors.has(color)) {
    const dim = NIGHT.map(function (share, i) {
      const value = Math.round(parseInt(color.slice(1 + 2 * i, 3 + 2 * i), 16) * share);
      return value.toString(16).padStart(2, "0");
    });
    nightColors.set(color, "#" + dim.join(""));
  }
  return nightColors.get(color);
}

function paintTrace(ctx, tx, ty) {
  for (const [x, y, w, h] of [[38, 76, 144, 1], [22, 140, 176, 1], [62, 76, 1, 64],
    [158, 76, 1, 64], [110, 55, 1, 21]]) {
    put(ctx, tx + x, ty + y, w, h, TRACE);
  }
  for (const [x, y] of [[62, 76], [110, 76], [158, 76], [62, 140], [158, 140]]) {
    put(ctx, tx + x - 1, ty + y - 1, 3, 3, TRACE);
  }
}

function tileRect(ctx, tx, ty, x, y, w, h, color) {
  const left = Math.max(tx, Math.round(tx + x));
  const top = Math.max(ty, Math.round(ty + y));
  const right = Math.min(tx + TILE_W, Math.round(tx + x + w));
  const bottom = Math.min(ty + TILE_H, Math.round(ty + y + h));
  if (right <= left || bottom <= top) return;
  ctx.fillStyle = night(color);
  ctx.fillRect(left, top, right - left, bottom - top);
}

function tileOval(ctx, tx, ty, cx, cy, rx, ry, color) {
  for (let i = -ry; i <= ry; i++) {
    const w = Math.floor(rx * Math.sqrt(1 - (i * i) / (ry * ry)));
    tileRect(ctx, tx, ty, cx - w, cy + i, w * 2 + 1, 1, color);
  }
}

function tileRound(ctx, tx, ty, cx, cy, r, color) {
  for (let i = -r; i <= r; i++) {
    const w = Math.floor(Math.sqrt(r * r - i * i));
    tileRect(ctx, tx, ty, cx - w, cy + i, w * 2 + 1, 1, color);
  }
}

// ------------------------------------------------------------------ ground

function tilePine(ctx, tx, ty, cx, groundY, size) {
  const halfWidth = 6 * size;
  const height = 16 * size;
  tileRect(ctx, tx, ty, cx - size, groundY - 4 * size, 2 * size, 4 * size, "#6b4a33");
  for (let i = 0; i < height; i++) {
    const y = groundY - 4 * size - i;
    const half = Math.round((halfWidth * (height - i)) / height);
    if (half <= 0) break;
    tileRect(ctx, tx, ty, cx - half, y, half * 2, 1, "#2e5942");
    if (half > 1) {
      tileRect(ctx, tx, ty, cx - half, y, Math.max(1, Math.round(half / 2)), 1, "#3f7d55");
    }
  }
}

function tileBush(ctx, tx, ty, cx, cy) {
  tileOval(ctx, tx, ty, cx, cy, 8, 4, "#4b7f45");
  tileOval(ctx, tx, ty, cx - 1, cy - 2, 6, 3, "#69a04d");
  tileRect(ctx, tx, ty, cx - 3, cy - 5, 2, 2, "#c8e07a");
}

function tileFence(ctx, tx, ty, x, y, n) {
  for (const offset of [0, 4]) {
    tileRect(ctx, tx, ty, x, y + offset, n * 9, 2, "#a9773f");
    tileRect(ctx, tx, ty, x, y + offset, n * 9, 1, "#d9a35b");
  }
  for (let i = 0; i <= n; i++) {
    tileRect(ctx, tx, ty, x + i * 9 - 1, y - 5, 3, 12, "#8a5a2b");
    tileRect(ctx, tx, ty, x + i * 9, y - 4, 1, 10, "#c98a52");
  }
}

function paintHall(ctx, tx, ty, b) {
  const x = b.x - tx;
  const y = b.y - ty;
  tileRect(ctx, tx, ty, x + 2, y + 18, 56, 22, "#d9b072");
  tileRect(ctx, tx, ty, x + 2, y + 18, 56, 2, "#7a4b2b");
  tileRect(ctx, tx, ty, x + 2, y + 38, 56, 2, "#7a4b2b");
  for (const px of [2, 14, 42, 54]) {
    tileRect(ctx, tx, ty, x + px, y + 19, 2, 20, "#7a4b2b");
  }
  tileRect(ctx, tx, ty, x + 19, y + 25, 22, 15, "#4b3020");
  tileRect(ctx, tx, ty, x + 20, y + 27, 9, 13, "#8a5a2b");
  tileRect(ctx, tx, ty, x + 31, y + 27, 9, 13, "#8a5a2b");
  tileRect(ctx, tx, ty, x + 30, y + 27, 1, 13, INK);
  tileRect(ctx, tx, ty, x + 28, y + 35, 1, 2, INK);
  tileRect(ctx, tx, ty, x + 32, y + 35, 1, 2, INK);
  for (const wx of [8, 43]) {
    tileRect(ctx, tx, ty, x + wx - 1, y + 23, 11, 10, "#5d4a35");
    tileRect(ctx, tx, ty, x + wx, y + 24, 9, 8, WINDOW_DARK);
    tileRect(ctx, tx, ty, x + wx + 4, y + 24, 1, 8, "#4a7688");
  }
  for (let i = 0; i < 20; i++) {
    const half = 12 + Math.round((i * 18) / 19);
    tileRect(ctx, tx, ty, x + 30 - half, y + i, half * 2, 1, i % 3 === 0 ? "#d8643f" : "#b5452f");
    tileRect(ctx, tx, ty, x + 30 - half, y + i, 3, 1, "#ff9a63");
    if (i % 5 === 2) {
      tileRect(ctx, tx, ty, x + 30 - half + 3, y + i, Math.max(2, half * 2 - 6), 1, "#a03a29");
    }
  }
  tileRect(ctx, tx, ty, x + 25, y, 10, 2, "#8f3527");
  tileRect(ctx, tx, ty, x + 40, y + 1, 1, 10, INK);
  tileRect(ctx, tx, ty, x + 41, y + 2, 8, 6, "#d8643f");
  tileRect(ctx, tx, ty, x + 41, y + 2, 8, 2, "#ff9a63");
}

function paintStudy(ctx, tx, ty, b) {
  const x = b.x - tx;
  const y = b.y - ty;
  tileRect(ctx, tx, ty, x + 2, y + 13, 36, 19, "#c9c3b3");
  for (let row = 0; row < 3; row++) {
    tileRect(ctx, tx, ty, x + 2, y + 17 + row * 5, 36, 1, "#8f877a");
    for (let col = 0; col < 3; col++) {
      const sx = x + 8 + col * 11 + (row % 2 ? 5 : 0);
      tileRect(ctx, tx, ty, sx, y + 13 + row * 5, 1, 5, "#8f877a");
    }
  }
  tileRect(ctx, tx, ty, x + 6, y + 22, 8, 10, "#4b3020");
  tileRect(ctx, tx, ty, x + 7, y + 24, 6, 8, "#7a4b2b");
  tileRound(ctx, tx, ty, x + 26, y + 20, 6, "#e8e2d4");
  tileRound(ctx, tx, ty, x + 26, y + 20, 5, WINDOW_DARK);
  tileRect(ctx, tx, ty, x + 18, y + 24, 8, 5, "#efe2b8");
  tileRect(ctx, tx, ty, x + 18, y + 24, 8, 1, "#c9b98a");
  tileRect(ctx, tx, ty, x + 19, y + 26, 6, 1, "#8f877a");
  tileRect(ctx, tx, ty, x + 19, y + 28, 4, 1, "#8f877a");
  for (let i = 0; i < 14; i++) {
    const half = 7 + i;
    tileRect(ctx, tx, ty, x + 20 - half, y + i, half * 2 + 1, 1, i % 4 === 0 ? "#5b97b5" : "#3f6f8f");
  }
  tileRect(ctx, tx, ty, x + 18, y, 5, 2, "#6fb0c9");
}

function paintWorkshop(ctx, tx, ty, b) {
  const x = b.x - tx;
  const y = b.y - ty;
  tileRect(ctx, tx, ty, x + 4, y + 12, 60, 22, "#3b2a22");
  tileRect(ctx, tx, ty, x + 4, y + 30, 60, 4, "#5a4130");
  tileRect(ctx, tx, ty, x + 2, y + 11, 4, 23, "#8a5a2b");
  tileRect(ctx, tx, ty, x + 62, y + 11, 4, 23, "#8a5a2b");
  for (const wx of [6, 56]) {
    tileRect(ctx, tx, ty, x + wx - 1, y + 11, 8, 7, "#4b4034");
    tileRect(ctx, tx, ty, x + wx, y + 12, 6, 5, WINDOW_DARK);
  }
  tileRect(ctx, tx, ty, x + 10, y + 23, 18, 3, "#c98a52");
  tileRect(ctx, tx, ty, x + 11, y + 26, 2, 6, "#7a4b2e");
  tileRect(ctx, tx, ty, x + 25, y + 26, 2, 6, "#7a4b2e");
  tileRect(ctx, tx, ty, x + 13, y + 20, 6, 2, "#d9a35b");
  tileRect(ctx, tx, ty, x + 21, y + 18, 2, 5, "#8f877a");
  tileRect(ctx, tx, ty, x + 38, y + 26, 9, 4, "#4a4a52");
  tileRect(ctx, tx, ty, x + 40, y + 24, 5, 3, "#5d5d66");
  tileRect(ctx, tx, ty, x + 41, y + 30, 3, 3, "#3a3a42");
  tileRect(ctx, tx, ty, x + 52, y + 14, 1, 7, "#9a8a72");
  tileRect(ctx, tx, ty, x + 51, y + 19, 3, 3, "#c9c3b3");
  for (let i = 0; i < 12; i++) {
    const half = 26 + Math.round((i * 8) / 11);
    tileRect(ctx, tx, ty, x + 34 - half, y + i, half * 2, 1, i % 4 === 0 ? "#a8683d" : "#7a4b2e");
    if (i % 4 === 2) {
      tileRect(ctx, tx, ty, x + 34 - half, y + i, half * 2, 1, "#8e5a34");
    }
  }
  tileRect(ctx, tx, ty, x + 50, y + 1, 7, 10, "#8f877a");
  tileRect(ctx, tx, ty, x + 49, y, 9, 2, "#6f6a60");
  tileRect(ctx, tx, ty, x + 51, y + 3, 2, 6, "#a39c8c");
}

function paintTower(ctx, tx, ty, b) {
  const x = b.x - tx;
  const y = b.y - ty;
  tileRect(ctx, tx, ty, x + 2, y + 13, 22, 45, "#c9c3b3");
  for (let row = 0; row < 7; row++) {
    tileRect(ctx, tx, ty, x + 2, y + 18 + row * 6, 22, 1, "#8f877a");
    for (let col = 0; col < 2; col++) {
      const sx = x + 7 + col * 9 + (row % 2 ? 4 : 0);
      tileRect(ctx, tx, ty, sx, y + 13 + row * 6, 1, 6, "#8f877a");
    }
  }
  tileRect(ctx, tx, ty, x + 9, y + 46, 8, 12, "#4b3020");
  tileRect(ctx, tx, ty, x + 10, y + 48, 6, 10, "#6b4a33");
  tileRect(ctx, tx, ty, x + 8, y + 15, 10, 11, "#4b4034");
  tileRect(ctx, tx, ty, x + 9, y + 16, 8, 9, WINDOW_DARK);
  for (let i = 0; i < 14; i++) {
    const half = 1 + Math.round((i * 12) / 13);
    tileRect(ctx, tx, ty, x + 13 - half, y + i, half * 2 + 1, 1, i % 5 === 0 ? "#49a89d" : "#2f7f7a");
  }
  tileRect(ctx, tx, ty, x + 12, y, 3, 2, "#6fd0c2");
}

function paintGarden(ctx, tx, ty, random) {
  const left = 46;
  const top = 52;
  const right = 174;
  const bottom = 132;
  tileRect(ctx, tx, ty, left, top, right - left, 3, "#a9773f");
  tileRect(ctx, tx, ty, left, top, right - left, 1, "#d9a35b");
  tileRect(ctx, tx, ty, left, bottom, right - left, 3, "#a9773f");
  tileRect(ctx, tx, ty, left, bottom, right - left, 1, "#d9a35b");
  tileRect(ctx, tx, ty, left, top - 8, 3, bottom - top + 19, "#a9773f");
  tileRect(ctx, tx, ty, right - 3, top - 8, 3, bottom - top + 19, "#a9773f");
  for (let x = left; x <= right - 3; x += 16) {
    tileRect(ctx, tx, ty, x, top - 9, 3, 13, "#8a5a2b");
    tileRect(ctx, tx, ty, x, bottom, 3, 13, "#8a5a2b");
  }
  for (let row = 0; row < 4; row++) {
    const y = top + 10 + row * 17;
    tileRect(ctx, tx, ty, left + 8, y, right - left - 16, 11, "#8a5a34");
    tileRect(ctx, tx, ty, left + 8, y, right - left - 16, 2, "#6b4226");
    for (let cx = left + 16; cx < right - 14; cx += 14) {
      const crop = ["#4f8a3c", "#6aa84f", "#3f7a34"][Math.floor(random() * 3)];
      tileRect(ctx, tx, ty, cx, y - 5, 3, 8, crop);
      tileRect(ctx, tx, ty, cx - 2, y - 7, 7, 3, crop);
      if (row % 2 === 1) tileRect(ctx, tx, ty, cx - 1, y - 4, 2, 2, "#f2a33c");
    }
  }
}

function paintTile(ctx, tx, ty, index, spare) {
  const random = makeRandom(1000 + 7919 * index);
  tileRect(ctx, tx, ty, 0, 0, TILE_W, TILE_H, MEADOW);
  for (let i = 0; i < 300; i++) {
    const x = Math.floor(random() * TILE_W);
    const y = Math.floor(random() * TILE_H);
    const color = i % 3 === 0 ? "#b9db76" : (i % 3 === 1 ? "#93bf5c" : "#a3c964");
    tileRect(ctx, tx, ty, x, y, 1 + (i % 2), 1, color);
  }
  for (let i = 0; i < 26; i++) {
    const x = 6 + Math.floor(random() * (TILE_W - 12));
    const y = 26 + Math.floor(random() * 124);
    const petal = ["#fff3ad", "#f89460", "#f7d9ff", "#fffdf0"][Math.floor(random() * 4)];
    tileRect(ctx, tx, ty, x, y + 1, 1, 2, "#5f8f45");
    tileRect(ctx, tx, ty, x - 1, y, 3, 1, petal);
    tileRect(ctx, tx, ty, x, y - 1, 1, 3, petal);
  }
  const trees = [8, 32, 56, 164, 188, 208];
  for (const base of trees) {
    const x = base + Math.floor(random() * 5) - 2;
    const ground = 24 + Math.floor(random() * 6);
    const size = base % 3 === 0 ? 2 : 1;
    tilePine(ctx, tx, ty, x, ground, size);
  }
  tileBush(ctx, tx, ty, 10 + Math.floor(random() * 8), 126);
  tileBush(ctx, tx, ty, 202 + Math.floor(random() * 8), 152);
  tilePine(ctx, tx, ty, 10, 170, 1);
  tilePine(ctx, tx, ty, 210, 168, 1);
  if (spare) {
    paintGarden(ctx, tx, ty, random);
    return;
  }
  tileRect(ctx, tx, ty, 36, 70, 148, 13, ROAD_EDGE);
  tileRect(ctx, tx, ty, 37, 72, 146, 9, ROAD_FILL);
  tileRect(ctx, tx, ty, 20, 133, 180, 14, ROAD_EDGE);
  tileRect(ctx, tx, ty, 21, 135, 178, 10, ROAD_FILL);
  tileRect(ctx, tx, ty, 57, 76, 10, 64, ROAD_EDGE);
  tileRect(ctx, tx, ty, 59, 76, 6, 64, ROAD_FILL);
  tileRect(ctx, tx, ty, 153, 76, 10, 64, ROAD_EDGE);
  tileRect(ctx, tx, ty, 155, 76, 6, 64, ROAD_FILL);
  tileRect(ctx, tx, ty, 106, 54, 8, 22, ROAD_EDGE);
  tileRect(ctx, tx, ty, 107, 54, 6, 22, ROAD_FILL);
  for (let i = 0; i < 16; i++) {
    tileRect(ctx, tx, ty, 22 + Math.floor(random() * 176), 136 + Math.floor(random() * 7), 2, 1, "#dcb478");
  }
  for (let i = 0; i < 12; i++) {
    tileRect(ctx, tx, ty, 38 + Math.floor(random() * 144), 73 + Math.floor(random() * 7), 2, 1, "#dcb478");
  }
  paintTrace(ctx, tx, ty);
  const boxes = buildingBoxes(tx, ty);
  paintHall(ctx, tx, ty, boxes.hall);
  paintStudy(ctx, tx, ty, boxes.study);
  paintWorkshop(ctx, tx, ty, boxes.workshop);
  paintTower(ctx, tx, ty, boxes.tower);
  tileFence(ctx, tx, ty, 28, 160, 2);
  tileFence(ctx, tx, ty, 166, 160, 2);
  for (let i = 0; i < 8; i++) {
    const x = Math.floor(random() * TILE_W);
    const y = 40 + Math.floor(random() * 96);
    tileRect(ctx, tx, ty, x, y, 2, 1, "#b9b2a2");
  }
}

function paintGround(ctx, layout) {
  for (const hamlet of layout.hamlets) {
    paintTile(ctx, hamlet.x, hamlet.y, hamlet.index, false);
  }
  for (const spare of layout.spare) {
    const cell = Math.round(spare.x / TILE_W) + Math.round(spare.y / TILE_H) * layout.columns;
    paintTile(ctx, spare.x, spare.y, cell, true);
  }
}

// ------------------------------------------------------------------ actors

function windowRects(kind, b) {
  if (kind === "hall") {
    return [
      { x: b.x + 8, y: b.y + 24, w: 9, h: 8 },
      { x: b.x + 43, y: b.y + 24, w: 9, h: 8 }
    ];
  }
  if (kind === "workshop") {
    return [
      { x: b.x + 6, y: b.y + 12, w: 6, h: 5 },
      { x: b.x + 56, y: b.y + 12, w: 6, h: 5 }
    ];
  }
  if (kind === "tower") {
    return [{ x: b.x + 9, y: b.y + 16, w: 8, h: 9 }];
  }
  return [];
}

function paintLitWindows(ctx, kind, b) {
  if (!b) return;
  if (kind === "study") {
    putRound(ctx, b.x + 26, b.y + 20, 7, WINDOW_GLOW);
    putRound(ctx, b.x + 26, b.y + 20, 5, WINDOW_LIT);
    return;
  }
  for (const rect of windowRects(kind, b)) {
    put(ctx, rect.x - 1, rect.y - 1, rect.w + 2, rect.h + 2, WINDOW_GLOW);
    put(ctx, rect.x, rect.y, rect.w, rect.h, WINDOW_LIT);
  }
}

function paintSmoke(ctx, b, time) {
  const x = b.x + 53;
  const top = b.y + 1;
  for (let k = 0; k < 3; k++) {
    const phase = ((time / 900) + k / 3) % 1;
    const y = top - 4 - phase * 22;
    const drift = Math.round(Math.sin(phase * 6.283 + k) * 2);
    const size = 3 + Math.round(phase * 3);
    put(ctx, x + drift - Math.floor(size / 2), y - size, size, size, k % 2 ? "#5b6672" : "#485360");
  }
}

function cross(ctx, cx, cy, color) {
  put(ctx, cx - 1, cy - 1, 1, 1, color);
  put(ctx, cx + 1, cy - 1, 1, 1, color);
  put(ctx, cx, cy, 1, 1, color);
  put(ctx, cx - 1, cy + 1, 1, 1, color);
  put(ctx, cx + 1, cy + 1, 1, 1, color);
}

function putZ(ctx, x, y, size) {
  if (size < 2) {
    put(ctx, x - 1, y - 1, 5, 5, INK);
    put(ctx, x, y, 3, 1, "#e8f4ff");
    put(ctx, x + 1, y + 1, 1, 1, "#e8f4ff");
    put(ctx, x, y + 2, 3, 1, "#e8f4ff");
    return;
  }
  put(ctx, x - 1, y - 1, 7, 7, INK);
  put(ctx, x, y, 5, 1, "#e8f4ff");
  put(ctx, x + 3, y + 1, 1, 1, "#e8f4ff");
  put(ctx, x + 2, y + 2, 1, 1, "#e8f4ff");
  put(ctx, x + 1, y + 3, 1, 1, "#e8f4ff");
  put(ctx, x, y + 4, 5, 1, "#e8f4ff");
}

function paintTool(ctx, role, hx, hy, sparks) {
  if (role === "lead") {
    put(ctx, hx, hy - 6, 1, 8, INK);
    put(ctx, hx + 1, hy - 6, 5, 4, "#d8643f");
    put(ctx, hx + 1, hy - 6, 5, 1, "#ff9a63");
  } else if (role === "planner") {
    put(ctx, hx + 1, hy - 6, 3, 4, "#f4ead0");
    put(ctx, hx + 2, hy - 8, 1, 3, "#f4ead0");
    put(ctx, hx + 1, hy - 2, 1, 4, "#8f877a");
  } else if (role === "worker") {
    put(ctx, hx + 1, hy - 2, 1, 7, "#8a5a2b");
    put(ctx, hx, hy - 5, 4, 3, "#8f877a");
    put(ctx, hx, hy - 6, 4, 1, "#c9c3b3");
  } else {
    put(ctx, hx + 1, hy - 5, 5, 1, INK);
    put(ctx, hx + 1, hy + 1, 5, 1, INK);
    put(ctx, hx + 1, hy - 4, 1, 5, INK);
    put(ctx, hx + 5, hy - 4, 1, 5, INK);
    put(ctx, hx + 2, hy - 4, 3, 5, "#9fd8e8");
    put(ctx, hx + 3, hy + 2, 1, 3, INK);
  }
  if (sparks) {
    put(ctx, hx + 6, hy - 7, 1, 1, "#ffe86b");
    put(ctx, hx + 8, hy - 3, 1, 1, "#ffe86b");
    put(ctx, hx + 5, hy + 1, 1, 1, "#ffe86b");
  }
}

function robotRole(robot) {
  return BODY[robot.role] ? robot.role : "worker";
}

function robotPose(robot) {
  return robot.pose || "idle";
}

function robotX(robot) {
  return Math.round(robot.x || 0);
}

function robotY(robot) {
  return Math.round(robot.y || 0);
}

function robotBob(pose, frame, sitting) {
  if (sitting) return 3;
  if (pose === "working" && frame % 2 === 1) return -1;
  return 0;
}

function robotColor(role, pose, sitting) {
  if (pose === "failed") return BODY_FAIL[role];
  if (sitting) return BODY_DIM[role];
  return BODY[role];
}

function robotLamp(pose, frame, body) {
  if (pose === "working") return frame % 2 === 1 ? LAMP_WORKING_ODD : LAMP_WORKING;
  if (pose === "waiting_for_owner") return LAMP_WAITING;
  if (pose === "failed") return LAMP_FAILED;
  return body;
}

function robotState(robot, time) {
  const t = typeof time === "number" ? time : 0;
  const role = robotRole(robot);
  const pose = robotPose(robot);
  const x = robotX(robot);
  const y = robotY(robot);
  const frame = Math.floor(t / 220);
  const sitting = pose === "out_of_quota";
  const body = robotColor(role, pose, sitting);
  return {
    t: t,
    role: role,
    pose: pose,
    x: x,
    y: y,
    frame: frame,
    step: Math.floor(t / 150) % 2,
    sitting: sitting,
    working: pose === "working",
    top: y + robotBob(pose, frame, sitting),
    body: body,
    lamp: robotLamp(pose, frame, body)
  };
}

function robotLegs(ctx, state) {
  const sway = state.pose === "walking" && state.step ? 1 : 0;
  put(ctx, state.x - 4 - sway, state.y - 4, 3, 4, INK);
  put(ctx, state.x + 1 + sway, state.y - 4, 3, 4, INK);
}

function robotBody(ctx, state) {
  const x = state.x;
  const top = state.top;
  put(ctx, x - 8, top - 10, 2, 5, INK);
  put(ctx, x + 6, top - 10, 2, 5, INK);
  put(ctx, x - 6, top - 11, 12, 7, INK);
  put(ctx, x - 5, top - 10, 10, 5, state.body);
  put(ctx, x - 3, top - 9, 6, 2, BODY_LIGHT[state.role]);
}

function robotHead(ctx, state) {
  const x = state.x;
  const top = state.top;
  put(ctx, x - 5, top - 17, 10, 6, INK);
  put(ctx, x - 4, top - 16, 8, 4, state.body);
  put(ctx, x - 4, top - 16, 8, 3, "#24383d");
  put(ctx, x, top - 19, 1, 2, INK);
  put(ctx, x - 1, top - 22, 3, 3, state.lamp);
}

function robotEyes(ctx, state) {
  if (state.pose === "failed") {
    cross(ctx, state.x - 3, state.top - 15, "#ff5a4a");
    cross(ctx, state.x + 2, state.top - 15, "#ff5a4a");
    return;
  }
  if (state.sitting) {
    put(ctx, state.x - 3, state.top - 15, 2, 1, "#101a1d");
    put(ctx, state.x + 2, state.top - 15, 2, 1, "#101a1d");
    return;
  }
  if (state.pose === "idle" && state.t % 3200 < 160) return;
  put(ctx, state.x - 3, state.top - 15, 1, 2, "#abf9d8");
  put(ctx, state.x + 2, state.top - 15, 1, 2, "#abf9d8");
}

function robotToolSwing(state) {
  if (!state.working) return 0;
  return state.frame % 2 === 1 ? -2 : 0;
}

function robotToolSparks(state) {
  return state.working && state.frame % 2 === 0;
}

function robotTool(ctx, state) {
  const hx = state.x + 8;
  const hy = state.top - 8 + robotToolSwing(state);
  paintTool(ctx, state.role, hx, hy, robotToolSparks(state));
}

function robotSleep(ctx, state) {
  const lift = Math.round(((state.t % 1800) / 1800) * 5);
  putZ(ctx, state.x - 5, state.top - 28 - lift, 1);
  putZ(ctx, state.x + 1, state.top - 36 - lift, 2);
}

function robotBubble(ctx, state) {
  const bob = Math.floor(state.t / 500) % 2;
  const by = state.top - 31 + bob;
  put(ctx, state.x - 5, by - 1, 11, 13, INK);
  put(ctx, state.x - 4, by, 9, 11, "#ffe097");
  put(ctx, state.x, by + 2, 1, 4, INK);
  put(ctx, state.x, by + 7, 1, 2, INK);
  put(ctx, state.x - 1, by + 11, 3, 2, INK);
  put(ctx, state.x - 1, by + 11, 3, 1, "#ffe097");
}

function robotBadge(ctx, state) {
  const x = state.x;
  const by = state.top - 30;
  put(ctx, x - 5, by - 1, 11, 11, INK);
  put(ctx, x - 4, by, 9, 9, "#d84a36");
  put(ctx, x - 2, by + 2, 1, 1, "#ffffff");
  put(ctx, x + 2, by + 2, 1, 1, "#ffffff");
  put(ctx, x - 1, by + 3, 1, 1, "#ffffff");
  put(ctx, x + 1, by + 3, 1, 1, "#ffffff");
  put(ctx, x, by + 4, 1, 1, "#ffffff");
  put(ctx, x - 1, by + 5, 1, 1, "#ffffff");
  put(ctx, x + 1, by + 5, 1, 1, "#ffffff");
  put(ctx, x - 2, by + 6, 1, 1, "#ffffff");
  put(ctx, x + 2, by + 6, 1, 1, "#ffffff");
}

function robotParcel(ctx, state) {
  const x = state.x;
  const py = state.top - 34;
  put(ctx, x, py + 7, 1, 10, "#8a5a2b");
  put(ctx, x - 5, py - 1, 11, 9, INK);
  put(ctx, x - 4, py, 9, 7, "#d9a35b");
  put(ctx, x - 4, py + 3, 9, 1, "#8a5a2b");
  put(ctx, x, py, 1, 7, "#8a5a2b");
}

function robotSignal(ctx, state) {
  if (state.sitting) return robotSleep(ctx, state);
  if (state.pose === "waiting_for_owner") return robotBubble(ctx, state);
  if (state.pose === "failed") return robotBadge(ctx, state);
  if (state.pose === "walking") return robotParcel(ctx, state);
}

function paintRobot(ctx, robot, time) {
  const state = robotState(robot, time);
  ovalPut(ctx, state.x, state.y + 1, 6, 2, "#8fae63");
  if (!state.sitting) robotLegs(ctx, state);
  robotBody(ctx, state);
  robotHead(ctx, state);
  robotEyes(ctx, state);
  robotTool(ctx, state);
  robotSignal(ctx, state);
}

function paintActors(ctx, layout, sessions, robots, time) {
  const now = typeof time === "number" ? time : 0;
  const list = sessions || [];
  const hamlets = layout && layout.hamlets ? layout.hamlets : [];
  const count = Math.min(list.length, hamlets.length);
  for (let i = 0; i < count; i++) {
    const session = list[i];
    const hamlet = hamlets[i];
    const working = {};
    for (const agent of session.agents || []) {
      if (agent.state === "working") working[agent.role] = true;
    }
    if (working.lead) paintLitWindows(ctx, "hall", hamlet.buildings.hall);
    if (working.planner) paintLitWindows(ctx, "study", hamlet.buildings.study);
    if (working.worker) paintLitWindows(ctx, "workshop", hamlet.buildings.workshop);
    if (working.reviewer) paintLitWindows(ctx, "tower", hamlet.buildings.tower);
    if (working.worker) paintSmoke(ctx, hamlet.buildings.workshop, now);
  }
  for (const robot of robots || []) {
    paintRobot(ctx, robot, now);
  }
}

function paintVillage(ctx, layout, sessions, robots, time) {
  paintGround(ctx, layout);
  paintActors(ctx, layout, sessions, robots, time);
}

function villageRobots(layout, sessions) {
  const robots = [];
  const list = sessions || [];
  for (let i = 0; i < list.length; i++) {
    const hamlet = layout.hamlets[i];
    if (!hamlet) continue;
    for (const agent of list[i].agents || []) {
      const key = agentKey(agent);
      const post = hamlet.posts[key];
      if (!post) continue;
      robots.push({
        session: list[i].id,
        key: key,
        role: agent.role,
        harness: agent.harness,
        pose: agent.state || "idle",
        x: post.x,
        y: post.y
      });
    }
  }
  return robots;
}

// ------------------------------------------------------------------ browser

function createVillage(canvas, onMove) {
  const ctx = canvas.getContext("2d");
  const query = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  const clock = function () {
    return typeof performance !== "undefined" ? performance.now() : Date.now();
  };
  let reduced = !!(query && query.matches);
  let layout = null;
  let sessions = [];
  let previousSessions = null;
  let robots = [];
  let resting = new Map();
  let walkers = new Map();
  let reported = new Map();
  let ground = null;
  let groundKey = "";
  let lastPaint = -1;
  let raf = 0;
  let hiddenAt = 0;

  function robotKey(robot) {
    return robot.session + "|" + robot.key;
  }

  function report(robot, force) {
    const key = robotKey(robot);
    const x = Math.round(robot.x);
    const y = Math.round(robot.y);
    const value = x + "," + y;
    if (!force && reported.get(key) === value) return;
    reported.set(key, value);
    if (typeof onMove === "function") onMove(key, x, y);
  }

  function paint(time) {
    if (!layout) return;
    if (ground) ctx.drawImage(ground, 0, 0);
    paintActors(ctx, layout, sessions, robots, time);
  }

  function rebuildRobots() {
    robots = villageRobots(layout, sessions);
    resting = new Map();
    for (const robot of robots) resting.set(robotKey(robot), Object.assign({}, robot));
    for (const key of Array.from(reported.keys())) {
      if (!resting.has(key) && !walkers.has(key)) reported.delete(key);
    }
  }

  function startWalk(key, route, from) {
    walkers.set(key, { route: route, start: clock(), x: from.x, y: from.y });
    const robot = robots.find(function (item) { return robotKey(item) === key; });
    if (robot) {
      robot.pose = "walking";
      robot.x = from.x;
      robot.y = from.y;
    }
  }

  function step(time) {
    for (const entry of Array.from(walkers.entries())) {
      const key = entry[0];
      const walk = entry[1];
      const robot = robots.find(function (item) { return robotKey(item) === key; });
      const distance = ((time - walk.start) / 1000) * 36;
      const point = routePoint(walk.route, distance);
      walk.x = point.x;
      walk.y = point.y;
      if (robot) {
        robot.pose = "walking";
        robot.x = point.x;
        robot.y = point.y;
        report(robot, false);
      }
      if (point.done) {
        walkers.delete(key);
        const rest = resting.get(key);
        if (robot && rest) {
          robot.pose = rest.pose;
          robot.x = rest.x;
          robot.y = rest.y;
          report(robot, false);
        }
      }
    }
  }

  function frame(time) {
    raf = 0;
    if (reduced) return;
    if (typeof document !== "undefined" && document.hidden) return;
    step(time);
    if (lastPaint < 0 || time - lastPaint >= 90) {
      paint(time);
      lastPaint = time;
    }
    raf = requestAnimationFrame(frame);
  }

  function start() {
    if (reduced || raf) return;
    if (typeof document !== "undefined" && document.hidden) return;
    raf = requestAnimationFrame(frame);
  }

  function stop() {
    if (raf) {
      cancelAnimationFrame(raf);
      raf = 0;
    }
  }

  function applyMotion() {
    reduced = !!(query && query.matches);
    if (reduced) {
      stop();
      walkers.clear();
      if (layout) {
        rebuildRobots();
        paint(0);
        for (const robot of robots) report(robot, true);
      }
    } else {
      lastPaint = -1;
      start();
    }
  }

  function update(nextLayout, nextSessions) {
    layout = nextLayout;
    sessions = nextSessions || [];
    if (canvas.width !== layout.width) canvas.width = layout.width;
    if (canvas.height !== layout.height) canvas.height = layout.height;
    const key = layout.width + "x" + layout.height + ":" + sessions.length;
    if (!ground || groundKey !== key) {
      ground = document.createElement("canvas");
      ground.width = layout.width;
      ground.height = layout.height;
      paintGround(ground.getContext("2d"), layout);
      groundKey = key;
    }
    const now = clock();
    const handoffs = villageHandoffs(previousSessions, sessions);
    const walkingAt = new Map();
    for (const entry of Array.from(walkers.entries())) {
      const point = routePoint(entry[1].route, ((now - entry[1].start) / 1000) * 36);
      walkingAt.set(entry[0], point);
    }
    rebuildRobots();
    for (const key0 of Array.from(walkers.keys())) {
      const point = walkingAt.get(key0);
      if (!resting.has(key0) || (point && point.done)) walkers.delete(key0);
    }
    for (const entry of Array.from(walkers.entries())) {
      const point = walkingAt.get(entry[0]);
      const robot = robots.find(function (item) { return robotKey(item) === entry[0]; });
      if (robot && point) {
        robot.pose = "walking";
        robot.x = point.x;
        robot.y = point.y;
      }
    }
    if (!reduced) {
      for (const handoff of handoffs) {
        const hamlet = layout.hamlets.find(function (item) { return item.id === handoff.session; });
        if (!hamlet) continue;
        const fromPost = hamlet.posts[handoff.from];
        const toPost = hamlet.posts[handoff.to];
        if (!fromPost || !toPost) continue;
        const target = handoff.session + "|" + handoff.to;
        if (!resting.has(target)) continue;
        startWalk(target, walkRoute(fromPost, toPost), fromPost);
      }
    }
    for (const robot of robots) report(robot, true);
    paint(reduced ? 0 : now);
    lastPaint = reduced ? -1 : clock();
    previousSessions = sessions;
    start();
  }

  if (query) {
    if (query.addEventListener) query.addEventListener("change", applyMotion);
    else if (query.addListener) query.addListener(applyMotion);
  }
  if (typeof document !== "undefined" && document.addEventListener) {
    document.addEventListener("visibilitychange", function () {
      if (document.hidden) {
        hiddenAt = clock();
        stop();
      } else {
        const gap = clock() - hiddenAt;
        for (const walk of walkers.values()) walk.start += gap;
        lastPaint = -1;
        start();
      }
    });
  }

  return {
    update: update,
    get reduced() {
      return reduced;
    }
  };
}
