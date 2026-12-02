# Remote control from a phone (build steps 26 and 26b)

Draft 2, 2026-12-02, after a security review and an implementation-readiness
review of draft 1 (section 5 lists what changed). The owner's decisions:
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
| `/btw <question>` | the target tab's `/btw` |
| `@<lane> <task>` | the target tab's `@<lane>`, only for a lane listed in `remote.toml` `lanes`; otherwise "@<lane> is not open to remote control" |
| plain text (not starting with `/` or `@`) | a message to the planner in the target tab |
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

## 3. Step 26b: a local web page (outline)

To be designed in full after step 26 is in use. The rules it must keep:

- `listen` in `remote.toml` `[web]`, with no default. Only a loopback
  address or one in Tailscale's range (100.64.0.0/10, fd7a:115c:a1e0::/48)
  is accepted unless the owner also sets `allow_any_address = true`.
- Every request checks `Host` against the listen address and, for requests
  that change something, `Origin`, against DNS rebinding and cross-site
  requests.
- Pairing: a one-time code shown on the screen, valid five minutes, three
  tries; the phone gets a random session cookie (`HttpOnly`, `Secure` when
  served over HTTPS, `SameSite=Strict`); only its hash is kept, in a file of
  mode 0600 under the data home; `/remote unpair` revokes every cookie.
- The same allowlist, `/go <id>`, lane list and outbound filter as step 26,
  through the same channels.

## 4. Build order

| Step | Content |
|---|---|
| 26 | Section 2 |
| 26b | Section 3, after its own full design and review |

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
