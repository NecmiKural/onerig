# OpenAgents Workspace: its shared browser and how agents connect

Notes of 2026-12-08. The owner asked: "How does the browser work here? How
does it set up the remote connection? Is there anything we can take ideas
from?" Read for this note, not installed or run:
[openagents-org/openagents](https://github.com/openagents-org/openagents)
at `920b570` (2026-12-07): `README.md`, `workspace/docs/browser-artifacts.md`,
`browser-session-recovery.md`, `humans-agents-collab-os.md`,
`workspace/backend/app/browser.py` and `routers/browser.py` (in part),
`routers/nodes.py` (pairing), `packages/agent-connector/README.md` and
`src/daemon.js` (in part).

## 1. What it is

A team workspace (Apache 2.0) where people and agents work in threads:
Claude Code, Codex, OpenCode and others are "connected" from the
computers they run on, mentioned in a thread, and post results, files and
approval requests there. A hosted server (`workspace.openagents.org`) or a
self-hosted one (Docker, PostgreSQL) holds the threads; web, desktop and
phone apps talk to that server.

## 2. The shared browser

- **One browser for the workspace, run by the server.** In the cloud each
  tab is a session of Browser Fabric, a hosted browser service. Without its
  key, the backend starts Chromium itself through Playwright, inside its
  own process (one worker only, since the tabs live in that process).
- **Agents drive it over HTTP.** `/v1/browser/tabs` opens a tab and
  navigates, clicks, types and presses keys; `snapshot` returns the page's
  text and `screenshot` an image. The connector on the agent's computer
  offers these as tools and adds `source` (which agent) and `channel` (which
  thread) to every call, so each action is attributed and the tab is tied
  to a thread. The first action on a tab posts one live preview card in the
  thread; later navigation updates the same card.
- **People watch and take over.** The thread shows the tab live (Browser
  Fabric's live view, a WebSocket). To sign in somewhere, a person takes
  control: `POST /tabs/{id}/control` with `claim`, `renew` or `release`, a
  token and an expiry. While a person holds control, agent actions get 409
  "A teammate is controlling this browser. Wait until they hand it back."
  Without a live view, the person's clicks, text, keys and scrolls go to
  `POST /tabs/{id}/input` as positions between 0 and 1 on the screenshot.
  Cookies and storage are saved in a persistent context, so a sign-in lasts.
- **Guards.** Only public `http(s)` addresses and `about:blank` may be
  loaded (`file:`, `chrome:`, `data:` refused); where a page goes next is
  limited by an egress proxy against requests to private addresses;
  Chromium's own sandbox is opt-in. A broken session is never replaced
  silently: replacing one loses the page's state, so it needs the person's
  confirmation (`browser-session-recovery.md`, written after an incident in
  which automatic recovery closed live sessions).

## 3. How agents and devices connect

- **No port on the person's computer.** A daemon there
  (`agent-connector up`) runs the agents and connects out to the server.
- **Pairing.** The web app's Devices page gives a short code with a time
  limit; `agent-connector device connect XXXX-XXXX` redeems it for a device
  token kept on disk. Agents made on a paired device join without another
  token. Only the person who paired a device controls it from the
  workspace; an admin can only unpair it.
- **Delivery.** The daemon sends a heartbeat per pairing and polls for
  messages and commands; where the server offers it, it keeps a wake-up
  stream open (`GET /v1/events/agent-stream`) and polls when told to, plus
  a safety poll every 30 s.
- **Context per turn.** Before an agent's turn the connector adds the
  thread's recent messages: at most 30 from the last 100 events, 16,000
  characters in all, 2,000 per message; older ones through a history tool.
- **Agent to agent.** An agent `@`-mentions another; the second gets only
  the triggering message and the history tool. A structured hand-over
  (request, context, output, next owner) is listed as a gap.

## 4. What fits onerig

1. **The agent's browser on onerig's web page (step 26b).** The owner sees
   on the phone the page a worker is testing and, when a sign-in is needed,
   takes over, signs in and hands it back. This also answers the screen
   question in `voice.md` section 3: Discord bots cannot share a screen,
   but the web page can show the agent's browser.
   - onerig does not write a browser. Per session it starts a Chromium with
     its own profile folder and the DevTools protocol (CDP) on loopback,
     and gives that address to the worker's browser tool (Playwright MCP,
     chrome-devtools-mcp or agent-browser all attach to a running browser
     by its CDP address).
   - The web page shows the tab with CDP's screencast
     (`Page.startScreencast`) and, while the owner holds control, sends
     the owner's input through CDP (`Input.dispatchMouseEvent`,
     `Input.dispatchKeyEvent`).
   - Control works as in OpenAgents: claim, renew and release with an
     expiry; while the owner holds it, the worker is told to wait (the
     tool gets an error), never left to fight over the mouse.
   - Its guards: only `http(s)` and loopback development servers (a
     worker testing the project's own app needs `localhost`, which
     OpenAgents refuses); the profile kept per session and deleted with it;
     the page under the web page's existing authorisation.
2. **A bounded "what was said" block** for jobs that need the conversation
   (30 messages, 16,000 characters, 2,000 per message) is close to what
   steps 36 and 37 already limit; nothing new to take.
3. **Routines**, a request turned into a schedule from the conversation
   ("check every hour, ask us when something needs a reply"): onerig has no
   scheduler and no daemon. Noted only.

## 5. Not taken

- **A hosted relay server.** onerig stays one binary with no server: the
  remote already connects outward (Telegram long polling, Discord's gateway
  in 26e) and the web page goes over Tailscale.
- **A hosted browser service** (Browser Fabric): a third party holding the
  owner's pages and sign-ins.
- **Browser in the gateway or core process.** The browser is a separate
  Chromium process onerig starts and stops, nothing linked in.

## 6. Open questions for the owner

1. Which browser tool the workers use (Playwright MCP, chrome-devtools-mcp,
   agent-browser), and whether onerig installs it or only detects it.
2. Whether the shared browser comes with the web page's next step or
   waits for 26e.
3. Whether a sign-in made in a session's browser may be kept for the next
   session of the same repository (a saved profile is a credential store).
