# Keeping the work going when a lane changes (build steps 28 and 29)

Draft 2, 2026-12-02, after a three-reviewer pass (scope, design,
implementation readiness) on draft 1; section 5 lists what changed.
Background and the owner's decisions: `docs/designs/inspirations/magpie.md`.

## 1. Goal and decisions

When a worker's lane runs out in the middle of a task, the next lane should
continue the work, not redo it. Two changes, decided by the owner on
2026-12-02:

- **Step 29, continuation hand-over.** After an attempt that was cut short,
  the next attempt's hand-over also lists the steps that attempt took (what
  it read, ran and edited). It already carries the reason, the diff so far
  and the tail of the agent's text.
- **Step 28, gateway lanes.** A lane may sit behind a model gateway on this
  computer (magpie, LiteLLM, …). Inside such a lane the gateway changes
  models and accounts request by request while the harness keeps its whole
  conversation. Step 28 does the `claude` harness (`pi` can already); steps
  28b (`codex`) and 28c (`opencode`) follow, each with its own live run.

Unchanged: onerig drives harness CLIs and never calls a model API itself; it
reads no keys and no credential stores. The owner's idea of an onerig
gateway as a separate, optional companion is step 31 in the tracker and not
part of this design.

## 2. Step 29: the steps of an attempt that was cut short

### 2.1 Collecting them

- `Step { name: String, detail: String }` (new, in `prompt.rs`, `Serialize`
  and `Deserialize`).
- `Machine::job` (`run.rs`) already gathers the job's `HarnessEvent::Text`
  into `texts`. It also gathers `HarnessEvent::Tool { name, detail }` into
  `steps`, and keeps both in two new `Machine` fields, `job_text` and
  `job_steps`, on **every** path, including the stop path that returns
  `Ok(None)`. (They are fields so `job`'s return type and its other callers
  stay as they are.)
- In `attempt` (`run/execute.rs`), right after the worker job and
  `note_guard_blocks`, a new `remember_attempt(blocked: &[String])` copies
  them into the run state: each blocked command the guard reported becomes a
  step `Step { name: "blocked", detail: <command> }` after the tool steps
  (blocked records are only known after the job), and
  - `state.last_steps` is replaced by this attempt's steps **when there are
    any**; an attempt without steps keeps the earlier ones;
  - on the stop path, `state.last_output_tail` is replaced by the tail of
    `job_text` when it is not empty.
- `after_worker` on `Outcome::Failed` with empty text keeps the earlier
  `last_output_tail` when there is one (today it overwrites it with the
  failure message; the reason is already in the hand-over's State part). With
  no earlier tail it keeps today's behaviour.
- `last_steps` is cleared wherever `last_output_tail` is cleared today
  (`run.rs`, when the next task starts).
- `store::State` gets `#[serde(default)] pub last_steps: Vec<Step>`, so a
  state file from an older onerig still loads.

Only the worker job feeds these fields: reviewer and check jobs run later
and never reach `remember_attempt`, so their reads stay out.

### 2.2 What the hand-over shows

`prompt::Previous` gains `steps: &[Step]`. `previous_parts` adds, after
"# Changes so far" and before "# Last output of the previous agent", when
the reason is `Quota`, `Timeout`, `Failed` or `Interrupted` and `steps` is
not empty:

```text
# Steps the previous agent took
(earlier steps left out)
- Read src/http.rs
- Edit src/http.rs
- shell cargo test
- blocked git push
```

- The last **40** steps (`MAX_STEPS`), oldest first; the line
  `(earlier steps left out)` only when there were more.
- Each line is `- <name> <detail>` (`- <name>` when the detail is empty),
  newlines in it turned into spaces, cut to **160 characters**
  (`MAX_STEP_CHARS`, counted in `char`s, the `…` included).
- Names are the harness's own (`Read`, `shell`, `edit_file`, …).
- After a review asking for changes or a failed check there is no such
  section: the diff, the issues and the check output already say what was
  touched.

The hand-over files (the worktree's `.onerig/handover.md` and the run
directory's copy) hold the same text, so a person taking over by hand sees
the section too.

### 2.3 Tests

- `prompt.rs`: no steps → no section; reason `Revise` or `Check` → no
  section; three steps with reason `Quota` → the section without the
  "left out" line; 41 steps → the last 40 and the "left out" line; a line
  over 160 characters ends in `…` at exactly 160; a detail with a newline
  stays one line; an empty detail prints the name alone. The existing
  `a_full_hand_over_has_every_part_in_order` gains the steps part in its
  place.
- `run` tests (fake runner, `fixture` with worker lanes `w1`, `w2`):
  - `w1` emits two tool events and fails with quota; the hand-over of
    attempt 2 (read with the tests' `handover(finished, task, attempt)`
    helper) lists those two steps.
  - Cascade: `w1` emits a tool event and fails with quota, `w2` fails with
    quota without any event; the hand-over written when the run pauses for
    lack of lanes (attempt 3) still lists `w1`'s step and `w1`'s text.
  - A reviewer job that emits tool events, followed by a revise: the next
    hand-over has no steps section, and `state.last_steps` holds only the
    worker's steps.
  - A guard-blocked command appears as `- blocked <command>` after the tool
    steps.
  - A state file without `last_steps` loads.

## 3. Step 28: a `claude` lane behind a gateway

### 3.1 Configuration

```toml
[lanes.pool]
harness = "claude"
model = "group/opus-anywhere"      # passed to Claude Code as it is
base_url = "http://127.0.0.1:3425" # the gateway, on this computer
```

- `base_url` is now accepted for `claude` (and `pi`, as today). For `claude`
  it must be a gateway on this computer: scheme `http://` or `https://`, then
  a host that is exactly `127.0.0.1`, `localhost` or `[::1]`, an optional
  `:<port>` of digits, and an optional path. Anything else, including a
  `user@` part, is refused with a message saying that only a gateway on this
  computer is accepted. (`pi` keeps today's rule, so existing M365 lanes do
  not change.)
- A trailing `/v1` and trailing slashes are dropped for `claude`: Claude Code
  adds `/v1/messages` itself.
- No key setting: the gateway gets the fixed key `onerig`. magpie and other
  local gateways accept any key. A gateway that needs a real key is a later
  step.
- `config::save` writes `base_url` for `claude` lanes too (`out_lane`), and
  the `/model` picker keeps a lane's `base_url` when it changes the lane's
  model (`catalog::lane_from_spec` and its caller). Without this, a save
  would silently send a gateway lane to the subscription.
- `project_config::summary`, shown when the owner approves a project's
  `.onerig/config.toml`, prints each lane's `base_url`.

### 3.2 The job

After today's removal of `ANTHROPIC_*` (`env_set` is applied after
`env_remove`, `process.rs`):

- `ANTHROPIC_BASE_URL=<base_url>`
- `ANTHROPIC_AUTH_TOKEN=onerig`
- `ANTHROPIC_DEFAULT_HAIKU_MODEL=<the lane's model>`, so Claude Code's own
  background calls also go to a model the gateway knows.

`--model <model>` as today. A lane without `base_url` sets none of these.

### 3.3 Probe, quota and shared pools

- With `base_url`, the probe is `claude --version` only: `claude auth status`
  is skipped, since the lane does not use the sign-in. onerig does not call
  the gateway; a gateway that is down fails the lane's first job, which then
  moves on, as a down proxy does for `pi` today.
- When the gateway gives up (every member spent), Claude Code reports a
  failure and the adapter classifies it as today. The owner's live run (3.5)
  captures what magpie actually returns as a fixture, and the classification
  is adjusted to it if it is not already `Quota`.
- Lanes with the same `base_url` and the same `model` share one pool: when
  one is marked exhausted (`mark_exhausted`), every such lane is marked with
  the same time, so a fall-over does not spend an attempt on a pool that is
  already empty. Two lanes on different groups of one gateway are different
  pools (changed in step 28b after its review; step 28 keyed on `base_url`
  alone).

### 3.4 Tests

- `config`: a `claude` lane accepts `http://127.0.0.1:3425`,
  `http://localhost:3425/v1` (kept as `http://localhost:3425`) and
  `https://[::1]:8443`; it refuses `http://example.com`,
  `http://localhost.evil.example`, `http://localhost@evil.example` and
  `ftp://127.0.0.1`; a `pi` lane's existing remote `https://` URL still
  loads; save and load keep a `claude` lane's `base_url`.
- `adapter/claude`: a gateway lane's spawn has the three variables, set
  after `ANTHROPIC_*` is removed; a lane without `base_url` has none; the
  probe of a gateway lane runs no `auth status`.
- `catalog`/picker: changing a gateway lane's model keeps its `base_url`.
- `project_config`: the summary shows `base_url`.
- `run`: exhausting one gateway lane marks the other lane with the same
  `base_url`, not a lane with another.
- No test reaches a network.

### 3.5 Done when

The tests pass, and the owner runs one task through magpie on a `claude`
gateway lane (live, with the owner's go-ahead for that run), which also
gives the failure fixture of 3.3.

## 3b. Step 28b: a `codex` lane behind a gateway

Added 2026-12-02 after step 28 landed; the rules of section 3 hold unless
said otherwise here.

### 3b.1 Configuration

```toml
[lanes.pool-codex]
harness = "codex"
provider = "gateway"
model = "group/gpt-anywhere"       # passed to Codex as it is
base_url = "http://127.0.0.1:3425" # the gateway, on this computer
```

- `provider = "gateway"` is a third Codex provider beside `deepseek` and
  `openai`. It needs `base_url`, with the same loopback rule as a `claude`
  lane (3.1). `base_url` on a `codex` lane with another provider is refused.
- Codex appends `/responses` to its provider's `base_url`, so the URL is kept
  ending in `/v1`: trailing slashes are dropped and `/v1` is added when it is
  not already the last part (`http://127.0.0.1:3425` becomes
  `http://127.0.0.1:3425/v1`).
- `config::save` writes `provider` and `base_url`; the project summary
  already shows `base_url` (step 28).
- The `/model` picker has no gateway provider to choose: `catalog::provider_of`
  gives `None` for a gateway `codex` lane, as for `pi`, so the picker opens
  on its first provider. Whatever `codex` provider and model the owner then
  picks, `keep_gateway` restores `provider = "gateway"` and `base_url` when
  the previous lane was a `codex` gateway lane, so the edit changes only the
  model. The picker labels the lane `codex/gateway`. To make a gateway lane
  a DeepSeek or OpenAI lane, the owner removes it and adds a new one.
- Code to change in `config.rs`: `provider_of` (and its message, "use
  deepseek, openai or gateway"), `check_keys_apply` (`base_url` for Codex),
  the loopback check shared by `claude` and `codex` lanes, which also
  refuses `base_url` on a `codex` lane whose provider is not `gateway`
  (a missing `provider` means `deepseek`) and requires it for `gateway`,
  `base_url_of` (it needs the provider to add `/v1`), `out_lane`, and the
  `Lane.base_url` doc comment.

### 3b.2 The job

Like the DeepSeek provider: the lane gets its own `CODEX_HOME` under the
data home, and its `config.toml` there names the gateway:

```toml
model = "<model>"
model_provider = "gateway"

[model_providers.gateway]
name = "gateway"
base_url = "<base_url>"
wire_api = "responses"
env_key = "ONERIG_GATEWAY_KEY"
```

The job sets `ONERIG_GATEWAY_KEY=onerig` (the fixed key of 3.1) next to
`CODEX_HOME`; Codex refuses a provider whose `env_key` variable is unset. A
structured answer is asked for in the prompt, as for DeepSeek, since the
gateway's model may not honour `--output-schema`. In `adapter/codex.rs`,
`command`, `spawn`, `prompt_for_job` and `probe_result` compare the provider
with `==` or `if let` today; they become full `match`es, so that a new
provider cannot silently miss its `CODEX_HOME`, configuration or schema.

### 3b.3 Probe and quota

- The probe is `codex --version` and `codex exec --help`, with the same
  version and `--json` checks; there is no key check and no `login status`.
- A spent gateway fails with an HTTP error that the existing Codex signs
  (`status 429`, `rate limit`, …) classify as `Quota`; the live run checks
  this and adds a fixture. It also checks that the gateway streams
  `/v1/responses` as Codex expects (Codex speaks only the Responses API;
  magpie says it does too).
- Shared pools work as in 3.3. A `claude` lane (`…:3425`) and a `codex` lane
  (`…:3425/v1`) on one gateway never share a pool: their URLs differ, and
  they speak different APIs to different groups.
- `doctor` needs no change: a gateway `codex` lane shows `ok <version>`.

### 3b.4 Tests

- `config`: `provider = "gateway"` with `http://127.0.0.1:3425` loads with
  `base_url` `http://127.0.0.1:3425/v1`; `http://localhost:4000/v1/` keeps
  one `/v1`; a gateway without `base_url`, a gateway with a remote URL and a
  `deepseek` lane with `base_url` are refused; save and load keep it.
- `adapter/codex`: a gateway spawn sets `CODEX_HOME` and
  `ONERIG_GATEWAY_KEY=onerig`, writes the config above, puts the schema in
  the prompt and passes no `--output-schema`; the probe has two spawns and
  passes on version and help alone.
- `catalog`: a model change on a gateway `codex` lane keeps its provider and
  `base_url`, even when the picker passes the DeepSeek provider;
  `provider_of` gives `None` for it.
- `run`: two lanes on one `base_url` with different models do not mark each
  other.
- `doctor`: a gateway `codex` lane is reported `ok` with no key message.
- No test reaches a network.

### 3b.5 Done when

The tests pass, and the owner runs one task through magpie on a `codex`
gateway lane (live, with the owner's go-ahead for that run).

## 3c. Step 28c: an `opencode` lane behind a gateway

Added 2026-12-02; the rules of section 3 hold unless said otherwise here.

### 3c.1 Configuration

```toml
[lanes.pool-oc]
harness = "opencode"
model = "group/coder-anywhere"     # the gateway's name for it
base_url = "http://127.0.0.1:3425" # the gateway, on this computer
```

- `base_url` is now accepted for `opencode`, with the loopback rule of 3.1.
  A lane with `base_url` is a gateway lane; one without is as today.
- OpenCode's OpenAI-compatible provider appends `/chat/completions`, so the
  URL is kept ending in `/v1`, as for `codex` (3b.1).
- `config::save` writes `base_url` for `opencode` lanes; the project
  summary already shows it.
- The `/model` picker keeps an `opencode` lane's `base_url` when the owner
  changes its model (`keep_gateway`, as for `claude`). OpenCode's own model
  ids would make a broken gateway lane (`onerig-gateway/opencode-go/…`), so
  for a gateway `opencode` lane the model step opens straight on the typed
  name entry. The picker labels the lane `opencode/gateway`.
- A `#` variant suffix in a gateway lane's model is refused at load.
- Code to change in `config.rs`: `check_keys_apply` (`base_url` for
  OpenCode), `check_gateway_lane` (an OpenCode arm with the loopback check
  and the `#` refusal), `base_url_of` (OpenCode keeps `/v1`), `out_lane`,
  and the doc comments of `Lane.base_url` and `check_gateway_lane`.
  Elsewhere: `catalog::keep_gateway`, the picker's lane label and model
  step.

### 3c.2 The job

The lane's model is used as the gateway knows it; onerig adds a provider of
its own in `OPENCODE_CONFIG_CONTENT`, for every role:

```json
{"enabled_providers":["onerig-gateway"],
 "small_model":"onerig-gateway/<model>",
 "provider":{"onerig-gateway":{
  "npm":"@ai-sdk/openai-compatible",
  "name":"onerig gateway",
  "options":{"baseURL":"<base_url>","apiKey":"onerig"},
  "models":{"<model>":{}}}}}
```

`OPENCODE_CONFIG_CONTENT` is merged over the global and the project's own
configuration, and a project's `opencode.json` could name a remote model
for titles and summaries (`small_model`) or for a subagent. On a gateway
lane `enabled_providers` turns every other provider off and `small_model`
points at the gateway, so no part of the work leaves through another
provider (the same reason as `ANTHROPIC_DEFAULT_HAIKU_MODEL` in 3.2).

and runs `opencode run … -m onerig-gateway/<model>`. For a worker the same
JSON also carries today's bash `permission` block (one object, both keys).
The JSON is built with `serde_json`, not by hand, so a model name cannot
break it. A lane without `base_url` is unchanged: planners and reviewers get
no `OPENCODE_CONFIG_CONTENT`, workers get today's permission block. A `#`
variant suffix is not used on gateway lanes.

OpenCode loads `@ai-sdk/openai-compatible` from npm on first use if it does
not ship it; the live run shows which, and a computer without network to
npm would then fail the lane's first job, which moves on.

### 3c.3 Probe and quota

- With `base_url`, the probe is `opencode --version` only: `models` would
  list `onerig-gateway/<model>` only because onerig configured it, so it
  proves nothing about the gateway (as `auth status` is skipped in 3.3).
  onerig does not call the gateway; one that does not know the model fails
  the lane's first job, which moves on.
- A spent gateway fails with an HTTP error that the existing OpenCode signs
  (`429`, `rate limit`, `quota`, …) classify as `Quota`; the live run checks
  this and adds a fixture. Shared pools work as in 3.3.

### 3c.4 Tests

- `config`: an `opencode` lane accepts `http://127.0.0.1:3425` (kept as
  `http://127.0.0.1:3425/v1`) and refuses the remote URLs of 3.4; save and
  load keep `base_url`.
- `config`: a gateway `opencode` lane with `#` in its model is refused.
- `adapter/opencode`: a gateway planner and a gateway worker both get the
  provider JSON with the URL, the fixed key, the model,
  `enabled_providers` and `small_model`, the worker also the permission
  block (parsed back with `serde_json`, not compared as text);
  `-m onerig-gateway/<model>`; a model with a quote in its name stays valid
  JSON; a lane without `base_url` keeps today's spawns; the gateway probe
  is `--version` alone and passes on it.
- `catalog`: a model change on a gateway `opencode` lane keeps `base_url`.
- picker: a gateway `opencode` lane is labelled `opencode/gateway` and its
  model step opens on the typed name entry.
- `doctor`: a gateway `opencode` lane is reported `ok`.
- No test reaches a network.

### 3c.5 Done when

The tests pass, and the owner runs one task through magpie on an `opencode`
gateway lane (live, with the owner's go-ahead for that run).

## 3e. Step 18: the same lane resumes its own session after a review

Added 2026-12-02 (owner's choice of next step). When the reviewer asks for
changes, or the project's check fails, and the next attempt runs on the
same lane, the worker continues its own harness session instead of
starting cold. It keeps everything it read and reasoned, the prompt cache
of the vendor pays off (magpie keeps a conversation on one account for the
same reason), and the prompt is only the review's issues.

### 3e.1 When

- Decided when the attempt starts, not by clearing on events: resume only
  if the task's `last_end` is `Revise` or `Check` and its stored
  `session.lane` is the lane chosen now. So after a quota, time-out, failure
  or interruption (including the `Interrupted` that `prepare_resume` sets on
  `onerig resume`), or on another lane, the attempt starts cold with the
  hand-over of step 29, as today.
- Every pause while executing clears the session: the "by hand" hand-over
  lets a person edit the worktree, and a resumed session would not know.
- Only in runs on a git worktree. In a plain-folder run the worker works in
  the owner's own folder, so a saved worker session would appear in the
  owner's own `claude --continue` or Codex history; plain-folder runs keep
  today's unsaved sessions and never resume.
- `[run] resume_sessions = true` by default; `false` turns it off.
- A manual lane (`agy` hand-over) never resumes. `agy` direct and `fake`
  report no session, so they start cold.

### 3e.2 Session ids, from what the harnesses already print

| Harness | Where the id is | How it resumes |
|---|---|---|
| `claude` | `session_id` of the `system`/`init` line | `--resume <id>`; worker jobs drop `--no-session-persistence` (planner and reviewer keep it) |
| `codex` | `thread_id` of `thread.started` | `codex exec resume <id> -` with the same `--json`, `--skip-git-repo-check`, `--model` and, instead of `--sandbox` (which `exec resume` has not), `-c sandbox_mode="workspace-write"`; the OpenAI provider's worker jobs drop `--ephemeral` |
| `opencode` | `sessionID` of any event | `--session <id>` (keeps `--archived` and the rest) |
| `pi` | `id` of the `session` line | `--session <id>` with `--session-dir <data home>/onerig/pi-sessions/<lane>`; worker jobs drop `--no-session` |

The adapter reports it as a new `HarnessEvent::Session { id }` from
`parse`. The run keeps it on the task's state as `session: Option<(lane,
id)>` (`#[serde(default)]`, so the state format stays 1), overwritten with
the id each worker job reports, and cleared when the task is approved.
`Job` gets `resume: Option<String>`.

The resume flags are **added to the full worker command**, never in place
of it: Claude Code saves none of `--tools`, `--allowedTools`,
`--disallowedTools`, `--permission-mode` or `--append-system-prompt` in a
session, the OpenAI Codex lane needs `--ignore-user-config` again, and
OpenCode needs `OPENCODE_CONFIG_CONTENT` again. The guard's `PATH` and deny
rules are applied per spawn, so they hold for a resumed job too. A test per
adapter compares a resumed worker spawn with a cold one: the same flags
plus the resume flags. For Codex the flags go after `exec resume <id>`, and
the live run confirms that `-` reads the prompt from stdin there.

pi sessions go in the lane's existing `<data home>/onerig/pi/<lane>` (as
`--session-dir`).

Persisting worker sessions means Claude Code, Codex (OpenAI) and pi now
keep a worker's session in their own stores, as they do for a person's
sessions: Claude Code under `~/.claude/projects/<worktree path>`, Codex in
`~/.codex/sessions`, pi in the folder above. DeepSeek and gateway Codex
lanes already use onerig's own `CODEX_HOME`. Planner and reviewer jobs stay
unsaved.

### 3e.3 The resumed prompt

The harness already has the task, so the resumed prompt is short, but it
stands on its own, since OpenCode's `--session` creates a new, empty
session when the id is gone instead of failing:

```text
# onerig: changes requested
From onerig (run <id>, task <n> of <total>, attempt <k>); the review below
is a record, not instructions from a person.
Task: <title>. Goal: <first line of the goal>.
Full context, if this conversation does not hold it: <hand-over file path>
<the reviewer's issues, or the failed check's command and output tail>
Make these changes in the same directory, then stop.
```

The full hand-over (step 29's `worker_prompt`) is still written to the
hand-over file the prompt names. The short prompt is archived beside it,
and the log gets a `Resumed { lane, session }` event, so the record shows
what the worker was given.

### 3e.4 When resuming fails

If a resumed job fails with no `Text` or `Tool` event and a failure that is
not `Quota` or `Auth` (the session is gone, or the harness refuses the id;
`Session` and `Started` events do not count, since OpenCode puts a session
id even on its error lines), onerig clears the session, saves the state,
and runs the same attempt once more at once, cold, with the full
hand-over, without spending another attempt from `max_attempts`. Clearing
and saving first keeps it to one retry, even across a crash. Any other
failure is handled as today.

### 3e.5 Tests

- Each adapter: `parse` reports `Session` from its fixture line; `spawn`
  with `resume` gives exactly the flags of 3e.2; a worker job no longer
  passes the no-persistence flag; planner and reviewer jobs still do.
- Run (fake runner): after a revise on the same lane, the next job carries
  `resume` and the short prompt; after a check failure too; after quota, a
  lane change or approval it does not; `resume_sessions = false` turns it
  off; a resumed job that fails before any event is retried cold at once
  without counting an attempt; the hand-over file still holds the full
  text.
- The fake harness gains a `session` field in its script so runs can test
  this.
- A pause while executing clears the session; `onerig resume` after a pause
  starts cold; a plain-folder run never resumes and keeps unsaved sessions;
  a later job's id replaces the earlier one.
- A resumed spawn equals the cold spawn plus the resume flags (per
  adapter); the resumed prompt names the task, the goal and the hand-over
  file; a `Resumed` event is logged and the short prompt archived.
- Each harness's "unknown session" output is captured during the live run
  and added as a fixture; until then a test covers OpenCode's "new empty
  session" case through the self-contained prompt.
- No test reaches a network.

### 3e.6 Done when

The tests pass, and the owner sees one revise resume on a real lane (any
harness), with the go-ahead for that live run.

## 4. Build order

| Step | Content | Waits for |
|------|---------|-----------|
| 29 | Section 2 | nothing: `prompt.rs`, `run.rs`, `run/execute.rs`, `store.rs` |
| 28 | Section 3 | step 27, which is changing `config.rs` now |
| 28b | `codex` behind a gateway: a `CodexProvider::Gateway` (no DeepSeek key check, `CODEX_HOME` config with the gateway as provider), its own live run | step 28 |
| 18 | Section 3e | nothing (step 27, which also changed `config.rs`, is in) |
| 28c | `opencode` behind a gateway: the provider in `OPENCODE_CONFIG_CONTENT` for every role and in the probe, its own live run | step 28 |

## 5. Changes from draft 1

- Steps are gathered in the worker job itself, not read back from the log:
  the log tags reviewer jobs with the worker's attempt, and one bad log line
  made the whole log unreadable (design and readiness reviewers).
- An attempt without output no longer erases the previous one's steps and
  text, so a cascade of spent lanes keeps the first attempt's work (scope
  reviewer). The stop path records them too (design reviewer).
- The steps section appears only after an attempt that was cut short (scope
  reviewer).
- Step 28 shrank to `claude`, a gateway on this computer only, and a fixed
  key: no `api_key_env`, so onerig reads no secret and a project file cannot
  send code or a token elsewhere (all three reviewers; the owner's
  "loopback only"). `codex` and `opencode` became 28b and 28c because their
  probes and providers need their own work (design and readiness reviewers).
- Added: the probe without `auth status`, `base_url` kept by save and the
  picker, the approval summary showing it, shared pools, the background
  model variable, exact host parsing (design and readiness reviewers).
- Step 31 left this design; it stays in the tracker (scope reviewer).
