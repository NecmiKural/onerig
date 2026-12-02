# Remote control from a phone (build steps 26 and 26b)

Draft 1, 2026-12-02. The owner's decisions: `concepts_brief.md` beside this
file.

## 1. Goal and limits

While `onerig` (the chat screen) runs on the owner's computer, the owner can
follow it and steer it from a phone: read the planner's answers and a run's
progress, send a message to the planner, approve a plan with `/go`, stop
with `/stop`, ask with `/btw`, and send a task to a lane with `@<lane>`.

- **The chat screen must be running.** Remote control is a window into it,
  not a second way to run onerig. Closing the screen ends it; `onerig run`
  and `doctor` have none.
- **Not from a phone:** `/update`, `/quit`, `/close`, `/model`, `/mouse`,
  `/sessions` and anything that changes the configuration. They answer
  "not from remote control". A phone can only do what the owner could type
  into a tab's input, minus these.
- **No cloud of our own, no open port in step 26.** Step 26b opens one port,
  on an address the owner names.
- **The M365 proxy is never touched**: remote control talks to the chat
  screen, never to a lane's `base_url`, and never forwards a port.

## 2. Step 26: Telegram

### 2.1 Configuration

Only in the global configuration; a project's `.onerig/config.toml` with a
`[remote]` table is refused at load ("remote control is set in the global
configuration only"), so a repository cannot send its owner's work to its
own bot.

```toml
[remote.telegram]
chat_id = 123456789   # the owner's own chat with the bot
```

- The bot token is a secret: it is read from the environment variable
  `ONERIG_TELEGRAM_TOKEN` in the shell that starts onerig, never from a file
  onerig writes, and never printed, logged or saved (as `DEEPSEEK_API_KEY`).
- With `[remote.telegram]` set and no token, the chat screen starts without
  remote control and says why on its first line.
- `chat_id` is the owner's private chat id. Only updates from that chat, and
  only from a private chat (`chat.type == "private"`), are read; every other
  update is dropped without an answer, and the screen counts them in one
  quiet line ("remote: 3 messages from others ignored").
- The README says how to get both: BotFather's `/newbot` for the token; the
  chat id from the bot's first `getUpdates` after the owner says hello, which
  `onerig remote telegram-id` prints (it polls once and prints only chat ids
  and first names, never the token).

### 2.2 How it talks

- One background thread per chat screen, started after the tabs open,
  stopped with the screen (the shared quit `Halt`).
- It calls `getUpdates` with long polling (`timeout=25`, `offset` = last
  update id + 1, `allowed_updates=["message"]`), and `sendMessage` for
  answers, over HTTPS to `api.telegram.org` with `ureq` (blocking, rustls; one
  new dependency, no async runtime). This is not a model API; the rule that
  onerig never calls one stands.
- The token is part of every URL, so no URL and no `ureq` error text is ever
  shown or logged: errors are reduced to their kind ("network", "HTTP 401",
  "HTTP 409", "timeout"). A 401 stops remote control with "the Telegram
  token was refused"; a 409 (another program polling the same bot) stops it
  with "another program is reading this bot". Other errors retry with a
  backoff from 2 s to 60 s, shown once in the status line.
- On start it skips old updates (one `getUpdates` with `offset=-1`, then
  continues after it), so messages sent while onerig was closed are not
  replayed.

### 2.3 Inbound: phone to screen

A message from the owner becomes a `RemoteCommand` on a channel the screen
drains with its other background events:

| Message | Becomes |
|---|---|
| `/status` | an answer listing each tab: its number, session, busy state, a waiting plan, the run's phase |
| `/tab <n>` | the target tab for the next messages from the phone (the remote's own choice; it does not switch the screen's active tab) |
| `/go`, `/stop`, `/btw <q>`, `@<lane> <task>`, plain text | given to the target tab exactly as if typed there, through `Chat::submit`'s path, so busy rules, pinning and every check stay the same |
| a refused command (2.1) | "not from remote control" |
| anything else starting with `/` | the tab's own "unknown command" answer |

The target tab starts as the active tab when remote control starts. If it
closes, the target falls back to the active tab and the phone is told.

Each accepted message is shown in the tab's conversation as
`you (remote): <text>`, so the screen shows what came from the phone.

### 2.4 Outbound: screen to phone

The phone receives, for the target tab only:

- the planner's answers and proposals (a proposal ends with "reply /go to
  approve");
- a run's start, each task's verdict, a pause with its reason, and its end;
- the answers to `/status`, `/btw` and refusals;
- system lines that come from a remote command (for example "busy: …").

Not sent: tool steps, worker text, raw logs and diffs. Text is plain (no
Markdown parsing, so nothing is mangled), cut at 3,500 characters with
"… (more on the screen)", and messages are sent at most one per second,
joining lines that arrive together.

The screen pushes these through a `Sender<Outbound>` the remote thread
owns; the chat state gains one hook, called where it already pushes those
lines, that copies a line to the remote when the line belongs to the target
tab and is one of the kinds above.

### 2.5 Status on the screen

The status bar shows `remote: telegram` while it polls, `remote: retrying`
during a backoff, and nothing when it is off. `/remote` in a tab prints the
state, the target tab and the ignored-message count; `/remote off` stops it
until the screen restarts.

### 2.6 Code

- `crates/onerig-core/src/config.rs`: `RemoteConfig { telegram: Option<TelegramConfig { chat_id: i64 }> }`, parsed from
  `[remote.telegram]`; `project_config` refuses `[remote]`.
- `crates/onerig/src/remote/mod.rs`: `RemoteCommand`, `Outbound`, the
  message parsing (2.3) and the outbound filter, cut and joining (2.4); all
  pure.
- `crates/onerig/src/remote/telegram.rs`: the polling thread behind a small
  `BotApi` trait (`get_updates`, `send_message`) so tests use a fake; the
  `ureq` implementation is the only code that sees the token.
- `crates/onerig/src/chat/tabs.rs`: start and stop the thread, drain
  `RemoteCommand`s, keep the target tab, the status bar segment, `/remote`.

### 2.7 Tests

- Config: `[remote.telegram]` parses; a project config with `[remote]` is
  refused; no token means no thread and a line saying why.
- Inbound: updates from another chat id or a group are dropped and counted;
  `/status`, `/tab`, `/go`, `/stop`, `/btw`, `@lane` and plain text map as in
  2.3; refused commands answer "not from remote control"; a message reaches
  the target tab's `submit` path (a fake tab sees the same action as a typed
  line); a closed target falls back.
- Outbound: only the listed kinds pass; the cut at 3,500; joining within a
  second; nothing for a tab that is not the target.
- Polling with a fake `BotApi`: offsets advance; old updates are skipped at
  start; 401 and 409 stop with their messages; other errors back off; no
  error text contains the token (a test token is checked against every
  message the thread produced).
- No test reaches a network.

### 2.8 Done when

The tests pass, and the owner, with the go-ahead for that live test, creates
a bot, sets the token and chat id, and from the phone: reads a planner
answer, approves a plan with `/go`, sees the run end, and sees a message
from another account ignored.

## 3. Step 26b: a local web page (outline)

To be designed in full after step 26 is in use; the outline, so step 26
leaves room for it:

- `[remote.web] listen = "100.x.y.z:8765"`: an address the owner names, such
  as the computer's Tailscale address. No default: without `listen` there is
  no server. `0.0.0.0` and `::` are refused.
- A small page (no build step, served from the binary) with the target
  tab's conversation, an input and the same commands as 2.3, fed by the same
  `RemoteCommand` and `Outbound` channels.
- Pairing: the screen shows a one-time code; the phone enters it once and
  gets a random session cookie kept in onerig's data home. Every request
  without that cookie gets 401.
- Same refusals and the same rule on the M365 proxy.

## 4. Build order

| Step | Content |
|---|---|
| 26 | Section 2 |
| 26b | Section 3, after its own full design and review |
