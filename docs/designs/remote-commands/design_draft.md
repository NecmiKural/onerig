# Design: phone commands with a menu (26c) and topics (26d), draft 3

Brief: `concepts_brief.md` beside this file. Builds on steps 26 and 26b,
`docs/designs/remote/design_draft.md`; "R2.4" and the like point there. Its
rules stay: only the paired private chat is answered, the phone gets an
allowlist, no port is opened, text out is plain.

Draft 2 follows two independent reviews of draft 1 (architecture and
security; implementation readiness). Draft 3 follows a readiness review of
section 11 and its fit with sections 4 and 6. Section 13 lists what
changed.

## 1. What changes for the owner

- Tapping "/" (or the menu button) in the bot's chat lists every phone
  command with a one-line description.
- New commands: `/help`, `/new`, `/resume`, `/model`, `/profile`, `/update`.
- Choices come as buttons under the message. A tap does what typing the
  matching command would do.
- A command picked from the menu without its argument answers with its
  usage or its choices instead of "not from remote control".
- `/update` from the phone or the screen no longer turns remote control off:
  the reopened onerig gets the Telegram token back and tells the phone what
  happened.
- The web page (26b) parses the same commands (`parse_command`), so
  everything here except the buttons and the menu works there as typed
  lines.

## 2. One command table

`remote/mod.rs` gets the one list the menu, `/help` and the parser use:

```rust
pub(crate) struct PhoneCommand {
    pub name: &'static str,        // Telegram's rules: [a-z0-9_], 1-32 chars
    pub usage: &'static str,
    pub description: &'static str, // ASCII only, at most 60 chars
}
pub(crate) const PHONE_COMMANDS: [PhoneCommand; 11] = [ ... ];
```

| name | usage | description |
|---|---|---|
| help | `/help` | list these commands |
| status | `/status` | tabs, busy state, waiting plan, run phase |
| new | `/new` | open a new tab and send messages there |
| resume | `/resume` | open an earlier session in a tab |
| tab | `/tab <n>` | send the next messages to tab n |
| go | `/go <id>` | approve the plan waiting in the target tab |
| stop | `/stop` | stop the target tab's planner or run |
| btw | `/btw <question>` | ask the planner a side question |
| model | `/model` | show or change each role's lane and model |
| profile | `/profile` | list the profiles or switch to one |
| update | `/update` | check for a newer onerig and install it |

`PHONE_COMMANDS` is a slice, and a row goes in with the slice that makes
its command work (12), so the menu and `/help` never offer a command that
is refused. Until slice 3 gives them buttons, a bare `/go` and `/tab`
answer with their usage, as a bare `/btw` does.

A test checks every name against `^[a-z0-9_]{1,32}$` and every description
for length and ASCII (hermes found that BotFather refuses Unicode dashes).
`PhoneCommand` stays apart from the screen's `SlashCommand`
(`chat/state.rs:19`): the two lists differ on purpose.

## 3. The menu

The poller calls `setMyCommands` inside `run_poller`, after its first quit
check and before its skip pass (R2.3), with the table passed in as an
argument (so the fake bot sees it) and the scope
`{"type": "chat", "chat_id": <paired chat>}`, so only the paired chat sees
the menu. `finish_pairing` asks the sender for the same call, so a first
pairing gets the menu at once. Before pairing there is no menu; `/pair` is
typed. A failure is ignored and polling goes on. Telegram keeps the list,
so one call per start keeps it in step with the installed version.

## 4. Buttons

### 4.1 Typed forms first

Every choice has a typed form; a button is only a shortcut to it, and the
web page shows the typed forms as text.

| Choice | Typed form |
|---|---|
| a session | `/resume <session id>` |
| a profile | `/profile <name>` |
| a role | `/model <role>` |
| a provider for a role | `/model <role> <provider>` |
| a model | `/model <role> <provider> <model>` |
| a tab | `/tab <n>` |
| the waiting plan | `/go <id>` |
| installing an update | `/update now` |

`<role>` is `planner`, `reviewer` or `worker` (`RoleSlot`). `<provider>`
is one of:

| Token | `ProviderId` | Roles |
|---|---|---|
| `claude` | `Claude` | all |
| `openai` | `CodexOpenai` | all |
| `deepseek` | `CodexDeepseek` | all |
| `opencode` | `OpenCode` | all |
| `gemini` | `AgyHandover` | worker |

(the roles column follows `providers_for_single_role` and
`providers_for_worker`, `catalog.rs:110-116`). `AgyDirect` has no token:
the phone never accepts Antigravity's vendor terms. `parse_command` returns
`RoleSlot` and `ProviderId` values, not strings.

### 4.2 Offers

A message with buttons is an **offer**: a four-letter id from `getrandom`
(`proposal_id`, `remote/mod.rs:330`), the time it was made, and its choices
as typed lines. `RemoteControl` keeps one offer, the latest (one per
thread in 26d, 11.4). A button's `callback_data` is `"<offer id> <n>"`, `n` counted
from 1 (Telegram allows 64 bytes; a model name alone can be longer, so the
line itself is not sent).

A tap is honoured only when its id is the current offer's, the offer is
under 10 minutes old and `n` is in range. The offer is cleared when:

- a tap is honoured (a double tap cannot save twice, so one `/config undo`
  reverts one change);
- the poller reports `retrying` (a tap held up by a network backoff must
  not run late; R2.4's 60-second rule, which a tap cannot carry since it
  has no date of its own);
- a tab opens or closes (`push_tab`, `close_tab`), since `/tab n` buttons
  would point elsewhere (in 26d only the slot outside topics, 11.4);
- a newer offer replaces it, from the phone or the web.

A tap that is not honoured is answered with the toast "that list is old;
send the command again". An honoured tap is handled exactly as if its
typed line had come in: it goes through `parse_command` and
`handle_remote_command`, and the tab records `you (remote): <typed line>`.

### 4.3 Accepting a tap

`getUpdates` asks for `["message", "callback_query"]`. `accept` returns an
enum, so the compiler forces every caller to tell a tap from a message:

```rust
pub(crate) enum Accepted {
    Message { update_id, chat_id, user_id, first_name, text },
    Tap { update_id, chat_id, user_id, callback_id, data },
}
```

A `callback_query` is accepted when `from.id == user_id`,
`from.is_bot == false`, it has a `message` (one with only
`inline_message_id` is dropped), `message.chat.id == chat_id`,
`message.chat.type == "private"`, and `data` is a string of at most 64
bytes. A dropped tap is counted with the other ignored messages and gets no
answer.

Every accepted tap gets `answerCallbackQuery` with its id (otherwise the
client keeps the button spinning), with the toast when it was not honoured,
also during a raw session (`declining_remote`, `chat/remote.rs:490`), where
the toast says remote control is paused.

### 4.4 Sending buttons

`Outbound` becomes an enum:

```rust
pub(crate) enum Outbound {
    Text { chat_id: i64, text: String },
    Choices { chat_id: i64, text: String, offer: String, labels: Vec<String> },
    Answer { callback_id: String, text: Option<String> },
    Commands { chat_id: i64 },  // setMyCommands for a new pairing (3)
}
```

The sender sends an `Answer` ahead of any queued text and outside the
one-message-a-second pace, merges consecutive `Text` only (R2.5), and
sends `Choices` alone with `reply_markup: {"inline_keyboard": rows}`, two
buttons a row, labels cut to 40 characters; when its text needs splitting,
the keyboard goes on the last part. An offer holds at most 40 choices; the
rest are listed in the text with their typed forms.

A new helper `remote_offer(index, raw, text, choices)` in
`chat/remote.rs` records the remote line, shows the text in the tab, makes
the offer, sends one `Choices` to Telegram and the text with
`<label>: <typed form>` lines to the web page (`push_outbound`). It does
not go through `send_pushed`, so the phone does not get the text twice.

`BotApi` (`telegram.rs:56`) gains `send_message(chat_id, text,
reply_markup: Option<&Value>)`, `answer_callback_query(id, text)` and
`set_my_commands(commands, scope)`; the fake API records them. Every place
that builds or reads `Outbound` changes with it: `OutboundTap::send` and
`send_parts` (`chat/mod.rs:124-153`), the sender, and the test helpers
(`chat/remote.rs:948`, `chat/remote_web.rs:417`, the `telegram.rs` tests).
Both places that build `RemoteControl` (`chat/remote.rs:172` and `:774`)
get the offer field.

## 5. Bare commands from the menu

| Message | Parsed as | Answer |
|---|---|---|
| `/go` | `Go(None)` | a button for the plan waiting in the target tab, or "no plan is waiting in tab N" |
| `/tab` | `Tab(None)` | a button for each tab, the target marked |
| `/btw` | `Refused("usage: /btw <question>")` | that line |
| `/update` | `Update { now: false }` | 6.6 |

This reverses two rules of today's parser, whose tests change: a bare
`/btw` is no longer the plain refusal (`remote/mod.rs:633`), and
`/profile` with or without a name is no longer refused
(`remote/mod.rs:646-664`); `/profile save <name>`, `/config…` and
`/memory…` stay refused.

## 6. The commands

### 6.1 `/help`

The table's usage and description lines, then "plain text goes to the
planner; @<lane> <task> works for the lanes open to remote control".

### 6.2 `/new`

`Screen::new_tab` and `Screen::open_session` (`tabs.rs:504-538`) report
failures on the active tab and return nothing today. Both become
`pub(super) fn …(&mut self, …) -> Result<usize, String>`: the screen's
paths `say` the error and set `active` as now; the remote path records the
line and the answer in the old target tab (as `handle_remote_tab` does),
then sets `remote_target` to the new index, puts `active` back to what it
was (R2.4: the remote does not move the screen), and runs
`refresh_remote_taps` and `sync_web_status`. Answer: "tab 3: new session;
your messages go there now", or the error.

### 6.3 `/resume`

`/resume` offers the 10 newest sessions of the main repository, newest
first. `list_sessions` reads every transcript, so a new
`list_recent_sessions(repo, limit)` in `chat/sessions.rs` stops once it has
`limit` non-empty entries and skips ids that do not match the pattern
below. A label is `<date> <time> <title>` in local time, date first so the
40-character cut takes the title's end, with "(tab N)" for a session
already open. The time comes from the id (UTC); a new pure helper in
onerig-core turns a session id into milliseconds for `local_time_text`
(`store.rs:379`), since `days_from_civil` is private.

`/resume <id>` accepts only `^\d{8}-\d{6}-[0-9a-f]{4}$`, the form
`store::run_id` makes (`store.rs:357`), before any path is built
(`SessionDir::open` joins the id unchecked). Then `open_session(id)` as in
6.2: it returns the index of the tab that has the session open, or opens
it in a new one, and refuses a session another onerig holds; the remote
path targets that tab and puts `active` back.

### 6.4 `/model`

Changes reach the **first lane of the role's chain** only; the fail-over
lanes after it are kept. Effort, thinking, worker chains and gateways stay
on the screen.

**Refusals first.** Every `/model` form that changes something, and
`/profile <name>` and `/update now`, first ask `busy_line(target)`
(`tabs.rs:700`), which covers the target tab's run and `/btw` and every
other tab's work, and answer its text if it has one. Saving while the
target works would replace its runner mid-run, and the run would put the
old one back (`chat/mod.rs:317-318`, `:367-368`). They also refuse while
the target tab has its `/model` picker open ("the model picker is open on
the screen"), since the picker would save over the phone's change.

**Which lanes the phone may change.** `/model <role>` answers "change it
on the screen" unless the role's first lane has a provider in the token
table of 4.1 (`provider_of`, `catalog.rs:144`), is not a command lane, and
has no `base_url`. Pi (Microsoft 365), command, gateway and Antigravity
direct lanes are therefore screen-only.

**Which providers it offers.** Only providers that already have a lane in
`config.lanes` and that the role takes: the phone does not send a
repository to a vendor or CLI the configuration never used.

- `/model` answers each role's chain in `role_chain_summary`'s form
  (`picker.rs:917`), with buttons `planner`, `reviewer`, `worker`.
- `/model <role>` answers the role's first lane and offers the providers
  above.
- `/model <role> <provider>` offers the models by the screen picker's rule
  (`models_for`, `picker.rs:589-602`): the target tab's fetched list when it
  is not empty, otherwise `default_models`. For OpenCode and the
  hand-over it also starts the target tab's fetch (`spawn_model_fetch`) for
  next time; nothing waits on it.
- `/model <role> <provider> <model>` takes the model only from the fetched
  list or `default_models`. It takes effort and ultracode from
  `initial_effort(current: Option<&Lane>) -> (Effort, bool)`, a function
  extracted from the picker's inline rule (`picker.rs:311-314`: the
  current lane's values when it is a Claude lane, else `Medium` and off),
  calls `catalog::set_chain_lane(&mut config, slot, 0, spec)` on a copy of
  the config, and hands `CommandAction::SaveConfig(config, "planner:
  claude claude-opus-4-5 (from remote control)")` to `handle_action_on`.
  That is the screen picker's own save: a revision for `/config undo`, the
  rebuilt lanes, the `saved config:` record. Answer: the saved line and
  "/config undo on the screen reverts it".

### 6.5 `/profile`

`/profile` offers the saved profiles (`config.profiles`), marking the one
equal to the current roles; with none it answers "no saved profiles; save
one on the screen with /profile save <name>". `/profile <name>`, after the
refusals of 6.4, goes through `remote_submit(target, raw, "/profile
<name>")`, the screen's own command and undoable save. A profile may name
lanes the phone could not pick itself (an accepted Antigravity direct
lane, say); that is the owner's saved choice, made on the screen.

### 6.6 `/update`

A command picked from the menu is sent at once, and an update closes the
screen for a minute or more, so `/update` asks first:

- `/update` answers what is known, from the screen's update check
  (`update_note`, `tabs.rs:102`): "onerig 0.2.8; 0.2.9 is out" or
  "onerig 0.2.8; no newer version known", with one button, `/update now`.
- `/update now`, after the refusals of 6.4, runs `request_update(target,
  from_remote: true)`.

**Closing the screen.** `remote_submit` and `handle_remote_command` return
the quit result instead of dropping it (`chat/remote.rs:555`). A `true`
from the remote path sets `Screen.quit_pending`, after `tell_phone` has
queued "updating onerig 0.2.8; back in about a minute"; `apply_frame`
returns `!quit && !self.quit_requested() && !self.quit_pending`
(`tabs.rs:243-249`).

`request_update` (`tabs.rs:887`) takes the tab index, so its refusals
("not installed with cargo install", a `/btw` answering) land in the
target tab and reach the phone through `send_pushed`.
`ChatExit::Update` (`chat/mod.rs:62`) gains `from_remote: bool`; the web
page's `/update now` sets it too.

**Delivering "updating…".** On quit, `run_sender` first sends what is
already queued, within 3 s, then returns (today it returns at once,
`telegram.rs:266-269`). `RemoteControl` keeps the sender's handle as
`sender: Option<JoinHandle<()>>`, and `shutdown` waits for it, polling
`is_finished()` every 50 ms for up to 3 s, only when the exit is an update.
A normal quit still does not join (`quitting_does_not_join_the_remote_threads`,
`chat/remote.rs:1452`).

**The token comes back.** `update::restart_command(exe, sessions, config,
token: Option<&str>)` sets `ONERIG_TELEGRAM_TOKEN` on the restart command
only, never on `install_command`. `finish_chat` passes
`remote::telegram_token()`; both restart calls use it, including the
Windows move-aside path (`update.rs:229`, `:232`). The reopened onerig
reads and removes it at start as before. This also fixes the screen's own
`/update`. The restart `Command` is never printed with `{:?}`, which would
show the variables set on it.

**No wait for Enter.** `install_and_restart` gains `wait_on_failure: bool`
(`!from_remote`) for both `wait_after_failure` calls (`update.rs:226`,
`:238`). `run_install` returns `Option<String>` (the failure line), so a
test can check the decision with the existing `fake_cargo` without stdin.

**The result.** The restart always passes `--updated-from <old version>`,
and `--update-failed` when the install failed (both hidden: `Cli` in
`main.rs:33` gets `#[arg(long = "updated-from", value_name = "VERSION",
hide = true)]` and a hidden bool; `answer_early`, `main.rs:237`, refuses
them with a subcommand as it does `--session`). They reach the screen
through `ChatLaunch` and a new `ChatContext.updated_from` field. A pure
`update::result_line(old, current, failed)` gives one of:

- "updated onerig from 0.2.8 to 0.2.9";
- "onerig 0.2.8 is already the newest";
- "onerig was not updated (cargo failed); run /update on the screen to
  read the error" (the screen's `/update` keeps waiting for Enter).

After `start_remote()` in `Screen::run` (`tabs.rs:142`), the screen `say`s
it in the active tab and sends it to the phone and the web page, adding
"your messages go to tab 1" (after a restart the target is the active tab,
`chat/remote.rs:190`). The screen's own `/update` gets the line too, and
tells the phone "updating…" when remote control is live.

Messages sent to the bot while cargo runs are dropped by the poller's skip
pass (R2.3), as today.

## 7. Safety

- The allowlist grows by six commands, open to the paired Telegram chat and
  to a paired web session alike. Three change things beyond the
  conversation:
  - `/model` and `/profile` save the configuration through the screen's
    save, so each change is a revision `/config undo` reverts; they refuse
    while anything works, change only lanes the phone can fully describe,
    and offer only providers the configuration already uses.
  - `/update now` installs only the published `onerig` crate with the
    screen's own fixed command (the phone gives no version, URL or path),
    after an explicit second step.
- The phone never accepts Antigravity's vendor terms (no `AgyDirect`
  token).
- `/resume` ids are checked by pattern before any path is built.
- A tap passes the same chat, user and bot checks as a message, and only
  the current offer works, cleared on use, on a network backoff and on any
  tab change; offer ids come from `getrandom`, so a forged keyboard cannot
  reach the live offer.
- **The token.** `capture_token` removes it from the live environment, so
  no child (harness, check, cargo) inherits it. Same-user processes can
  still read a process's initial environment for its whole life
  (`/proc/<pid>/environ` on Linux, `ps -E` on macOS); an ordinary start has
  the same exposure, and the restart adds none. R2.1's wording "no harness
  or check can see it" is corrected to "no harness or check inherits it",
  in that design and in the README.
- A remote update can leave onerig waiting at the terminal: at the project
  configuration approval prompt (`main.rs:196-203`), or when the new
  version refuses the configuration. The phone then hears nothing more;
  this is why `/update` asks first.
- Already true today and unchanged: with a project configuration, a save
  rewrites `.onerig/config.toml` and approves the bytes it reads back
  (`chat/mod.rs:493-501`).

## 8. Code

- `crates/onerig/src/remote/mod.rs`: `PHONE_COMMANDS`; `parse_command`
  gains `Help`, `New`, `Resume(Option<String>)`, `Model { role, provider,
  model }` (each an `Option`), `Profile(Option<String>)`, `Update { now }`,
  `Go(Option<String>)`, `Tab(Option<u32>)`; `Accepted` becomes the enum of
  4.3; `Outbound` the enum of 4.4; the `Offer` type with
  `honour(id, n, now)`. All pure.
- `crates/onerig/src/remote/telegram.rs`: `allowed_updates`,
  `set_my_commands` in `run_poller`, `answer_callback_query`,
  `send_message` with `reply_markup`, the sender's enum handling, answers
  first, the drain on quit.
- `crates/onerig/src/chat/remote.rs`: the new commands, `remote_offer`, the
  offer and the sender handle on `RemoteControl`, the tap path in
  `on_remote_update`, returning the quit result, `quit_pending`,
  `wait_for_sender`.
- `crates/onerig/src/chat/tabs.rs`: `new_tab` and `open_session` returning
  `Result<usize, String>`, `request_update(index, from_remote)`, the
  offer clearing in `push_tab` and `close_tab`, `apply_frame`, `shutdown`.
- `crates/onerig/src/chat/sessions.rs`: `list_recent_sessions`.
- `crates/onerig/src/chat/picker.rs`: `initial_effort` extracted.
- `crates/onerig/src/chat/mod.rs`: `ChatExit::Update { sessions,
  from_remote }`, `ChatContext.updated_from`.
- `crates/onerig/src/update.rs`: the token on `restart_command`,
  `--updated-from` and `--update-failed`, `wait_on_failure`, `run_install`
  returning the failure, `result_line`.
- `crates/onerig/src/main.rs`: the hidden arguments, `answer_early`,
  `finish_chat` passing the token and the flag.
- `crates/onerig-core/src/store.rs`: session id to milliseconds.
- `README.md` and `docs/designs/remote/design_draft.md` R2.1: the phone's
  commands; the token wording of 7.

## 9. Tests

Existing tests that change: the bare `/btw` refusal (`remote/mod.rs:633`);
the `/profile` refusals (`remote/mod.rs:646-664`), now `/profile save x`;
the `Accepted` literal (`remote/mod.rs:580-591`); the `ChatExit::Update`
sites (`tabs.rs:1121`, `chat/mod.rs:1540`, `main.rs:1143`); the exact
arguments of `restart_command` (`update.rs:521-547`). The planner fixture
gets a second lane (`chat/mod.rs:1060`) for the chain test.

New tests:

- The table: names and descriptions valid; `/help` lists every entry; the
  fake bot gets `setMyCommands` with the chat scope; its failure does not
  stop polling.
- `parse_command`: each new command and bare form; a bad `/resume` id
  (`../x`, too short, uppercase hex) refused; `/model` with an unknown role
  or provider, or a provider a role does not take, refused.
- `accept`: a tap accepted; one from another user, another chat, a group,
  a bot, without `message`, or with data over 64 bytes dropped; a message
  still comes back as `Accepted::Message`.
- Offers: a current tap honoured once (a second tap is old); an expired
  offer, an out-of-range `n`, a tap after `retrying` and after a tab opens
  all answered "that list is old".
- A tap at screen level (`inject_remote_update`): the line runs, `you
  (remote):` is recorded, the `Answer` is queued first.
- The sender: `Choices` not merged with text, the keyboard on the last
  part of a long message, an `Answer` ahead of queued text, the queue
  drained on quit.
- `remote_offer`: the phone gets one `Choices`, the web page the text with
  every choice's typed form.
- Screen: `/new` targets the new tab and keeps the active one; a failed
  `/resume` tells the phone; `/resume` offers sessions date first and opens
  one; `/model worker opencode <model>` saves a revision and keeps the
  chain's second lane (with `tab.opencode_fetched = true` as
  `tabs.rs:2123` does, so no real `opencode` runs); `/model` refused while
  the target works, while another tab works, while its picker is open, and
  on a command, gateway or pi lane; a provider without a lane is not
  offered; `/profile <name>` switches.
- Update: `/update` asks with a button; `/update now` from the phone sets
  `quit_pending` and `from_remote` and queues "updating…" (with the
  `.crates2.json` fixture, `tabs.rs:1101-1124`); a refused one leaves the
  screen running and tells the phone; `shutdown` waits for the sender only
  on an update exit; `restart_command` sets the token only when given and
  never on `install_command`, on both restart paths; `result_line` for a
  newer, the same and a failed install; `run_install` returns the failure
  without waiting; clap hides `--updated-from` and refuses it with a
  subcommand.

## 10. The owner's live check

1. Tap "/" in the bot's chat: the eleven commands show with descriptions.
2. `/help`; `/new` (a new tab on the screen, the active tab unchanged);
   `/resume` and a tap on a session.
3. `/model`, tap `worker`, a provider, a model: the screen shows "saved
   config"; `/config undo` on the screen reverts it.
4. `/profile` and a tap, with at least one saved profile.
5. `/update`, then the `/update now` button: the phone hears "updating…",
   then the result line, and later messages still reach the screen.

## 11. Topics: one topic, one session (step 26d)

The owner's follow-up (brief item 10): in the private chat with the bot,
each Telegram topic is one onerig session, so switching topics switches
sessions. Built after 26c, on its offers and commands.

Telegram facts used, checked against the Bot API page:

- `Message.message_thread_id` with `is_topic_message: true` for a message
  in a topic of a private chat with the bot (9.3); `sendMessage` takes
  `message_thread_id` only in "private chats of bots with forum topic mode
  enabled".
- `createForumTopic(chat_id, name)` works in a private chat (9.4); the name
  is 1-128 characters; it returns a `ForumTopic` with its
  `message_thread_id`. `editForumTopic` works there too.
- The service message `forum_topic_created { name, icon_color,
  is_name_implicit }`. There is no service message for a deleted topic, and
  no call that lists a chat's topics.
- `getMe` returns `has_topics_enabled` and `allows_users_to_create_topics`;
  `setMySettings { has_topics_enabled, allows_users_to_create_topics,
  has_topic_sidebar, callback_query_mode }` changes only the fields given
  (10.5).
- A topic link `https://t.me/<bot username>/<message_thread_id>` (10.4).

Two behaviours are **assumptions** the page does not state, probed with the
real bot before slice 7 is built (11.9, step 0):

- **A1.** With topic mode on, the owner can still write in the chat outside
  topics, and a send without `message_thread_id` lands there.
- **A2.** A send into a topic the owner deleted fails with HTTP 400 and the
  description "message thread not found".

If A1 is false (a message outside topics arrives in a new, implicitly named
topic), the "not mapped" row of 11.3 covers it, the chat outside topics
never occurs, and the bot renames such a topic "session N" with
`editForumTopic` once it is mapped. If A2 is false, the deleted-topic
fallback of 11.5 uses whatever the probe shows and nothing else unmaps a
topic.

**Probe result (2026-12-04, the owner with the real bot, Threaded Mode and
Sidebar Mode on).** A1 is false: in Telegram Web and in the phone app a
message written in "All Messages" opens a new topic named after its text,
so the owner never writes outside topics; a send without
`message_thread_id` shows only under "All Messages", in no topic. A2
holds: a send into a live topic returned `ok`, and after `deleteForumTopic`
the same send returned HTTP 400 with the description "Bad Request: message
thread not found".

### 11.1 Turning it on, and results from the bot

- `/remote topics on` on the screen (the owner is there) queues
  `Outbound::Settings { topics: true }`; the sender calls `setMySettings`
  with `has_topics_enabled`, `allows_users_to_create_topics` and
  `has_topic_sidebar` all `true` and `callback_query_mode: "default"`
  (so taps keep their `message`, which 4.3 needs). `/remote topics off`
  sends `has_topics_enabled: false`. Turning it on in BotFather works too.
- Only the poller and sender threads hold a `UreqBot`, and a call can take
  up to 30 s, so the screen never calls the API. Results come back on a
  new channel on `RemoteControl`, beside `update_rx` and `state_rx`:

  ```rust
  pub(crate) enum BotEvent {
      Me { topics: bool, username: Option<String> },
      SettingsSaved { topics: bool, ok: bool },
      TopicMade { session: String, thread: i64 },
      TopicFailed { session: String },
      ThreadGone { thread: i64, text: String },
  }
  ```

- The poller calls `getMe` before its skip pass and sends `Me`; when the
  call fails it tries again on each later turn of its loop (so at the
  loop's backoff) until one succeeds. Topic mode is on exactly when the
  latest `Me` or successful `SettingsSaved` says so; `username` gives the
  topic links (none without a username: the answers then name the topic
  instead of linking it).
- `drain_remote` (`chat/remote.rs:314-335`) drains `BotEvent` before
  `update_rx`, so the first update after start already sees topic mode and
  a topic the bot just made is mapped before the owner's first message in
  it is handled.
- `/remote` reports the mode: on, off, or "unknown: getMe has not answered
  yet".

### 11.2 The topic map

`remote-topics.json` beside `remote.toml` (global, never read from a
project, written only by onerig):

```json
{"v": 1, "chat_id": 700, "topics": {"<thread id>": {"repo": "<main repo path>", "session": "<session id>"}}}
```

- A session has at most one topic, a topic one session. The map is global
  because one bot serves whichever folder onerig runs in, and its topics
  stay in the chat. "This folder" means equal to `base.main_repo`.
- It lives in memory as `RemoteControl.topics`, loaded in `install_remote`.
- A file whose `chat_id` is not the paired chat is ignored and replaced on
  the first new mapping; `/remote unpair` and `finish_pairing` clear the
  map.
- Each session id is checked on load against the pattern of 6.3; an entry
  that fails is dropped.
- A file that does not parse turns topic routing off, is left untouched,
  and `/remote` says why. It is never treated as empty and overwritten.
- Writes go to a temporary file with `write_private` (0600), then a rename,
  as `WebState::save` does (`remote/web.rs:708-721`).
- When a thread is already mapped, a second mapping for it is refused, so
  a race between the bot making a topic and the owner opening it keeps the
  first.

### 11.3 Inbound in topic mode

`Accepted::Message` and `Accepted::Tap` carry `thread: Option<i64>`:
`message_thread_id` when `is_topic_message` is `true`, otherwise `None`
(for a tap, read from its `message`). Every check of R2.4 and 4.3 is
unchanged. An answer always goes into the incoming message's thread,
whatever the mode flag says. Then, by the message's topic:

| Topic | What happens |
|---|---|
| none, target tab without a topic | as in 26c: the target tab, `/tab`, `/new`, `/resume` |
| none, target tab with a topic | commands work as in 26c; plain text, `@lane`, `/btw`, `/go` and `/stop` are not run and are answered "tab N has its own topic: <link>" |
| mapped to a session of this folder, open in a tab | that tab handles the message |
| mapped to a session of this folder, not open | the session opens in a tab (`open_session`), then handles it |
| mapped to another folder | answered "this topic is a session in <folder name>; onerig runs in <this folder>" |
| not mapped (made in Telegram, or while onerig was closed) | a new tab and session (`new_tab`), mapped to the topic, then the message goes there |

A tab is talked to in exactly one place: its topic when it has one, the
chat outside topics when it has not.

Failures:

- `open_session` fails (another onerig holds the session, or its folder is
  gone): the topic is answered "cannot open session <id>: <error>". The
  mapping is kept when another onerig holds it and removed when the folder
  is gone.
- `new_tab` fails: the error is answered in the topic and nothing is
  mapped.
- While onerig is in a raw session (`declining_remote`), no tab opens: the
  "not run" answer goes into the incoming thread and is recorded on the
  target tab, as today; a `TopicCreated` is ignored, and the topic is
  mapped by its first message later.

`Accepted::TopicCreated { thread }` is a `forum_topic_created` service
message from the owner. It has no `text`; every other R2.4 check applies,
the 60-second date check included. It opens the new tab at once and
answers in the topic "tab 3: new session". One the bot made comes from the
bot: it is dropped without counting toward "messages ignored", since the
bot mapped the topic when `TopicMade` came back.

`/tab` in a topic answers "in a topic, the topic is the tab". `/status`,
`/help`, `/model`, `/profile` and `/update` work in any topic, about the
tab that topic belongs to where a tab matters; the busy refusals of 6.4
apply to that tab (`busy_line` also covers other tabs' work).

### 11.4 Commands in topic mode

One rule for every remote path that opens a tab: it returns the tab's
index, puts `active` back (R2.4: the remote does not move the screen), and
moves `remote_target` only when topic mode is off.

- `/new` (anywhere): a new tab and session, then
  `Outbound::CreateTopic { chat_id, name: "session <tab number>", session }`.
  The answer waits for the result: on `TopicMade` the topic is mapped and
  the incoming thread is answered "tab 3: new session in its own topic:
  <link>"; on `TopicFailed` the tab stays without a topic and the answer
  is "tab 3: new session, without a topic; /tab 3 reaches it outside
  topics".
- `/resume <id>`: the session opens in a tab; when it has a topic the
  answer links it; when not, `CreateTopic` names it after the session's
  title, cut to 128 characters, or "session N" when the title is empty.
- Offers (4.2) are kept one per thread, keyed by `Option<i64>`; the web
  page uses the `None` slot. `retrying` clears every slot. An honoured tap
  and a newer offer clear only their own slot. A tab opening or closing
  clears only the `None` slot, the only place `/tab` buttons appear, since
  `/tab` is refused in a topic. A tap is handled by its thread's tab.

### 11.5 Outbound in topic mode

R2.5 sends the phone only the target tab's planner answers, proposals and
milestones. In topic mode every tab with a topic sends them into its own
topic:

- `OutboundTap` gains `thread: Option<i64>`. `refresh_remote_taps` gives
  each mapped tab a Telegram-only tap with its thread, and the target tab a
  tap without a thread, plus the web part (the web page still follows only
  the target, `chat/mod.rs:191`). It runs again after `push_tab`,
  `close_tab` and every change of the map.
- `Outbound::Text` and `Choices` gain `thread: Option<i64>`. The sender
  passes it as `message_thread_id`:
  `send_message(chat_id, thread: Option<i64>, text, reply_markup: Option<&Value>)`.
  It merges consecutive texts only when they go to the same thread.
- With topic mode off, no thread is ever sent.

A send into a thread that fails is retried once without the thread, so the
text reaches the chat outside topics (this also covers topic mode turned
off in BotFather mid-session). `UreqBot::call` maps only a description
ending in "message thread not found" (Telegram sends "Bad Request: message
thread not found") to a new `ApiError::ThreadGone`, so no API text
leaves the module; for that error alone the sender also sends
`BotEvent::ThreadGone`, and the screen removes the thread from the map and
adds "the topic of tab 3 was deleted; /resume <session id> gives it a new
one". Any other error never unmaps a topic.

`/remote topics off` sets the mode off and refreshes the taps before any
further send, so nothing is sent with a thread after it.

The `/update` result line (6.6) goes outside topics; with topic mode on it
leaves out "your messages go to tab 1".

### 11.6 Safety

Topics are part of the same private chat, so R2.4's checks are unchanged:
the paired chat, the owner as sender, no bots, no forwards. The map holds a
chat id, thread ids, folder paths and session ids only, is never read from
a project, and is checked on load. The topic link opens only for the
paired user (Telegram's rule).

### 11.7 Code

- `remote/mod.rs`: `thread` on `Accepted` and `Outbound`; the
  `TopicCreated` variant; `Outbound::CreateTopic` and `Settings`;
  `BotEvent`; a `Dropped` variant for the bot's own topic (not counted);
  the topic map type with its checked load and atomic write.
- `remote/telegram.rs`: `get_me`, `set_my_settings`, `create_forum_topic`
  on `BotApi` (the fake gets them too); the thread in `sendMessage`;
  `ApiError::ThreadGone`; the retry without a thread; the poller's `getMe`
  and the sender's `BotEvent`s.
- `chat/remote.rs`: the `BotEvent` channel drained first; routing by topic
  (11.3); the per-thread offers; `handle_remote_command`, `tell_phone` and
  `remote_offer` gain the reply thread; `/remote topics on|off`.
- `chat/mod.rs`: `OutboundTap.thread`, `send` and `send_parts`.
- `chat/state.rs`: the `RemoteAction` variants for `/remote topics on|off`,
  the usage text (`state.rs:107`) and the parser (`state.rs:985-990`).
- `chat/tabs.rs`: the open rule of 11.4; taps refreshed after `push_tab`
  and `close_tab`.
- `chat/remote_web.rs`: the web part stays on the target.
- `README.md` and R2.5 of `docs/designs/remote/design_draft.md`.

### 11.8 Tests

- `accept`: the thread is taken only with `is_topic_message`; a
  `forum_topic_created` from the owner is accepted, one from the bot
  dropped uncounted, one from another user dropped, one older than 60 s
  dropped.
- The map: round trip, 0600, a corrupt file left alone with topics off,
  another `chat_id` ignored, a bad session id dropped, cleared on unpair
  and pairing, a second mapping of a thread refused.
- Bot events: `Me` drained before an update that came with it;
  `/remote topics on|off` parsed and the `setMySettings` payload (with
  `callback_query_mode`); `SettingsSaved` switches the mode; a failed
  `getMe` retried on the next turn.
- Routing: each row of 11.3 with a fake bot and a temp map; plain text
  outside topics refused when the target has a topic; `/tab` refused in a
  topic; the busy refusal on the topic's tab; `open_session` failing for a
  held session and for a gone one; `new_tab` failing.
- `/new` answered on `TopicMade` with the link and on `TopicFailed`
  without; `remote_target` and `active` unchanged in topic mode; the
  `/resume` topic name cut to 128 characters, "session N" for an empty
  title.
- Offers: two threads' offers independent; `retrying` clears both; a tab
  opening clears only the `None` slot.
- Outbound: two mapped tabs send into their own threads; texts for two
  threads not merged; topic mode off sends no thread; a failed threaded
  send retried once without the thread; only "message thread not found"
  unmaps; the web tap stays on the target.

### 11.9 The owner's live check

0. Before slice 7: the probe of A1 and A2 with the real bot (turn topics
   on in BotFather, write outside topics, delete a topic and send into
   it), so 11.3 and 11.5 are built on what Telegram does.
1. `/remote topics on` on the screen; the bot's chat shows topics.
2. Create a topic in Telegram and write in it: a new tab opens on the
   screen and answers there.
3. `/new` in the chat: a new topic appears; writing in it reaches the new
   tab.
4. Switch between two topics and talk to both; each tab answers in its own
   topic.
5. Delete a topic and let its tab answer: the answer comes to the chat
   outside topics with the note.

## 12. Build order

Each slice is tested, gated and committed on its own.

1. **The token across a restart** (brief item 9, on its own):
   `restart_command`'s token, `finish_chat`, both restart paths.
2. **The table, the menu, `/help`, the bare `/btw` usage.**
3. **Buttons:** the `Outbound` and `Accepted` enums and every user,
   `reply_markup`, `answer_callback_query`, `allowed_updates`, offers and
   their clearing, the tap path, `remote_offer`. First users: bare `/go`
   and `/tab`.
4. **`/new` and `/resume`:** the `Result<usize, String>` change,
   `list_recent_sessions`, the id-to-time helper.
5. **`/profile`, then `/model`:** the busy and picker refusals, the token
   table, the lane and provider filters, `initial_effort`, the model list
   rule.
6. **`/update`:** asking first, `quit_pending`, `request_update(index,
   from_remote)`, the sender drain and wait, `wait_on_failure`, the hidden
   arguments and `result_line`.
7. **Topics (26d)**, after the probe of 11.9 step 0, in three parts:
   - 7a: the map, `BotEvent`, `getMe`, `/remote topics on|off`, inbound
     routing (11.1-11.3);
   - 7b: the reply thread, per-thread offers, the per-tab taps, the
     retry without a thread and `ThreadGone` (11.3 answers, 11.4 offers,
     11.5);
   - 7c: topics for `/new` and `/resume` (11.4).

## 13. Changes

### From draft 2

- 11.1: results from the bot come back on a `BotEvent` channel drained
  before updates (the screen never calls the API); `getMe` retried until it
  answers; `callback_query_mode: "default"` set with the topic settings.
- 11.2: the map names its chat, is cleared on pairing and unpairing,
  checks session ids, leaves a corrupt file alone, refuses a second mapping
  of a thread, and is written through a temporary file.
- 11.3: the thread only with `is_topic_message`; answers go into the
  incoming thread; a tab is talked to only in its topic; failures to open
  answered; the bot's own topic message not counted.
- 11.4: one rule for opening tabs (`active` restored, the target moves only
  with topics off); `/new` answers when the topic is made; offers one per
  thread with their own clearing rules.
- 11.5: the web page stays on the target; a failed threaded send is retried
  without the thread; only "message thread not found" unmaps a topic.
- 11 preamble and 11.9: A1 and A2 marked as assumptions and probed first;
  the topic link is Bot API 10.4.
- 2 and 12: the table grows with each slice; bare `/go` and `/tab` give
  their usage until slice 3; slice 7 split in three.
- 6.3: `open_session` returns the tab instead of activating it.

### From draft 1

- 6.6: `/update` asks before installing (`/update now`); the remote path
  returns the quit result and closes the screen through `quit_pending`
  (draft 1 never closed it, and a later `/quit` would have updated);
  `request_update` works on the target tab; the sender drains on quit and
  `shutdown` waits for it; `from_remote` instead of `from_phone`, set by
  the web page too; the hidden arguments, `result_line` and its three
  wordings ("the terminal shows why" dropped: the screen covers it).
- 6.4: `busy_line(target)` before any save (draft 1 let a save replace a
  running tab's runner); refused while the target's picker is open; only
  lanes the phone can fully describe; only providers already configured;
  the picker's model rule instead of a "fetching" button; `initial_effort`
  extracted; the provider token table.
- 4: offers cleared on use, on `retrying` and on tab changes; `Accepted`
  an enum; taps without `message` dropped; answers sent first; the
  `remote_offer` helper; the full list of `Outbound` users.
- 3: the menu is scoped to the paired chat.
- 6.2, 6.3: `new_tab` and `open_session` return the tab or the error;
  labels date first; the id-to-time helper.
- 7: the token wording corrected; the web page named; a remote update can
  stop at the terminal.
- 5, 9: the parser rules this reverses and the tests that change.
- 11: `thread` on the `Accepted` enum, `TopicCreated`, busy refusals in
  topics.
