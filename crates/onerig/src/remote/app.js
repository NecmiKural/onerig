"use strict";

(function () {
  const el = id => document.getElementById(id);
  const hidden = (id, value) => { el(id).hidden = value; };
  const text = (id, value) => { el(id).textContent = value; };
  const drafts = new Map();
  let tabs = [], selected, area = 0, list = false;
  let boot = null, after = 0, view = "", online = false;

  function status(message, live = false) {
    online = live;
    text("status", message);
    el("status").classList.toggle("live", live);
    el("new").disabled = !live;
    el("inspector").inert = !live;
    el("send").inert = !live;
  }

  function showPairing() {
    status("Pair device");
    hidden("workspace", true);
    hidden("new", true);
    hidden("pair", false);
    el("create").close();
    el("messages").replaceChildren();
    drafts.clear();
    tabs = [];
    selected = null;
    el("text").value = "";
    boot = null;
    after = 0;
    view = "";
  }

  function activity(t) {
    if (t.question) return ["wait", "Question"];
    if (t.plan) return ["wait", "Plan ready"];
    if (t.busy || t.side) {
      const phase = ["planning", "reviewing", "executing"].includes(t.phase);
      return ["work", phase ? t.phase : (t.busy || "Side chat")];
    }
    if (t.phase === "failed" || t.phase === "paused") return ["error", t.phase];
    return ["idle", t.phase === "done" ? "Done" : "Idle"];
  }

  function pick(id, focus = false) {
    if (tabs.some(t => t.id === selected)) drafts.set(selected, el("text").value);
    selected = id;
    el("text").value = drafts.get(id) || "";
    area = Math.floor(tabs.findIndex(t => t.id === id) / 4);
    render();
    if (focus) el("inspector").scrollIntoView({block:"nearest"});
  }

  function house(t, plot = false) {
    const button = document.createElement("button");
    const title = document.createElement("span");
    title.textContent = t.title;
    title.className = (plot ? "sign " : "") + "dot " + t.state;
    button.append(title);
    button.className = plot ? "plot" : "entry";
    button.setAttribute("aria-pressed", t.id === selected);
    button.setAttribute("aria-label", "Tab " + t.n + ", " + t.title + ", " + t.activity);
    button.title = t.title + " · " + t.activity;
    if (!plot) {
      const detail = document.createElement("small");
      detail.textContent = (t.target ? "Target · " : "") + t.activity;
      if (t.lane && !t.waiting) detail.textContent += " · " + t.lane;
      button.append(detail);
    }
    button.addEventListener("click", () => pick(t.id, true));
    return button;
  }

  function showMap() {
    const pages = Math.ceil(tabs.length / 4);
    area = Math.max(0, Math.min(area, pages - 1));
    hidden("land", list);
    hidden("directory", !list);
    hidden("pages", list || pages < 2);
    el("map").setAttribute("aria-pressed", !list);
    el("list").setAttribute("aria-pressed", list);
    text("page", (area + 1) + " / " + pages);
    el("prev").disabled = area === 0;
    el("next").disabled = area >= pages - 1;
    const lots = tabs.slice(area * 4, area * 4 + 4);
    if (list) {
      el("directory").replaceChildren(...tabs.map(t => house(t)));
    } else {
      paintVillage(document.querySelector("canvas"), lots);
      el("plots").replaceChildren(...lots.map(t => house(t, true)));
    }
  }

  function roles(t) {
    const chains = [["Planner", t.planners], ["Worker", t.workers], ["Reviewer", t.reviewers]];
    if (t.mode === "lead") chains.unshift(["Lead", t.leads]);
    const table = el("roles");
    table.replaceChildren();
    for (const [role, lanes] of chains) {
      const term = document.createElement("dt");
      const names = document.createElement("dd");
      term.textContent = role;
      names.textContent = lanes.join(" → ") || (role === "Lead" ? "Planner fallback" : "None");
      table.append(term, names);
    }
  }

  function inspect(t) {
    roles(t);
    text("tab", "Tab " + t.n + " · " + t.mode + (t.target ? " · Target" : ""));
    text("name", t.title);
    text("activity", t.activity);
    el("activity").className = "dot " + t.state;
    const info = [];
    if (t.busy) info.push("Active: " + t.busy);
    if (t.side) info.push("Side chat");
    if (t.lane) info.push("Last lane: " + t.lane);
    if (t.total) info.push(t.done + " of " + t.total + " tasks complete");
    if (t.task) info.push(t.task);
    text("detail", info.join(" · ") || "Ready for a message.");
    hidden("progress", !t.total);
    el("progress").max = t.total || 1;
    el("progress").value = t.done || 0;
    hidden("question", !t.question && !t.plan);
    text("question", t.question || t.proposal || "");
    hidden("target", t.target);
    hidden("notice", t.target);
    hidden("report", !t.target);
    hidden("stop", !t.target || !t.busy);
    hidden("go", !t.target || !t.proposal || !!t.question);
    text("destination", t.target ? "Send to tab " + t.n + " · " + t.title : "Select this house as target to send");
    el("text").disabled = !t.target;
    el("send").querySelector("button").disabled = !t.target;
  }

  function render() {
    const t = tabs.find(t => t.id === selected);
    hidden("workspace", !t);
    hidden("new", !t);
    if (!t) return;
    const waiting = tabs.filter(t => t.waiting);
    const working = tabs.filter(t => t.working);
    text("working", working.length + " working");
    text("waiting", waiting.length + (waiting.length === 1 ? " needs input" : " need input"));
    text("resting", (tabs.length - waiting.length - working.length) + " resting");
    hidden("inbox", !waiting.length);
    el("waiting").disabled = !waiting.length;
    el("decisions").replaceChildren(...waiting.map(t => house(t)));
    showMap();
    inspect(t);
  }

  function update(data) {
    if (boot !== data.boot) {
      const restart = boot !== null;
      boot = data.boot;
      after = 0;
      view = "";
      el("messages").replaceChildren();
      if (restart) {
        status("Reconnecting…");
        return false;
      }
    }
    for (const message of data.messages) {
      const item = document.createElement("li");
      item.textContent = message.text;
      const log = el("messages");
      const atEnd = log.scrollHeight - log.clientHeight - log.scrollTop < 32;
      log.append(item);
      if (log.children.length > 200) log.firstChild.remove();
      if (atEnd) log.scrollTop = log.scrollHeight;
      after = message.n;
    }
    if (view === data.view) return;
    for (const id of drafts.keys()) {
      if (!data.village.some(t => t.id === id)) drafts.delete(id);
    }
    view = data.view;
    const oldTarget = tabs.find(t => t.target);
    tabs = data.village.map((t, i) => {
      const [state, label] = activity(t);
      return {...t, n:i+1, state, activity:label[0].toUpperCase()+label.slice(1),
        waiting:state === "wait" || state === "error", working:state === "work"};
    });
    const target = tabs.find(t => t.target) || tabs[0];
    if (target && (target.id !== oldTarget?.id || !tabs.some(t => t.id === selected))) {
      pick(target.id);
    } else {
      render();
    }
  }

  async function post(url, body) {
    return fetch(url, {method:"POST", credentials:"same-origin",
      headers:{"Content-Type":"application/json"}, body:JSON.stringify(body)});
  }

  async function send(line) {
    if (!online) return false;
    const change = line.trim().match(/^\/tab\s+(\d+)$/);
    const expected = change ? tabs[Number(change[1])-1] : tabs.find(t => t.target);
    if (!expected) {
      text("status", "No such tab");
      return false;
    }
    try {
      const response = await post("/send", {text:line, expected:expected.id});
      if (response.ok) return true;
      if (response.status === 401) showPairing();
      else text("status", "Send failed (" + response.status + ")");
    } catch {
      text("status", "Send failed");
    }
    return false;
  }

  async function poll() {
    try {
      const response = await fetch("/events?after=" + after + "&view=" + view,
        {credentials:"same-origin", signal:AbortSignal.timeout(30000)});
      if (response.status === 401) return showPairing();
      if (!response.ok) throw new Error("Events unavailable");
      const data = await response.json();
      hidden("pair", true);
      if (update(data) !== false) status("Live", true);
    } catch {
      status("Reconnecting…");
    }
    setTimeout(poll, online ? 100 : 2000);
  }

  el("pair").addEventListener("submit", async event => {
    event.preventDefault();
    const code = el("code").value.trim();
    try {
      const response = await post("/pair", {code});
      if (!response.ok) return status("Check the pairing code");
      el("code").value = "";
      hidden("pair", true);
      status("Connecting…");
      poll();
    } catch { status("Pairing failed"); }
  });
  el("send").addEventListener("submit", async event => {
    event.preventDefault();
    const input = el("text"), line = input.value, id = selected;
    if (!line.trim() || !await send(line)) return;
    if (id === selected && input.value === line) input.value = "";
    if (drafts.get(id) === line) drafts.delete(id);
  });
  el("new").addEventListener("click", () => el("create").showModal());
  el("cancel").addEventListener("click", () => el("create").close());
  el("createForm").addEventListener("submit", async event => {
    event.preventDefault();
    if (await send(("/new " + el("title").value).trim())) {
      el("title").value = "";
      el("create").close();
    }
  });
  const current = () => tabs.find(t => t.id === selected);
  el("target").addEventListener("click", () => send("/tab " + current().n));
  el("report").addEventListener("click", () => send("/status"));
  el("stop").addEventListener("click", () => {
    if (confirm("Stop work in " + current().title + "?")) send("/stop");
  });
  el("go").addEventListener("click", () => send("/go " + current().plan));
  el("map").addEventListener("click", () => { list = false; showMap(); });
  el("list").addEventListener("click", () => { list = true; showMap(); });
  el("next").addEventListener("click", () => { area++; showMap(); });
  el("prev").addEventListener("click", () => { area--; showMap(); });
  el("waiting").addEventListener("click", () => el("inbox").scrollIntoView({block:"nearest"}));
  poll();
})();
