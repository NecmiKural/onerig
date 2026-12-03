# Design: phone commands with a menu (26c) and topics (26d), draft 2

Brief: `concepts_brief.md` beside this file. Builds on steps 26 and 26b,
`docs/designs/remote/design_draft.md`; "R2.4" and the like point there. Its
rules stay: only the paired private chat is answered, the phone gets an
allowlist, no port is opened, text out is plain.

Draft 2 follows two independent reviews of draft 1 (architecture and
security; implementation readiness). Section 13 lists what changed.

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
| `opencode` | `OpenCode` | worker |
| `gemini` | `AgyHandover` | worker |

(the roles column follows `providers_for_single_role` and
`providers_for_worker`, `catalog.rs:110-116`). `AgyDirect` has no token:
the phone never accepts Antigravity's vendor terms. `parse_command` returns
`RoleSlot` and `ProviderId` values, not strings.

### 4.2 Offers

A message with buttons is an **offer**: a four-letter id from `getrandom`
(`proposal_id`, `remote/mod.rs:330`), the time it was made, and its choices
as typed lines. `RemoteControl` keeps one offer, the latest (per topic in
26d, 11.4). A button's `callback_data` is `"<offer id> <n>"`, `n` counted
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
  would point elsewhere;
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
`n. <label>: <typed form>` lines to the web page (`push_outbound`). It does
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
6.2: it activates an open tab or opens the session in a new one, and
refuses a session another onerig holds.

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
- `remote_offer`: the phone gets one `Choices`, the web page numbered text.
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
sessions. Built after 26c, on its offers and commands. Telegram facts used
(Bot API 9.3, 9.4, 10.5): `Message.message_thread_id` and
`is_topic_message` in private chats with topic mode on; `sendMessage` with
`message_thread_id`; `createForumTopic(chat_id, name)` in a private chat,
returning a `ForumTopic` with its `message_thread_id`; the service message
`forum_topic_created { name, is_name_implicit }`; `getMe` returning
`has_topics_enabled`; `setMySettings { has_topics_enabled,
allows_users_to_create_topics, has_topic_sidebar }`; a topic link
`https://t.me/<bot username>/<message_thread_id>` that opens only for that
user. There is no service message for a deleted topic.

### 11.1 Turning it on

- `/remote topics on` on the screen (the owner is there) has the sender
  call `setMySettings` with all three set to `true`; `/remote topics off`
  sets `has_topics_enabled` to `false`. Turning it on in BotFather works
  too.
- The poller calls `getMe` at start, next to `setMyCommands`. Topic mode is
  on exactly when `has_topics_enabled` is `true`; `getMe` also gives the
  bot's username for topic links. When `getMe` fails, topic mode stays off
  and `/remote` says why. Everything in 1-10 works the same without it.

### 11.2 The topic map

`remote-topics.json` beside `remote.toml` (global, never read from a
project, written only by onerig, atomically, 0600):

```json
{"v": 1, "topics": {"<thread id>": {"repo": "<main repo path>", "session": "<session id>"}}}
```

A session has at most one topic; a topic one session. The map is global
because one bot serves whichever folder onerig runs in, and its topics stay
in the chat.

### 11.3 Inbound in topic mode

`Accepted::Message` and `Accepted::Tap` carry `thread: Option<i64>`
(`message_thread_id`, from the tap's `message` for a tap); every check of
R2.4 and 4.3 is unchanged. Then, by the message's topic:

| Topic | What happens |
|---|---|
| none (the chat outside topics) | as in 26c: the target tab, `/tab`, `/new`, `/resume` |
| mapped to a session of this folder, open in a tab | that tab handles the message, whatever the phone's target is |
| mapped to a session of this folder, not open | the session opens in a tab (`open_session`), then handles it |
| mapped to another folder | answered in the topic: "this topic is a session in <folder name>; onerig runs in <this folder>" |
| not mapped (made in Telegram, or while onerig was closed) | a new tab and session (`new_tab`), mapped to the topic, then the message goes there |

A third variant, `Accepted::TopicCreated { thread, name }`, is a
`forum_topic_created` service message from the owner (it has no `text`;
same chat and user checks): it opens the new tab at once and answers in the
topic "tab 3: new session". One the bot created comes from the bot and is
dropped, since the bot mapped it when it made it.

`/tab` in a topic answers "in a topic, the topic is the tab". `/status`,
`/help`, `/model`, `/profile` and `/update` work in any topic, about the
tab that topic belongs to where a tab matters. The busy refusals of 6.4
apply to that tab.

### 11.4 Commands in topic mode

- `/new` (anywhere): a new tab and session, then `createForumTopic` named
  "session <tab number>"; the topic is mapped and the answer carries its
  link. When `createForumTopic` fails, the tab stays without a topic and
  the answer says so.
- `/resume <id>`: the session opens in a tab; if it has a topic, the answer
  links it; if not, one is made, named after the session's title (cut to
  128 characters), and mapped.
- A button tapped in a topic is handled in that topic's tab. Each topic
  keeps its own latest offer, with the clearing rules of 4.2, so a list in
  one topic does not make another topic's list old.

### 11.5 Outbound in topic mode

R2.5 sends the phone only the target tab's planner answers, proposals and
milestones. In topic mode every tab mapped to a topic sends them, each into
its own topic: `OutboundTap` gains `thread: Option<i64>`,
`refresh_remote_taps` gives each mapped tab a tap with its thread and the
unmapped target tab a tap without one, and `Outbound::Text` and `Choices`
gain `thread: Option<i64>`, passed to `sendMessage` as
`message_thread_id`. The sender merges consecutive texts only when they go
to the same thread.

A send into a topic the owner deleted fails with HTTP 400. The sender then
reports the thread as gone; the screen removes it from the map and sends
the same text to the chat outside topics, once, with "the topic of tab 3
was deleted; /new or /resume gives it a new one".

### 11.6 Safety

Topics are part of the same private chat, so R2.4's checks are unchanged:
the paired chat, the owner as sender, no bots, no forwards. The map holds
thread ids, folder paths and session ids only, and is never read from a
project. The topic link opens only for the paired user (Telegram's rule).

### 11.7 Code

- `remote/mod.rs`: `thread` on `Accepted` and `Outbound`; the
  `TopicCreated` variant; the topic map type with its read and atomic
  write.
- `remote/telegram.rs`: `get_me`, `set_my_settings`,
  `create_forum_topic` on `BotApi` (the fake gets them too);
  `message_thread_id` in `sendMessage`; the gone-thread report.
- `chat/remote.rs`: routing by topic (11.3), the per-topic offers, the
  per-tab taps, `/remote topics on|off`.

### 11.8 Tests

- `accept` passes the thread id; a `forum_topic_created` from the owner is
  accepted, one from the bot or another user dropped.
- Routing: each row of 11.3 with a fake bot and a temp map.
- `/new` maps a created topic and links it; a failed `createForumTopic`
  leaves the tab without one.
- Outbound: two mapped tabs send into their own threads; texts for two
  threads are not merged; a 400 for a thread unmaps it and falls back once.
- `getMe` with `has_topics_enabled: false` or an error keeps 26c's
  behaviour.

### 11.9 The owner's live check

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
7. **Topics (26d):** 11.1-11.5.

## 13. Changes from draft 1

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
