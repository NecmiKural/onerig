"use strict";

(function () {
  const el = id => document.getElementById(id);
  const hidden = (id, value) => { el(id).hidden = value; };
  const text = (id, value) => { el(id).textContent = value; };
  const drafts = new Map();
  const chosen = new Map();
  const robotButtons = new Map();
  const halls = new Map();
  const feedLines = [];
  // The images attached to a session's next message: id to [{name, label}].
  const pictures = new Map();
  let diffTab = null;
  const WORDS = {working:"Working", waiting_for_owner:"Needs you", idle:"Idle",
    out_of_quota:"Out of quota", failed:"Failed"};
  const DOTS = {working:"work", waiting_for_owner:"wait", idle:"idle",
    out_of_quota:"sleep", failed:"error"};
  const ROLES = {lead:"Lead", planner:"Planner", worker:"Worker", reviewer:"Reviewer"};
  // The frames a working tab's spinner turns, the terminal's own set.
  const SPINNER = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

  // "⠋" and how long the action has run: what the terminal's status chip says.
  function busyLabel(t, label) {
    const secs = t.busy_secs;
    const word = label[0].toUpperCase() + label.slice(1);
    if (secs === null || secs === undefined) return SPINNER[0] + " " + word;
    return SPINNER[secs % SPINNER.length] + " " + word + " · " + secs + "s";
  }
  let tabs = [], selected, list = false, layout = null;
  let boot = null, after = 0, view = "", online = false;
  const village = createVillage(document.querySelector("canvas"), moveRobot);

  function status(message, live = false) {
    online = live;
    text("status", message);
    el("status").classList.toggle("live", live);
    el("new").disabled = !live;
    el("inspector").inert = !live;
    el("send").inert = !live;
  }

  function sizePrompt() {
    const input = el("text");
    input.style.height = "auto";
    input.style.height = input.value ? Math.min(input.scrollHeight, 168) + "px" : "";
  }

  function showPairing() {
    status("Pair device");
    hidden("workspace", true);
    hidden("new", true);
    hidden("settings", true);
    hidden("pair", false);
    el("code").focus();
    for (const id of ["create", "diff", "config"]) el(id).close();
    diffTab = null;
    for (const id of ["diffLines", "configRows", "usage"]) el(id).replaceChildren();
    text("configNote", "");
    pictures.clear();
    showPictures();
    el("messages").replaceChildren();
    el("tree").replaceChildren();
    el("agentFeed").replaceChildren();
    drafts.clear();
    chosen.clear();
    robotButtons.clear();
    halls.clear();
    feedLines.length = 0;
    tabs = [];
    selected = null;
    layout = null;
    el("text").value = "";
    sizePrompt();
    boot = null;
    after = 0;
    view = "";
  }

  function activity(t) {
    if (t.question) return ["wait", "Question"];
    if (t.plan) return ["wait", "Plan ready"];
    if (t.busy || t.side) {
      const phase = ["planning", "reviewing", "executing"].includes(t.phase);
      return ["work", busyLabel(t, phase ? t.phase : (t.busy || "Side chat"))];
    }
    if (t.phase === "failed" || t.phase === "paused") return ["error", t.phase];
    return ["idle", t.phase === "done" ? "Done" : "Idle"];
  }

  function stateWord(state) {
    return WORDS[state] || "Idle";
  }

  function stateDot(state) {
    return DOTS[state] || "idle";
  }

  function roleWord(role) {
    return ROLES[role] || "Worker";
  }

  // A tab's displayed name: its project, then its title.
  function tabName(t) {
    return t.project ? t.project + " · " + t.title : t.title;
  }

  function agentName(agent) {
    const lane = agent.lane === agent.harness ? "" : " (" + agent.lane + ")";
    return roleWord(agent.role) + " · " + agent.harness + lane;
  }

  function chainOf(t, role) {
    if (role === "lead") return t.leads || [];
    if (role === "planner") return t.planners || [];
    if (role === "worker") return t.workers || [];
    return t.reviewers || [];
  }

  // A line that names a tab ("tab 3: ...") belongs to that tab only.
  function mentions(line, lane, n) {
    if (!lane) return false;
    const tab = /^tab (\d+):/.exec(line);
    if (tab && Number(tab[1]) !== n) return false;
    const escaped = lane.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return new RegExp("(^|[^\\w-])" + escaped + "(?![\\w-])").test(line);
  }

  function place(node, x, y, w, h) {
    const px = value => value / layout.width * 100 + "%";
    const py = value => value / layout.height * 100 + "%";
    node.style.left = px(x);
    node.style.top = py(y);
    node.style.width = px(w);
    node.style.height = py(h);
  }

  function focusKey(key, box = el("plots")) {
    if (!key) return;
    for (const button of box.querySelectorAll("button")) {
      if (button.dataset.key === key) return button.focus();
    }
  }

  // Brings a session's whole hamlet into the map, its sign above the hall too.
  function scrollHamlet(id) {
    const button = halls.get(id);
    if (!button) return;
    const land = el("land");
    const top = Math.max(0, button.offsetTop - 32);
    const bottom = top + el("stage").clientHeight * TILE_H / layout.height;
    if (top < land.scrollTop || bottom > land.scrollTop + land.clientHeight) land.scrollTop = top;
  }

  function pick(id, focus = false) {
    if (tabs.some(t => t.id === selected)) drafts.set(selected, el("text").value);
    selected = id;
    el("text").value = drafts.get(id) || "";
    sizePrompt();
    render();
    if (focus) scrollHamlet(id);
  }

  function choose(t, agent) {
    chosen.set(t.id, agentKey(agent));
    pick(t.id);
  }

  function house(t) {
    const button = document.createElement("button");
    const title = document.createElement("span");
    title.textContent = t.n + " " + tabName(t);
    title.className = "dot " + t.state;
    button.append(title);
    button.className = "entry";
    button.setAttribute("aria-pressed", t.id === selected);
    button.setAttribute("aria-label", "Tab " + t.n + ", " + tabName(t) + ", " + t.activity);
    button.title = tabName(t) + " · " + t.activity;
    const detail = document.createElement("small");
    detail.textContent = (t.target ? "Target · " : "") + t.activity;
    if (t.lane && !t.waiting) detail.textContent += " · " + t.lane;
    button.append(detail);
    button.addEventListener("click", () => pick(t.id, true));
    return button;
  }

  function hallButton(t, hamlet) {
    const button = document.createElement("button");
    const sign = document.createElement("span");
    sign.className = "sign dot " + t.state;
    sign.textContent = t.n + " " + tabName(t);
    button.className = "plot";
    button.dataset.key = t.id + "|hall";
    button.setAttribute("aria-pressed", t.id === selected);
    button.setAttribute("aria-label", "Tab " + t.n + ", " + tabName(t) + ", " + t.activity);
    button.append(sign);
    button.addEventListener("click", () => {
      chosen.delete(t.id);
      pick(t.id, true);
    });
    const box = hamlet.buildings.hall;
    place(button, box.x, box.y, box.w, box.h);
    halls.set(t.id, button);
    return button;
  }

  function roleAgent(t, role) {
    const agents = (t.agents || []).filter(agent => agent.role === role);
    if (role === "worker") return agents.find(a => a.state === "working") || agents[0];
    return agents[0];
  }

  function buildingButtons(t, hamlet) {
    const specs = [["study", "Study", "planner"], ["workshop", "Workshop", "worker"],
      ["tower", "Tower", "reviewer"]];
    return specs.flatMap(([slot, name, role]) => {
      const agent = roleAgent(t, role);
      if (!agent) return [];
      const button = document.createElement("button");
      const label = name + " in " + tabName(t) + ": " + agentName(agent) + ", " + stateWord(agent.state);
      button.className = "bldg";
      button.dataset.key = t.id + "|" + slot;
      button.setAttribute("aria-label", label);
      button.title = label;
      button.addEventListener("click", () => choose(t, agent));
      const box = hamlet.buildings[slot];
      place(button, box.x, box.y, box.w, box.h);
      return [button];
    });
  }

  function robotButton(t, hamlet, agent) {
    const key = t.id + "|" + agentKey(agent);
    const post = hamlet.posts[agentKey(agent)];
    if (!post) return null;
    const button = document.createElement("button");
    const tag = document.createElement("span");
    tag.className = "tag" + (post.row === 1 ? " low" : "");
    tag.textContent = agent.harness;
    button.className = "robot";
    button.dataset.key = key;
    const label = tabName(t) + ": " + agentName(agent) + ", " + stateWord(agent.state) +
      (agent.task ? ": " + agent.task : "");
    button.setAttribute("aria-label", label);
    button.title = label;
    button.setAttribute("aria-pressed", t.id === selected && chosen.get(t.id) === agentKey(agent));
    button.append(tag);
    button.addEventListener("click", () => choose(t, agent));
    place(button, post.x - 8, post.y - 20, 16, 22);
    robotButtons.set(key, button);
    return button;
  }

  function robotsOf(t, hamlet) {
    return (t.agents || []).map(agent => robotButton(t, hamlet, agent)).filter(Boolean);
  }

  function plotsOf() {
    const nodes = [];
    layout.hamlets.forEach((hamlet, i) => {
      const t = tabs[i];
      if (!t) return;
      nodes.push(hallButton(t, hamlet), ...buildingButtons(t, hamlet), ...robotsOf(t, hamlet));
    });
    return nodes;
  }

  function showMap() {
    hidden("land", list);
    hidden("directory", !list);
    el("map").setAttribute("aria-pressed", !list);
    el("list").setAttribute("aria-pressed", list);
    el(list ? "list" : "map").removeAttribute("aria-keyshortcuts");
    el(list ? "map" : "list").setAttribute("aria-keyshortcuts", "v");
    if (list) {
      el("directory").replaceChildren(...tabs.map(t => house(t)));
      return;
    }
    const land = el("land");
    layout = villageLayout(tabs, villageColumns(land.clientWidth || 340));
    const focus = document.activeElement?.dataset?.key;
    robotButtons.clear();
    halls.clear();
    el("plots").replaceChildren(...plotsOf());
    focusKey(focus);
    village.update(layout, tabs);
  }

  function moveRobot(key, x, y) {
    const button = robotButtons.get(key);
    if (button) place(button, x - 8, y - 20, 16, 22);
  }

  function pair(term, value) {
    const dt = document.createElement("dt");
    const dd = document.createElement("dd");
    dt.textContent = term;
    dd.textContent = value;
    return [dt, dd];
  }

  function showFeed(t, agent) {
    if (!agent) return;
    const feed = el("agentFeed");
    const lines = feedLines.filter(line => mentions(line, agent.lane, t.n)).slice(-6);
    if (!lines.length) {
      const empty = document.createElement("li");
      empty.className = "none";
      empty.textContent = "No feed lines mention " + agent.lane + " yet.";
      feed.replaceChildren(empty);
      return;
    }
    feed.replaceChildren(...lines.map(line => {
      const item = document.createElement("li");
      item.textContent = line;
      return item;
    }));
  }

  function refreshFeed() {
    const t = tabs.find(tab => tab.id === selected);
    if (!t) return;
    const agent = (t.agents || []).find(a => agentKey(a) === chosen.get(t.id));
    if (agent) showFeed(t, agent);
  }

  function showAgent(t, agent) {
    hidden("agent", !agent);
    if (!agent) {
      el("agentFeed").replaceChildren();
      return;
    }
    text("agentName", agentName(agent));
    text("agentState", stateWord(agent.state));
    el("agentState").className = "dot " + stateDot(agent.state);
    const chain = chainOf(t, agent.role);
    const index = chain.indexOf(agent.lane);
    const prefix = index < 0 ? "" : (index + 1) + " of " + chain.length + ": ";
    const facts = el("agentFacts");
    facts.replaceChildren(
      ...pair("Chain", prefix + (chain.join(" → ") || "None")),
      ...pair("Quota", agent.quota || "No report yet"),
      ...pair("Task", agent.task || "None right now"));
    showFeed(t, agent);
  }

  function agentItem(t, agent) {
    const item = document.createElement("li");
    const button = document.createElement("button");
    const name = document.createElement("span");
    name.className = "dot " + stateDot(agent.state);
    name.textContent = agentName(agent);
    const state = document.createElement("small");
    state.textContent = stateWord(agent.state);
    button.className = "node";
    button.dataset.key = agentKey(agent);
    button.append(name, state);
    if (chosen.get(t.id) === agentKey(agent)) button.setAttribute("aria-current", "true");
    button.addEventListener("click", () => {
      chosen.set(t.id, agentKey(agent));
      render();
    });
    item.append(button);
    return item;
  }

  function crew(t) {
    const root = document.createElement("li");
    const head = document.createElement("button");
    head.className = "node";
    head.dataset.key = "session";
    head.textContent = "Session";
    if (!chosen.get(t.id)) head.setAttribute("aria-current", "true");
    head.addEventListener("click", () => {
      chosen.delete(t.id);
      render();
    });
    root.append(head);
    const agents = t.agents || [];
    const lead = agents.find(agent => agent.role === "lead");
    const branches = document.createElement("ul");
    if (!lead) {
      branches.append(...agents.map(agent => agentItem(t, agent)));
    } else {
      const first = agentItem(t, lead);
      const rest = agents.filter(agent => agent !== lead);
      if (rest.length) {
        const nested = document.createElement("ul");
        nested.append(...rest.map(agent => agentItem(t, agent)));
        first.append(nested);
      }
      branches.append(first);
    }
    root.append(branches);
    const tree = el("tree");
    const focus = tree.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    tree.replaceChildren(root);
    focusKey(focus, tree);
  }

  function inspect(t) {
    let agent = (t.agents || []).find(a => agentKey(a) === chosen.get(t.id));
    if (!agent) chosen.delete(t.id);
    crew(t);
    text("tab", "Tab " + t.n + " · " + t.mode + (t.target ? " · Target" : ""));
    text("name", tabName(t));
    text("activity", t.activity);
    el("activity").className = "dot " + t.state;
    const info = [];
    if (t.busy) info.push("Active: " + busyLabel(t, t.busy));
    if (t.side) info.push("Side chat");
    if (t.lane) info.push("Last lane: " + t.lane);
    if (t.total) info.push(t.done + " of " + t.total + " tasks complete");
    if (t.task) info.push(t.task);
    text("detail", info.join(" · ") || "Ready for a message.");
    hidden("progress", !t.total);
    el("progress").max = t.total || 1;
    el("progress").value = t.done || 0;
    const usage = [["Run", t.run_usage], ["Session", t.session_usage]].filter(row => row[1]);
    hidden("usage", !usage.length);
    el("usage").replaceChildren(...usage.flatMap(row => pair(...row)));
    hidden("question", !t.question && !t.plan);
    text("question", t.question || t.proposal || "");
    hidden("target", t.target);
    hidden("notice", t.target);
    hidden("report", !t.target);
    hidden("stop", !t.target || !t.busy);
    hidden("go", !t.target || !t.proposal || !!t.question);
    text("destination", t.target ? "Send to tab " + t.n + " · " + tabName(t) : "Make this session the target to write to it");
    el("text").disabled = !t.target;
    for (const button of el("send").querySelectorAll("button")) button.disabled = !t.target;
    showPictures();
    showAgent(t, agent);
  }

  function render() {
    const t = tabs.find(t => t.id === selected);
    hidden("workspace", !t);
    hidden("new", !t);
    hidden("settings", !t);
    if (!t) return;
    const waiting = tabs.filter(t => t.waiting);
    const working = tabs.filter(t => t.working);
    text("working", working.length + " working");
    text("waiting", waiting.length + (waiting.length === 1 ? " needs input" : " need input"));
    text("resting", (tabs.length - waiting.length - working.length) + " resting");
    document.title = (waiting.length ? "● " + waiting.length + " waiting · " : "") + "onerig";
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
      feedLines.length = 0;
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
      feedLines.push(message.text);
      if (feedLines.length > 200) feedLines.shift();
      after = message.n;
    }
    refreshFeed();
    if (el("config").open && (data.messages.length || view !== data.view)) {
      if (data.messages.length) text("configNote", data.messages.at(-1).text);
      showSettings();
    }
    if (view === data.view) return;
    for (const id of drafts.keys()) {
      if (!data.village.some(t => t.id === id)) drafts.delete(id);
    }
    for (const id of pictures.keys()) {
      if (!data.village.some(t => t.id === id)) pictures.delete(id);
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

  // The answer of a read-only address, or an error to show in its place.
  async function get(url) {
    try {
      const response = await fetch(url, {credentials:"same-origin"});
      if (response.status === 401) showPairing();
      return await response.json();
    } catch {
      return {error:"Could not reach onerig. Try again."};
    }
  }

  function diffLine(line) {
    const row = document.createElement("div");
    const number = document.createElement("span");
    const code = document.createElement("code");
    row.className = "line " + line.kind;
    number.textContent = line.number ?? "";
    code.textContent = line.text;
    row.append(number, code);
    return row;
  }

  async function showDiff() {
    const id = diffTab, task = el("diffTask").value;
    text("diffTitle", "Loading…");
    el("diffLines").replaceChildren();
    const data = await get("/diff?tab=" + encodeURIComponent(id) + (task && "&task=" + task));
    if (id !== diffTab || task !== el("diffTask").value) return;
    text("diffTitle", data.title?.trim() || "Diff");
    const lines = data.lines || [{kind:"note", text:data.error}];
    el("diffLines").replaceChildren(...lines.map(diffLine));
  }

  function openDiff(t) {
    diffTab = t.id;
    const names = ["Task in progress"];
    for (let n = 1; n <= t.done; n++) names.push("Task " + n);
    el("diffTask").replaceChildren(...names.map((name, n) => new Option(name, n || "")));
    el("diff").showModal();
    showDiff();
  }

  const laneOf = setting => /^lanes\.([^.]+)\./.exec(setting.key)?.[1];

  // The rows of the settings form; a lane's fold under its name.
  function settingRows(settings) {
    const rows = settings.filter(setting => !laneOf(setting)).map(settingRow);
    for (const lane of new Set(settings.map(laneOf).filter(Boolean))) {
      const fold = document.createElement("details");
      const name = document.createElement("summary");
      name.textContent = "lane " + lane;
      fold.append(name, ...settings.filter(setting => laneOf(setting) === lane).map(settingRow));
      rows.push(fold);
    }
    return rows;
  }

  // One row of the settings form; a change is sent as the command it stands for.
  function settingRow(setting) {
    const row = document.createElement("div");
    const label = document.createElement("label");
    const help = document.createElement("small");
    const reset = document.createElement("button");
    const control = document.createElement(setting.choices.length ? "select" : "input");
    row.className = "setting";
    control.id = "set-" + setting.key;
    control.dataset.key = setting.key;
    help.id = control.id + "-help";
    control.setAttribute("aria-describedby", help.id);
    label.htmlFor = control.id;
    label.textContent = laneOf(setting) ? setting.key.split(".").pop() : setting.key;
    help.textContent = setting.help;
    reset.textContent = "Default";
    reset.setAttribute("aria-label", "Set " + setting.key + " to its default");
    if (setting.choices.length) {
      control.replaceChildren(...setting.choices.map(choice => new Option(choice)));
    } else {
      control.placeholder = "not set";
      control.autocomplete = "off";
      if (["whole", "decimal"].includes(setting.kind)) control.inputMode = "decimal";
    }
    const change = value => saveSetting(setting.key, value);
    control.addEventListener("change", () => change(control.value.trim() || "default"));
    reset.addEventListener("click", () => change("default"));
    row.append(label, control, reset, help);
    return row;
  }

  async function saveSetting(key, value) {
    text("configNote", "Saving " + key + "…");
    if (!await send("/settings " + key + " " + value)) {
      text("configNote", "Not sent. Check the connection and try again.");
    }
  }

  async function showSettings() {
    const data = await get("/settings");
    if (!data.settings) return text("configNote", data.error || "");
    const rows = el("configRows");
    // A lane that came or went, or changed its harness, has other rows.
    if (data.settings.some(setting => !el("set-" + setting.key)) ||
        rows.querySelectorAll("[data-key]").length !== data.settings.length) {
      rows.replaceChildren(...settingRows(data.settings));
    }
    for (const setting of data.settings) {
      const control = el("set-" + setting.key);
      // What is being typed stays until it is sent.
      if (control !== document.activeElement || setting.choices.length) control.value = setting.value;
    }
  }

  function showPictures() {
    const id = tabs.find(t => t.target)?.id;
    const attached = pictures.get(id) || [];
    hidden("pictures", !attached.length);
    el("text").required = !attached.length;
    el("pictures").replaceChildren(...attached.map(picture => {
      const item = document.createElement("li");
      const remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = picture.label + " ×";
      remove.setAttribute("aria-label", "Remove " + picture.label);
      remove.addEventListener("click", () => {
        pictures.set(id, pictures.get(id).filter(other => other !== picture));
        showPictures();
      });
      item.append(remove);
      return item;
    }));
  }

  async function attach(files) {
    const id = tabs.find(t => t.target)?.id;
    if (!id) return;
    hidden("sendNote", true);
    for (const file of files) {
      let answer;
      try {
        const response = await fetch("/image?tab=" + encodeURIComponent(id),
          {method:"POST", credentials:"same-origin", body:file});
        if (response.status === 401) return showPairing();
        answer = response.status === 413 ? {error:"it is over 10 MB"} : await response.json();
      } catch {
        answer = {error:"the upload failed"};
      }
      if (answer.name) {
        pictures.set(id, [...pictures.get(id) || [], {name:answer.name, label:file.name || "image"}]);
      } else {
        text("sendNote", (file.name || "Image") + " was not attached: " + answer.error);
        hidden("sendNote", false);
      }
      showPictures();
    }
  }

  async function send(line, images = []) {
    if (!online) return false;
    const change = line.trim().match(/^\/tab\s+(\d+)$/);
    const expected = change ? tabs[Number(change[1])-1] : tabs.find(t => t.target);
    if (!expected) {
      text("status", "No such tab");
      return false;
    }
    try {
      const response = await post("/send", {text:line, expected:expected.id, images});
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

  let resizeTimer = 0;
  window.addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      if (list || !tabs.length) return;
      if (villageColumns(el("land").clientWidth) !== layout?.columns) showMap();
    }, 150);
  });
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
    const attached = pictures.get(id) || [];
    if (!line.trim() && !attached.length) return;
    if (!await send(line, attached.map(picture => picture.name))) return;
    hidden("sendNote", true);
    pictures.set(id, (pictures.get(id) || []).filter(picture => !attached.includes(picture)));
    showPictures();
    if (id === selected && input.value === line) {
      input.value = "";
      sizePrompt();
    }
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
  el("showDiff").addEventListener("click", () => openDiff(current()));
  el("diffTask").addEventListener("change", showDiff);
  el("diffClose").addEventListener("click", () => el("diff").close());
  el("settings").addEventListener("click", () => {
    text("configNote", "");
    el("config").showModal();
    showSettings();
  });
  el("configClose").addEventListener("click", () => el("config").close());
  el("attach").addEventListener("click", () => el("file").click());
  el("file").addEventListener("change", async () => {
    const files = [...el("file").files];
    el("file").value = "";
    await attach(files);
  });
  el("text").addEventListener("input", sizePrompt);
  el("text").addEventListener("keydown", event => {
    if (event.key !== "Enter" || event.isComposing) return;
    if (event.shiftKey || event.ctrlKey || event.altKey || event.metaKey) return;
    event.preventDefault();
    el("send").requestSubmit();
  });
  el("text").addEventListener("paste", event => {
    const files = [...event.clipboardData.files].filter(file => file.type.startsWith("image/"));
    if (!files.length) return;
    event.preventDefault();
    attach(files);
  });
  el("stop").addEventListener("click", () => {
    if (confirm("Stop work in " + tabName(current()) + "?")) send("/stop");
  });
  el("go").addEventListener("click", () => send("/go " + current().plan));
  el("map").addEventListener("click", () => { list = false; showMap(); });
  el("list").addEventListener("click", () => { list = true; showMap(); });
  el("waiting").addEventListener("click", () => el("inbox").scrollIntoView({block:"nearest"}));
  // A control names its own key in aria-keyshortcuts, and the page shows it
  // there. Approving and stopping have none: a stray key must not do either.
  document.addEventListener("keydown", event => {
    if (event.ctrlKey || event.altKey || event.metaKey) return;
    if (document.querySelector("dialog[open]")) return;
    if (event.target.closest("input, select, textarea")) {
      if (event.key === "Escape") event.target.blur();
      return;
    }
    const tab = tabs[event.key - 1];
    if (tab) return pick(tab.id, true);
    if (!/^[a-z/]$/.test(event.key)) return;
    const control = document.querySelector('[aria-keyshortcuts~="' + event.key + '"]');
    if (!control || control.disabled || !control.offsetParent || control.closest("[inert]")) return;
    // The slash is typed as well: it starts the command.
    if (event.key !== "/") event.preventDefault();
    if (control === el("text")) control.focus();
    else control.click();
  });
  poll();
})();
