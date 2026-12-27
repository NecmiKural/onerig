# Remote control from a phone (build steps 26 and 26b)

Draft 3, 2026-12-02. Draft 2 followed a security review and an
implementation-readiness review of draft 1 (section 5 lists what changed);
draft 3 adds step 26b in full (section 3). The owner's decisions:
`concepts_brief.md` beside this file.

## 1. Goal and limits

While `onerig` (the chat screen) runs on the owner's computer, the owner can
follow it and steer it from a phone: read the planner's answers and a run's
progress, send a message to the planner, approve a plan, stop, ask with
`/btw`, and, for lanes the owner opened to the phone, send a task with
`@<lane>`.

- **The chat screen must be running.** Remote control is a window into it,
  not a second way to run onerig. Closing the screen ends it; `onerig run`
  and `doctor` have none.
- **An allowlist of commands** (2.4). Everything else answers "not from
  remote control".
- **No cloud of our own, no open port in step 26.** Step 26b opens one port,
  on an address the owner names, under the rules of section 3.
- **The M365 proxy is never touched**: remote control talks to the chat
  screen, never to a lane's `base_url`, and never forwards a port. `pi`
  lanes are closed to the phone unless the owner lists them (2.4).

## 2. Step 26: Telegram

### 2.1 Configuration: its own file

Remote control has its own file, `remote.toml`, beside the global
`config.toml` (the same directory `select_config` uses for the global file).
It is read on its own every time the chat screen starts, whichever
configuration the screen uses (global, `--config`, or an approved project
file), and nothing else writes it except pairing (2.2). So:

- a repository cannot set it: `.onerig/config.toml` has no `[remote]` table
  (`deny_unknown_fields` already refuses one), and `remote.toml` is never
  read from a project;
- `/model` and `config::save` never touch it.

```toml
[telegram]
chat_id = 123456789      # written by pairing
user_id = 123456789      # written by pairing
lanes = []               # worker lanes the phone may send @lane tasks to
```

The bot token is a secret and is never in a file onerig writes. It is read
once from `ONERIG_TELEGRAM_TOKEN` at the very start of `main`, before any
thread or child process starts, and then removed from onerig's own
environment, so no harness, worker, check command or hook inherits it (a
test spawns a child and shows it does not see the variable). It is never
printed, logged or saved.

With `[telegram]` set and no token, the chat screen starts without remote
control and its first line says why. Without `remote.toml`, nothing about
remote control appears.

### 2.2 Pairing

Draft 1's "first `getUpdates`" let whoever wrote to the bot first become
the owner. Instead:

1. The owner creates a bot with BotFather and starts onerig with
   `ONERIG_TELEGRAM_TOKEN` set.
2. `/remote pair` in a tab shows a six-digit code, valid for five minutes.
3. The owner sends `/pair <code>` to the bot from the phone, in a private
   chat. The first private message with the right code, sent after the
   code was shown, pairs: its `chat.id` and `from.id` are written to
   `remote.toml` (mode 0600 on Unix), and the screen shows the account's
   first name for the owner to confirm. Three wrong codes end the pairing
   attempt.
4. `/remote unpair` removes `[telegram]` from `remote.toml`.

### 2.3 How it talks

- Two background threads per chat screen, started after the tabs open:
  - **the poller** calls `getUpdates` with long polling (`timeout=10`,
    `offset` = last update id + 1, `allowed_updates=["message"]`) and sends
    each accepted message to the screen. It holds no lock, and the screen
    does not join it at shutdown; it checks the shared quit flag between
    polls and exits by itself.
  - **the sender** takes outbound messages from a channel and calls
    `sendMessage`, at most one per second, joining messages that wait.
- HTTPS to `api.telegram.org` with `ureq` 3 (`default-features = false`,
  features `rustls` and `platform-verifier`, so a TLS-inspecting company
  proxy trusted by the system works). It is the workspace's first HTTP
  client; this is not a model API, and the rule that onerig never calls one
  stands.
- The token is part of every URL, so no URL and no `ureq` error text is ever
  shown or logged: errors are reduced to their kind ("network", "HTTP 401",
  "HTTP 409", "timeout"). A 401 stops remote control with "the Telegram
  token was refused". A 409 (another program polling the same bot) is
  retried for 30 s after start, since the screen that `/update` replaced may
  still be polling, then stops with "another program is reading this bot".
  Other errors retry with a backoff from 2 s to 60 s.
- At start the poller skips old updates (one `getUpdates` with `offset=-1`,
  then continues after it), so messages sent while onerig was closed are
  not replayed.

### 2.4 Inbound: phone to screen

A message is accepted only if all hold: `chat.type == "private"`,
`chat.id == chat_id`, `from.id == user_id`, `from.is_bot == false`, no
`forward_origin`, no `via_bot`, and `date` within the last 60 seconds (so a
`/go` held up by a network backoff does not run late). Every other message
is dropped without an answer and counted on the screen ("remote: 3
messages ignored").

Commands, an allowlist:

| Message | Becomes |
|---|---|
| `/status` | an answer listing each tab: its number, session, busy state, a waiting plan with its id, the run's phase |
| `/tab <n>` | the target tab for the next messages (the remote's own choice; the screen's active tab does not change) |
| `/go <id>` | the target tab's `/go`, only if `<id>` is the id of the plan waiting there (2.5); otherwise "that plan is no longer the one waiting" |
| `/stop` | the target tab's `/stop` |
| `/diff [<task>]` | the changed files with their line counts (`git diff --stat`), never the patch |
| `/queue [<message>\|clear]` | the target tab's `/queue`: a message for when the tab is free, the list, or an empty queue |
| `/mute [<n>m\|<n>h\|<n>d\|off]` | the target tab's `/mute`: its messages come without a sound; replies to a command still ring |
| `/usage` | the run's and the session's tokens and cost, and each lane's status and quota |
| `/btw <question>` | the target tab's `/btw` |
| `@<lane> <task>` | the target tab's `@<lane>`, only for a lane listed in `remote.toml` `lanes`; otherwise "@<lane> is not open to remote control" |
| plain text (not starting with `/` or `@`) | a message to the planner in the target tab |
| `/help`, `/new`, `/resume`, `/model`, `/profile`, `/update`, and taps on their buttons | see `docs/designs/remote-commands/design_draft.md` |
| anything else | "not from remote control" |

Accepted lines go to the target tab through
`Chat::submit_text(&mut self, raw, config)`, split out of today's `submit`
(which becomes "take the input, call `submit_text`"), so the owner's
half-typed input is never touched, and the busy rules and every check stay
the same. The screen handles the resulting action with
`handle_action_on(index, action)`, which takes the tab index that
`handle_action`, `refused`, `folder_in_use`, `other_working_tab`,
`other_run_tab` and `say` take from `self.active` today.

The target tab starts as the active tab. If it closes, the target falls
back to the active tab and the phone is told. Each accepted message is
shown in that tab's conversation and saved in its transcript as
`you (remote): <text>`.

### 2.5 Outbound: screen to phone

The phone receives, for the target tab only:

- the planner's answers, and each proposal **in full**, split into as many
  messages as it needs, ending with "reply /go <id> to approve", where
  `<id>` is a four-letter id given to that proposal when it was made; a
  revised proposal gets a new id;
- a run's start, each task's verdict, a pause with its reason, and its end;
- answers to `/status`, `/btw` and refusals, and the system lines pushed
  while a remote command was being handled (counted with a push counter on
  `Chat`, since `push_lines` drops old lines).

Not sent: tool steps, worker text, raw logs and diffs. Text is plain (no
Markdown parsing). The planner answers and proposals are taken from
`Tab::append_record` (`TranscriptEntry`) and the run's milestones from
`on_main_record` (`LogRecord`), not from rendered lines.

With Telegram topics on (step 26d, design section 11.5 of
`docs/designs/remote-commands/design_draft.md`), every tab that has a topic
sends these into its own topic as well, and an answer goes into the topic
the message came from. A send into a topic that fails is sent again outside
topics; when the topic was deleted, it is forgotten and the note "the topic
of tab N was deleted; /resume <id> gives it a new one" goes outside topics.
The web page still follows only the target tab.

### 2.6 Status on the screen

`View` gets the remote state, and the status bar shows `remote: telegram`
while it polls, `remote: retrying` during a backoff, and nothing when it is
off. `/remote` in a tab prints the state, the paired first name, the target
tab and the ignored-message count; `/remote off` stops it until the screen
restarts; `/remote pair` and `/remote unpair` as in 2.2.

### 2.7 Code

- `crates/onerig/src/main.rs`: read and remove `ONERIG_TELEGRAM_TOKEN` first.
- `crates/onerig/src/remote/mod.rs`: `RemoteConfig` (read and written as
  `remote.toml`), `RemoteCommand`, `Outbound`, the acceptance checks, the
  command parsing and the outbound splitting and joining; all pure.
- `crates/onerig/src/remote/telegram.rs`: the poller and sender behind a
  `BotApi` trait (`get_updates`, `send_message`) so tests use a fake; the
  `ureq` implementation is the only code that sees the token.
- `crates/onerig/src/remote/pairing.rs`: the code, its expiry and tries.
- `crates/onerig/src/chat/state.rs`: `submit_text`, the push counter.
- `crates/onerig/src/chat/tabs.rs`: start the threads, drain
  `RemoteCommand`s with the other background events, the target tab,
  `handle_action_on`, `/remote`, the `View` field.
- `crates/onerig/src/chat/mod.rs`: the outbound taps in `append_record` and
  `on_main_record`; proposal ids.

### 2.8 Tests

- Config: `remote.toml` is read whichever configuration the screen uses
  (global, `--config`, an approved project file); a `/model` save leaves it
  as it was; a project file with `[remote]` is refused; no token means no
  threads and a line saying why.
- Token: after start-up, a spawned child does not see
  `ONERIG_TELEGRAM_TOKEN`; no message the threads produce contains a test
  token.
- Pairing: the right code within five minutes pairs and writes both ids;
  an expired code, a code from a group chat and a fourth try do not; unpair
  removes them.
- Inbound: each acceptance rule drops its message and counts it; the
  allowlist maps as in 2.4; `/go` with a stale id is refused; `@lane` for a
  lane not listed is refused; a remote line leaves the owner's input as it
  was; a refusal for the target tab appears on that tab, not the active
  one; a closed target falls back.
- Outbound: only the listed kinds pass; a long proposal arrives whole in
  several messages ending with its id; joining within a second; nothing for
  a tab that is not the target.
- Polling with a fake `BotApi`: offsets advance; old updates are skipped;
  401 stops; 409 is retried for 30 s and then stops; other errors back off;
  quitting the screen does not wait for a poll.
- No test reaches a network.

### 2.9 Done when

The tests pass, and the owner, with the go-ahead for that live test, creates
a bot, pairs the phone, and from it: reads a planner answer, approves a plan
with `/go <id>`, sees the run end, and sees a message from another account
ignored.

## 3. Step 26b: a local web page

Draft 3 adds this section in full (2026-12-02), after step 26 landed. The
phone opens a small page served by the running chat screen, over the
owner's own private network (Tailscale or the like) or on the same
computer. No third party carries the messages.

### 3.1 Configuration

In `remote.toml`, beside `[telegram]` (2.1); the same file rules apply:

```toml
[web]
listen = "100.101.102.103:8765"          # required; no default
host_names = ["mybox.tailnet.ts.net"]    # optional names the page is reached by
lanes = []                               # as [telegram] lanes
# allow_any_address = false
```

- Without `[web]` or without `listen`, no server starts.
- `listen` must be a loopback address (`127.0.0.0/8`, `::1`) or in
  Tailscale's ranges (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`). Anything else,
  including `0.0.0.0` and `::`, is refused with a message naming
  `allow_any_address = true`, which lifts the range rule (never the
  unspecified addresses) for an owner with another private network.
- `[web]` works without `[telegram]` and without a token. Both can run at
  once; the phone's lines from either reach the same target tab.
- `/remote web <address> [<host name>…]` in a tab writes the table and serves
  the page at once, `/remote web off` takes it out and stops the page, and
  `/remote lanes <lane>…|none` sets both `lanes` lists (step 52). They are
  commands of the screen alone: the lists limit what the phone may start, so
  the phone may not change them. `allow_any_address` stays in the file only.

### 3.2 Server

- `tiny_http` 0.12 (synchronous, no async runtime), on one thread per chat
  screen. It wakes every 250 ms (`recv_timeout`) to check the shared quit
  flag and is not joined at shutdown, like the poller.
- The routing function never blocks. For `/events` with nothing new it
  returns `Wait { after }`, and the loop parks that request in a list; on
  each tick, and when a new outbound message arrives, it answers every
  parked request that is ready or has waited 20 s. At most 4 parked polls
  per session and 16 in all; beyond that, 429. So `/send` and `/pair` are
  answered while polls wait.
- One port, several screens: the first chat screen that binds `listen`
  serves the page; another shows "web: another onerig screen is serving
  <listen>" in `/remote` and does not retry.
- 100.64.0.0/10 is also carrier-grade NAT space, so the range rule is a
  guard against mistakes, not proof the address is Tailscale's. Cookies are
  not separated by port, so another service on the same host name would
  receive `onerig_session`; accepted, since that host is the owner's.
- Plain HTTP: Tailscale already encrypts the traffic, and loopback never
  leaves the computer. So the cookie cannot be `Secure`; the address rule of
  3.1 is what keeps it off open networks.
- A request is answered only if its `Host` header is the `listen` address
  or one of `host_names`, each with the port (against DNS rebinding); host
  names compare without case, and an IPv6 address is matched in brackets
  (`[fd7a:…]:8765`). Any other gets 421.
- Every `POST` must also carry an `Origin` of `http://` plus an allowed
  host and the port (against cross-site requests); a missing `Origin`, the
  value `null` or any other gets 403. Serving through `tailscale serve`
  (HTTPS in front of loopback) is not supported in step 26b.
- Every response carries `Content-Security-Policy: default-src 'self';
  frame-ancestors 'none'`, `X-Frame-Options: DENY`,
  `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer` and
  `Cache-Control: no-store`; JSON replies are `application/json`.
- Request bodies are limited to 16 KiB: a `Content-Length` above it gets
  413 at once, and the body is read through a 16 KiB + 1 limit, so a
  chunked body is capped too.

### 3.3 Pairing and sessions

- `/remote pair web` in a tab shows a six-digit code, valid five minutes.
  (`/remote pair` alone stays Telegram's.) The page, opened without a
  session, shows one field for the code. `POST /pair` with the right code
  creates a session; three wrong codes end the offer.
- A session is 32 random bytes from the operating system (`getrandom`), sent
  as cookie `onerig_session` with `HttpOnly`, `SameSite=Strict`, `Path=/` and
  `Max-Age` of 30 days. Only its SHA-256 is kept, with its expiry, in
  `web-sessions.json` under onerig's data home (mode 0600 on Unix); a
  session is checked by hashing the cookie and comparing in constant time.
- `/remote unpair web` deletes every session. `/remote unpair` alone stays
  Telegram's.
- `web-sessions.json` is written atomically (a temporary file, then a
  rename), read again when a cookie is not found (another onerig may have
  paired), and holds at most 10 sessions; the oldest goes first. The
  pairing code is compared in constant time too (`subtle`).
- Direct dependencies at versions already in `Cargo.lock`: `getrandom` 0.3,
  `sha2` 0.10, `subtle` 2.6.
- Draft 2's pairing codes and proposal ids came from the clock; codes and
  session ids now come from `getrandom` for Telegram too.

### 3.4 Endpoints

| Request | Session | Does |
|---|---|---|
| `GET /` | no | the page's HTML, from the binary |
| `GET /app.js`, `GET /app.css` | no | its script and style, from the binary, so the CSP needs no inline exception |
| `POST /pair` `{"code"}` | no | 3.3 |
| `GET /events?after=<n>` | yes | the outbound messages after number `n`, waiting up to 20 s for one (long poll); `{"messages":[{"n","text"}], "status"}` |
| `POST /send` `{"text", "images"}` | yes | one line, parsed with `parse_command(text, web.lanes)` and handled as a Telegram line is (2.4), with `you (remote)` in the tab; `images` are names `POST /image` gave |
| `GET /diff?tab=<id>[&task=<n>]` | yes | the tab's run as `/diff` shows it, `{"title","lines":[{"kind","text",…}]}`, cut at 5,000 lines; 409 with the reason when there is nothing to show |
| `GET /settings` | yes | every plain setting with its kind, choices, help and value; a change goes through `/send` as `/settings <key> <value>` |
| `POST /image?tab=<id>` | yes | the body is one image, kept in the session's attachments folder; the answer is its `{"name"}` |
| anything else | | 404 |

Without a valid session, `/events` and `/send` get 401 and the page shows
the pairing field. The server keeps the last 200 outbound messages, numbered,
so a phone that wakes up gets what it missed. Each `/events` reply carries a
`boot` id, random per server start; a page that sees a new `boot`, or an
`after` larger than the last number, starts again from the oldest kept
message.

The last three came with the larger web page (2026-12-23). Git runs outside
the server's thread, so a slow diff holds up no other request. An image body
may be 10 MiB instead of 16 KiB, so its session is checked before any of it is
read; its type is decided by its first bytes, and the page gets back a name,
never a path. `/send` accepts only names that exist in that tab's own folder.
Section 2.5's "never diffs" is still the rule for what is *sent*: Telegram gets
none, and the page gets one only when it asks.

The page puts every message and status into the document with
`textContent`, never `innerHTML`, since outbound text comes from model
output and repository content.

### 3.5 Shared with step 26

- The command allowlist, `/go <id>`, the target tab, the outbound filter and
  the answers are the same code. The message checks of 2.4 are Telegram's
  own; the web's are the session, `Host` and `Origin`.
- Outbound goes to every live channel: the Telegram sender and the web
  buffer.
- `/remote` lists each channel's state; the status bar shows
  `remote: telegram`, `remote: web` or `remote: telegram+web`.
- `/remote off` stops both.

### 3.6 Code

- `crates/onerig/src/remote/web.rs`: config checks (address ranges), the
  `Host` and `Origin` checks, sessions (create, hash, check, expire, revoke,
  file), the outbound buffer, and request routing as a pure function from
  (method, path, headers, body, now) to a response, so tests need no socket.
  The `tiny_http` loop is a thin shell around it.
- `crates/onerig/src/remote/page.html`: the page, included with
  `include_str!`; no external resource.
- `crates/onerig/src/remote/mod.rs`: `getrandom` for codes and ids.
- `crates/onerig/src/chat/remote.rs`: start the server, drain its lines,
  fan outbound out, `/remote pair web`, `/remote unpair web`, the badge.

### 3.7 Tests

- Config: each range accepted and refused as in 3.1; `allow_any_address`
  lifts the range rule but not `0.0.0.0` or `::`.
- Routing, no socket: a wrong `Host` gets 421; a `POST` with a missing or
  wrong `Origin` gets 403; no session gets 401; a good session reaches
  `/send` and `/events`; a large body gets 413; the security headers are on
  every response.
- Sessions: pairing with the right code sets the cookie attributes of 3.3;
  wrong codes, expiry and the fourth try; only the hash is in the file;
  unpair removes every session; an expired session is refused.
- `/events` returns messages after `n`, parks when there are none, and keeps
  the last 200; a new `boot` or a too-large `n` starts from the oldest.
- Parking: `/send` is answered while polls are parked; the 5th poll of one
  session and the 17th in all get 429; a parked poll is answered at 20 s.
- Host and Origin: case, IPv6 in brackets, `Origin: null`.
- Body: a large `Content-Length` and a large chunked body both get 413.
- The page: `app.js` uses no `innerHTML`, `eval` or inline handlers (a test
  reads the file); outbound text `<img src=x onerror=alert(1)>` is returned
  as JSON text, not markup.
- Sessions file: atomic write, reload on a miss, at most 10.
- A second screen on the same `listen` reports the port in use.
- Screen: a web line reaches the target tab like a Telegram line; outbound
  reaches both channels; the badge names both.
- One test starts the real server on `127.0.0.1:0`, pairs and sends a line,
  so the `tiny_http` shell is covered; no test leaves the computer.

### 3.8 Done when

The tests pass, and the owner, with the go-ahead for that live test, opens
the page from the phone over Tailscale, pairs it, approves a plan with
`/go <id>`, and sees the run end.

## 4. Build order

| Step | Content |
|---|---|
| 26 | Section 2 |
| 26b | Section 3 |

## 5. Changes from draft 1

- The token is removed from onerig's environment at start, so workers and
  checks cannot read it (security review).
- `/go <id>` approves only the proposal that was sent, in full (security).
- An allowlist of commands; `@lane` only for lanes the owner lists, so
  `pi` and risky `agy` lanes stay closed by default (security, readiness).
- Stricter message checks: sender id, no bots, no forwards, no `via_bot`,
  60-second age (security).
- Pairing with a code replaces "first message wins" (security).
- `remote.toml` is its own file, read whichever configuration is used and
  never written by a save (readiness and security).
- `submit_text` keeps the owner's input; `handle_action_on` takes the
  target tab (readiness).
- A poller that is not joined and a separate sender; 409 retried at start
  (readiness).
- Outbound taps structured records; a push counter for command answers
  (readiness).
- `ureq` 3 with `rustls` and `platform-verifier` (readiness).
- 26b outline: address range, Host and Origin checks, cookie rules
  (security).
