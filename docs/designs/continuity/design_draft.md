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
- Lanes with the same `base_url` share one pool: when one is marked
  exhausted (`mark_exhausted`), every lane with the same `base_url` is
  marked with the same time, so a fall-over does not spend an attempt on a
  pool that is already empty.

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

## 4. Build order

| Step | Content | Waits for |
|------|---------|-----------|
| 29 | Section 2 | nothing: `prompt.rs`, `run.rs`, `run/execute.rs`, `store.rs` |
| 28 | Section 3 | step 27, which is changing `config.rs` now |
| 28b | `codex` behind a gateway: a `CodexProvider::Gateway` (no DeepSeek key check, `CODEX_HOME` config with the gateway as provider), its own live run | step 28 |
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
