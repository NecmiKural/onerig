# Lead mode: one agent that decides and delegates (build step 46)

Draft 2, 2026-12-08. Follows `concepts_brief.md`, whose section 1 holds
the owner's answers to questions 1 to 4; they are not reopened here.
Draft 1 was read by five independent reviewers (zoom-out, design,
comprehension, structural, implementation readiness); section 18 lists
what draft 2 changed.

Tags: **[help]** means the string was read in the installed CLI's
`--help` on 2026-12-08, behaviour unverified; **[observed]** means a real
run showed it (no new `[observed]` fact is added by this draft); no tag
means the draft decides it.

## 1. Summary

Lead mode adds a fourth role, `lead`, and makes it the default way a chat
session answers its owner. The owner's message goes to the lead's own
harness session, resumed on every message. The lead is read-only: it
reads, searches, runs a small allowlist of read-only git commands and
researches. It gets changes made by calling onerig's tools over MCP
(`onerig mcp --session <id>`): `delegate` hands one task to the worker
chain in a worktree, `wait` collects what happened, `ask_owner` asks the
owner a question when a limit or a decision needs them. onerig always
reviews a delegated diff on a model other than the worker's and commits
it only when the review approves; the lead cannot skip, merge or push
anything.

`mode = "pipeline"` keeps today's planner, `/go`, worker and reviewer
exactly as they are, and `@<lane>` works in both modes. Slice 1 (section
16) builds the MCP server, the link, `delegate`/`wait`/`ask_owner`, the
enforced review, the `claude` lead, and `mode`, with lead as the default.

Only the execution path is reused whole: a delegated task is an ordinary
one-task `run` (section 9), so the guard, the check, quota fallback, the
hand-over, review and commit are today's code. The rest of slice 1 — the
JSON-RPC server, the two-transport link, the tool facade, the queue and
the input mode — is new code, and section 14 says where each part lives.

## 2. Terms

| Term | Meaning |
|------|---------|
| Lead | The agent whose chain is `roles.lead`; it decides and delegates. One harness session per chat session. |
| Lead turn | One job on the lead's lane for one owner message: the resumed session answers the message. |
| Delegated task | One `run` with a one-task plan that `delegate` started for the lead. |
| Link | The local, token-guarded connection between `onerig mcp` (a child of the lead's harness) and the chat screen. |
| Screen | The running chat process (`crates/onerig/src/chat/`) that owns the session, its runs and the link. |
| `LeadTools` | The screen-side object that owns the task table, the message budget, the open `ask_owner` and tool dispatch; one per session. |
| Message budget | The delegations allowed for one owner message (section 3.3). |

## 3. Configuration

### 3.1 `mode`

```toml
[run]
mode = "lead"        # default; "pipeline" keeps today's behaviour
```

- `lead`: plain text is a lead turn (section 4). `/go` acts only on a
  waiting plan (section 4.6); `@<lane>` starts a one-task run as today.
- `pipeline`: plain text is a planner turn and `/go` starts its plan, as
  today. `roles.lead` is ignored, no link is started and no endpoint file
  is written.
- `onerig run`, `onerig resume`, `doctor`, `--plain` and the dashboard do
  not read `mode`; only the chat screen dispatches on it.

`mode` is parsed into `config::WorkMode { Lead, Pipeline }` (new; the
existing `config::Mode` is a lane's `direct`/`handover`/`off` and keeps its
name). An unknown value is a configuration error naming the key.

### 3.2 `roles.lead`

```toml
[roles]
lead = ["claude-opus"]    # optional; defaults to the planner chain
planner = ["claude-opus"]
reviewer = ["claude-sonnet"]
worker = ["deepseek", "local"]
```

- `config::Roles` gains `lead: Vec<String>` with `#[serde(default)]`.
  `RawRoles` gains an optional `lead`, and the field is filled from the
  planner chain when it is missing or empty, **after** a profile and the
  session's `models.toml` are applied, so a profile that only changes
  `planner` moves the lead with it. `to_toml`, `session_models_to_toml`
  and `session_models_from_config` carry the field, so `/model`'s
  session scope cannot drop the lead chain or a lead-only lane (a round
  trip through `check_session_models` is a test).
- A lane in `roles.lead` must be `direct` (the planner's rule). Whether
  its harness can actually lead is `HarnessKind::can_lead()` (section
  5.4), decided at dispatch: an absent `roles.lead` follows an old
  planner chain that may name a harness that cannot lead, and a config
  must keep loading then. The dispatch drops those lanes (section 3.5).
- Old `state.json` files parse: `run_roles` gains the lead field with a
  serde default, and `run::profile_roles`/`chains` pass it through.
- The `/model` picker still edits the three pipeline chains; it carries
  `roles.lead` through unchanged. A lead row belongs to slice 5 with
  `/mode`: a fourth `RoleSlot` would otherwise need `catalog::ROLE_LABELS`,
  `picker::slot_for_row` and the phone's `/model` to grow at once.

### 3.3 Limits

```toml
[lead]
delegations = 6      # per owner message (open question 5, section 13)
token_cap = 0        # 0 = off; see the accounting rule below
ask_seconds = 300    # how long one ask_owner may wait
```

- `delegations` counts accepted `delegate` calls in the current message;
  it resets when a new owner message starts a lead turn. A `delegate`
  past the limit returns a tool error naming the remaining budget and
  `ask_owner`, and starts no run.
- `token_cap` is off by default. When set it counts **the lead session's
  cumulative tokens from `lead.json` plus the usage of tasks finished
  during this message**. The lead job's own usage is reported only when
  the job ends, so the cap is checked on each `delegate` and at turn end;
  it can refuse a delegation after the previous message overspent, and it
  cannot see the current job's spending mid-job. That limit is stated in
  the panel string and in the tool error; a mid-job enforcement would
  mean reading per-message usage from the harness stream, which is not
  in slice 1.
- `ask_seconds` (10 to 900) bounds one `ask_owner` and also sets the lead
  job's own idle limit to `ask_seconds + 60`, because a job blocked in
  `ask_owner` writes no stdout and the driver would otherwise kill it at
  `[run] idle_timeout` (300 s by default). `Job` gains
  `idle: Option<Duration>` for this one case; every other job keeps the
  lane's limit.

### 3.3a `yolo`: the owner lets the lead merge and push (step 46, 2026-12-13)

The owner asked the lead (over Telegram) to merge its tasks' branches and
push, and it could not: its only shell was the five read-only git
commands, and the role prompt said it cannot merge or push. The owner's
decision (2026-12-13): "if I allow it, it must be able to do it"; a yolo
switch, on by default.

```toml
[lead]
yolo = true          # default; false keeps the read-only git allowlist
```

- `/yolo` shows it and `/yolo on` / `/yolo off` saves it, on the screen
  and on the phone (buttons, as `/mode`); `/config undo` puts it back. It
  takes effect from the next lead turn. `to_toml` writes `yolo = false`
  only, so a default config stays as it was.
- What yolo grants is the lead's **shell**: any command, merge and push
  included. Code changes still go through `delegate`, and every delegated
  diff is still reviewed before onerig commits it to the task's branch;
  yolo changes nothing in the run machinery and nothing is merged or
  pushed unless the lead runs it.
- The rule is in the per-turn prompt, not in `LEAD_ROLE`: Claude Code
  records the system prompt on a conversation's first request and replays
  it on every resume (`--system-prompt-snapshot`, on by default), so a
  switch mid-session would never reach a resumed lead through
  `LEAD_ROLE`. `LEAD_ROLE` now says the shell is "the one this turn's
  prompt allows"; `# This message` gains one `shell:` line. With yolo on
  it says the lead may merge a task's branch or push when the owner asks,
  not unasked, and that the owner's checkout is the first path of
  `git worktree list` (the lead's cwd is usually a task's worktree,
  section 4.4).
- `runner::Job` gains `yolo: bool`, set only by `lead::turn` from
  `[lead] yolo`; every other job passes `false`, and adapters read it on
  `Role::Lead` only.
- The same split carries the tools (2026-12-15): `LEAD_ROLE` says the tools
  are the lead's to reach for — delegate a change the message needs instead
  of asking whether to, and look a project up with `list_projects` and ask
  it with `ask_project` when the answer or the change lives there rather
  than guessing or asking the owner — and `# This message` gains one
  `tools:` line that depends on yolo. On: delegate, `list_projects` and
  `ask_project` are the lead's to call on its own judgement without asking
  the owner first. Off: name the tool it would use and wait for the
  owner's answer.

Per harness, yolo on:

| Harness | Off (unchanged) | On |
|---------|-----------------|----|
| `claude` | `--permission-mode dontAsk` | `--permission-mode bypassPermissions`. Step 56 (same day) already replaced `--restricted` with `--settings '{"disableAllHooks":true}'` for every Claude job, so the owner's CLAUDE.md, skills, plugins and MCP load with hooks off; `--restricted` would have refused bypassPermissions and git-file writes (claude 2.1.346 `--help`), so a merge could never have passed it. Checked 2026-12-13 against a dead endpoint: `init` showed `permissionMode: bypassPermissions`, the named tools and no hook events. The tool and MCP flags are unchanged. |
| `codex` | `--sandbox read-only` | `--sandbox danger-full-access` (or `-c sandbox_mode="danger-full-access"` after `exec resume`): `workspace-write` blocks the network a push needs. |
| `opencode` | `bash`: `*` denied, five git patterns allowed | `bash`: `{"*": "allow"}`; `edit`, `task` and `todowrite` stay denied. The owner's own OpenCode configuration still applies on top (on the owner's Mac it denies `git push*` for every agent). |

Changed 2026-12-21 (`docs/designs/in-place/design_draft.md`): tasks work in
this checkout, on the branch that is checked out, so there is no task branch
to merge and the lead's cwd is always the checkout. The `shell:` line says only
"merge or push only when the owner asks".

Risk: with yolo on, a prompt injected into a file the lead reads can run
any command as the owner (section 12). That is what the owner chose; `/yolo
off` brings back the allowlist.

### 3.4 Profiles

Profiles are "named sets of the chains" today. They become named sets of
the four chains plus an optional mode:

```toml
[profiles.cheap]
mode = "pipeline"          # optional; keep the base [run] mode when absent
lead = ["claude-sonnet"]
planner = ["claude-sonnet"]
reviewer = ["claude-haiku"]
worker = ["deepseek"]
```

- `config::profiles` becomes `BTreeMap<String, Profile>` with
  `Profile { roles: Roles, mode: Option<WorkMode> }`; `apply_profile`
  swaps both, and a profile without `lead` uses its own `planner` chain.
- Each profile table is parsed as its own `RawProfile` (the four chains
  plus `mode`), **not** by flattening `RawRoles`: serde's `flatten`
  cannot be combined with the `deny_unknown_fields` the configuration
  relies on for typo detection. The table stays flat, as today.
- `to_toml`/`save`, `/profile`, `/profile save` and the phone's
  `/profile` read and write the new shape; `check_profiles` validates a
  profile's lead chain and its `mode` value.
- A run's `state.json` keeps only the chains it used (`run_roles`), as
  today; the mode is not stored in a run.

### 3.5 Upgrading from pipeline, and when no lane can lead

An old `config.toml` with no `[run] mode` and no `[roles] lead` runs in
lead mode on the planner chain. The owner loses the planner's
conversation as the lead's context: the first lead turn of a session
that already has a transcript carries the newest 12 messages (at most
8,000 characters, the same `owner:`/`planner:` labels the planner's
prompt uses) so the lead starts with what was said. A waiting plan stays
in the session and runs with `/go` (that `/go` is the last planner turn
of that session). A profile can pin `mode = "pipeline"` for anyone who
wants the old behaviour by default.

When `mode = "lead"` and no lane in `roles.lead` can lead:

- Keep the lanes of `roles.lead` whose harness `can_lead()` and whose
  lane is `direct`; drop the rest.
- If none is left, run today's planner turn for this message and push
  one line, once per session:
  `lead mode: no lane in roles.lead can lead (claude, codex, opencode or copilot can);
  running the planner for this message. Set mode = "pipeline" to make that the
  default.`
- If at least one can lead but it fails (quota, auth, missing binary),
  the turn fails as section 4.5 says; there is **no** silent fallback to
  the planner then, because the owner asked for lead mode and the reason
  matters.

This keeps a `fake`-only test configuration and an old `agy`-planner
configuration working, and it is the one-line notice the owner asked for.

## 4. The lead's turn

### 4.1 Flow

1. The owner's text arrives like today (`CommandAction::SendPlanner`) and
   the tab is not busy. On a busy tab the existing rules apply, except
   that an open `ask_owner` question takes the next typed text as its
   answer (section 8.3).
2. If `mode = pipeline`, or no lane in `roles.lead` can lead, today's
   planner turn runs (section 3.5) and the turn ends here.
3. The screen starts the tab's link (once per tab, section 7) and calls
   `LeadTools::begin_message(base)`: it resets the message budget and the
   message's task usage, clears any declined question, and records
   `base` (the session's latest done run branch, section 9.1) for the
   tasks this message delegates. The task table itself is untouched.
4. The screen spawns `lead::run_turn` on a background thread, as
   `start_planner_turn` does today. `run_turn` walks `roles.lead`,
   builds a `Role::Lead` job with no schema, `persist: true`, the
   `lead.json` session when the lane and account match, and the MCP
   spec; it returns the reply text, the session id and the usage. This is
   a new function beside `turn::run_turn`, not a flag on it: `run_turn`
   hard-codes `roles.planner`, `Role::Planner`, `TURN_SCHEMA`,
   `resume: None` and `persist: false`, and `evaluate_outcome` retries a
   `Done` with no structured value — a lead answer has exactly that
   shape.
5. The harness starts `onerig mcp` from the `--mcp-config` entry
   (section 5.1). Every tool call reaches the screen over the link and is
   answered there (sections 7 and 8); `delegate` tasks run on the tab's
   executor thread (section 9).
6. The job ends; the lead's final text becomes a `planner` transcript
   entry (shown as `planner:`), the reply on screen where a planner
   answer appears today. `lead.json` is rewritten with the lane, account,
   session id and cumulative tokens. A turn ended by stop, kill or an
   idle timeout clears the session id (section 11) so the next turn
   starts cold with the message and the task table.
7. `main_busy` clears, the tab is idle again, and the panel shows the
   tasks the message left.

The turn is one job, not a loop: the lead can call tools as many times as
its harness allows inside that job, and its session carries the context
to the next message.

### 4.2 Prompt

The role prompt is a system-prompt addition (`lead::LEAD_ROLE`), stable
across messages so the prompt cache stays warm:

```text
You are the lead in an onerig chat session on this repository. The owner
talks to you; you decide what gets done.

You can read and search: Read, Glob, Grep, web search and fetch, and
read-only git (git log, git diff, git status, git show, git grep). You
cannot change files yourself and you have no other shell.

Every change is made by a worker through onerig's tools:
- delegate(title, instructions, acceptance, lane?, branch?) starts one
  task and returns its id at once. One task runs at a time; up to 6 tasks
  per owner message.
- wait(task_ids, seconds) tells you how a task ended, with its summary,
  diffstat, branch, the project's check and the review's verdict and
  issues.
- ask_owner(question, choices?) asks the owner; use it for decisions that
  are theirs and when a limit stops you.
- ask_project(project, message, seconds?) sends one message to another
  registered project's session and returns its answer
  (`docs/designs/cross-project/design_draft.md`).

onerig reviews every diff on a model other than the worker's and commits
it only when the review approves. You cannot skip that review.

A task works in this checkout, on the branch that is checked out, and its
commit lands there; there is nothing to merge afterwards. Leave `branch`
out for that. Name a branch only when the owner names one or asks for one,
or when the work must stay off the current branch. (The rest of this
paragraph is in `LEAD_ROLE`.)

Keep tasks small, say what to change and what to leave alone, and give
acceptance criteria a reviewer can check. Answer the owner with what you
did and what you need, not with a restatement of the request.
```

The per-turn prompt carries the state, because the resumed session holds
the conversation:

```text
# Owner message
<the owner's text, verbatim>

# This session's tasks
T1  committed  Add retry to the client  (review: approve)
T2  running    Write the retry test
T3  queued     Update the README

# This message
delegations allowed: 6
token cap: 120000, used 41000   # only when token_cap is set
```

On the first lead turn of a session that has a transcript, a
`# Conversation so far` part (12 messages, 8,000 characters) comes before
the owner's message.

Task lines come from the screen's task table (section 9.6), newest state
first, at most 20; the rest are summarised as `… and 5 older tasks`. A
failed or paused task line adds its reason, so the lead does not have to
ask again. `wait` results and the task lines are the lead's only view of
a task's work inside the message that delegated it: the lead job's
working tree is the one the message started with, and the next message
starts in the worktree the last committed task left (section 4.4). The
owner's answer to question 6 (section 13.2) accepts this.

### 4.3 Session storage

`<session dir>/lead.json`:

```json
{ "v": 1, "lane": "claude-opus", "account": null,
  "session": "1a2b3c4d-…", "tokens": 41230 }
```

Written once per finished lead turn (atomically, as other session files
are). The session id is cleared when the lane or account changes, when
the harness reports "unknown session", when a turn ends by stop or an
idle timeout, and when `/raw` ran on the same lane. A lost session is
retried cold once, like step 18's worker sessions, with the message and
the task table alone. `[run] resume_sessions` governs worker sessions
only; the lead always resumes.

### 4.4 The lead's working tree

Since 2026-12-21 the cwd is the checkout the chat was started in, where the
tasks work and commit too, so the lead always sees their files. Before that:

The lead job's cwd is `session_runs(...).planner_cwd` — the same tree the
planner reads today: the worktree of the session's latest done run, or
the main checkout when there is none. After a task commits, its worktree
is that latest done run, so the next message's lead turn reads the
committed files. A delegated task that is still running or paused is not
in the lead's tree; its state, summary, diffstat and review come from
`wait`.

### 4.5 Quota and failure

The lead chain is walked in order, as the planner chain is today: the
first lane that probes and starts wins. A lane out of quota, not signed
in, or missing is reported and the next lane is tried **in the same
turn**; a lane change starts a **fresh** session (a harness session id
belongs to its lane and account), and `lead.json` is rewritten with the
new lane after the turn answers. The hand-over across a lane switch
(steps 36 and 37: files read, decisions, earlier tasks) is slice 3;
slice 1's cold prompt is the message, the task table and, on a session's
first lead turn, the conversation tail.

A turn that fails on every lane ends like a failed planner turn: one
system line with the last reason, the owner's message stays in the
transcript and can be sent again. Running and queued tasks are untouched
and the next turn finds them in the task table.

### 4.6 `/go` in lead mode

`/go` acts only on a waiting plan (that run is the last planner turn of
the session). With no waiting plan it pushes one line — `no waiting plan;
the lead's tasks are resumed by the lead` — instead of today's
`latest_resumable`: a delegated run is never resumed behind the lead's
back (section 9.7).

## 5. Harness flags

### 5.1 `claude` — the slice 1 lead

Checked against `claude --help` on 2026-12-08:

| Flag | What the help says | Effect on a lead job |
|------|--------------------|----------------------|
| `--mcp-config <configs...>` **[help]** | "Load MCP servers from JSON files or strings (space-separated)". | Carries `onerig`. |
| `--strict-mcp-config` **[help]** | "Only use MCP servers from --mcp-config, ignoring all other MCP configurations". | The user's own MCP servers stay out. |
| `--safe-mode` **[help]** | "Start with all customizations (CLAUDE.md, skills, installed plugins, hooks, **MCP servers**, …) disabled". | **Blocks MCP servers: never passed to a lead job.** |
| `--restricted` **[help]** | "…ignores user, project and local settings files (managed settings and --settings still apply; add --strict-mcp-config to skip MCP servers too)… removes the built-in tools that run commands or code … and WebFetch unless --tools names them…". | Passed instead of `--safe-mode`: it keeps the owner's and the repository's settings-file hooks out while MCP from `--mcp-config` still loads. `Bash` and `WebFetch` are named in `--tools`, so they stay available under the allowlist. |
| `--tools <names...>` **[help]** | "Built-in tools to make available". | Replaces the default set, so `Bash` must be named for the git allowlist to work. |
| `--allowedTools` **[help]** | Accepts `Bash(git log:*)` patterns. | The git allowlist and the MCP tool names. |
| `--resume [id]` **[help]** | Resume a conversation by id. | Used from `lead.json`. |
| `--no-session-persistence` **[help]** | "the session will not be persisted". | Must be absent; the adapter today pushes it for every job except a persisting worker. |

The lead job's argv:

```text
claude -p
  --model <lane.model> --effort <lane.effort>
  --output-format stream-json --verbose
  --permission-mode dontAsk
  --restricted
  --tools Read Glob Grep Bash WebSearch WebFetch
  --allowedTools Read Glob Grep WebSearch WebFetch
                 mcp__onerig__delegate mcp__onerig__wait
                 mcp__onerig__ask_owner
                 Bash(git log:*) Bash(git diff:*) Bash(git status:*)
                 Bash(git show:*) Bash(git grep:*)
  --disallowedTools AskUserQuestion Agent Task
  --mcp-config '{"mcpServers":{"onerig":{"command":"<abs onerig>","args":["mcp","--session","<session id>"],"env":{}}}}'
  --strict-mcp-config
  --append-system-prompt <LEAD_ROLE>
  [--resume <lead session id>]
```

Delta against today's planner job (which stays byte-for-byte as it is,
`--safe-mode` included):

| Planner job today | Lead job |
|-------------------|----------|
| `--safe-mode` | `--restricted` (settings-file hooks out; MCP still loads) |
| — | `--strict-mcp-config --mcp-config <json>` |
| `--tools Read Glob Grep` | `--tools Read Glob Grep Bash WebSearch WebFetch` |
| `--allowedTools Read Glob Grep` | plus the 3 MCP tool names and 5 `git` patterns |
| `--disallowedTools AskUserQuestion Agent` | plus `Task` |
| `--json-schema <turn schema>` | none: the answer is prose for the owner |
| `--no-session-persistence` | absent; `--resume <id>` on later turns |

- The MCP tool names are `mcp__<server>__<tool>` with the server named
  `onerig`, so the allowlist entries are exactly
  `mcp__onerig__delegate`, `mcp__onerig__wait` and (slice 2)
  `mcp__onerig__ask_owner`, `mcp__onerig__status`,
  `mcp__onerig__second_opinion`.
- `--permission-mode dontAsk` denies everything not pre-approved, so a
  `Bash` command outside the five patterns is refused by the harness and
  shows up as a `Blocked` event, which the owner already sees.
  `--restricted` also confines the file tools to the working directory.
- `Bash` is in `--tools` **only** so the five `git` patterns can be
  allowed; without a pattern, `Bash` stays denied.
- The command in the MCP config is the absolute `onerig` binary the
  screen runs (the same `exe` `/update` and step 49's resolver use), so a
  different `PATH` in the child cannot start another binary.
- `runner::Job` gains no field. The adapter keys its argv on
  `Role::Lead`: the tool sets, `--safe-mode` and session persistence are
  all role-dependent today. The lead turn writes
  `<session dir>/mcp-client.json` (the JSON above) just before the job,
  and the adapter passes that path, so the argv stays short and a person
  can read the file. The lead job's idle limit comes from the
  configuration it was built with: the tab hands `lead::run_turn` a
  clone whose `[run] idle_timeout` is `ask_seconds + 60` (section 3.3),
  so no per-job field is needed and every other job's limit is
  untouched. `--no-session-persistence` becomes
  `if !(job.persist && matches!(role, Worker | Lead))`, which keeps every
  planner, reviewer and non-persisting worker job byte-identical.
- Residual, to be checked live (section 17): `--restricted` is documented
  to ignore settings files, not `CLAUDE.md`; whether a `CLAUDE.md` still
  loads as context is unverified, and it is text, not code. Repository
  settings that would widen permissions are not loaded, so the "no shell
  beyond the git allowlist" claim rests on `--tools` + `--allowedTools` +
  `dontAsk`, not on repository content.

### 5.2 `codex` (slice 4)

Built 2026-12-12; the keys were checked against Codex's
`codex-rs/config/src/mcp_types.rs` (npm `@openai/codex` 0.177.3). The lead
job is today's read-only codex job (`--sandbox read-only`, or
`-c sandbox_mode="read-only"` after `exec resume <id>`, the role prompt on
stdin) plus, before `--model`:

```text
-c mcp_servers.onerig.command="<abs onerig>"
-c mcp_servers.onerig.args=["mcp","--session","<id>","--wait-max","45"]
-c mcp_servers.onerig.tool_timeout_sec=960
-c mcp_servers.onerig.default_tools_approval_mode="approve"
-c mcp_servers.onerig.enabled_tools=["delegate","wait","ask_owner"]
```

The command and arguments come from `mcp-client.json` (written by the turn,
read back by `lead::turn::mcp_server`). Codex defaults `tool_timeout_sec` to
60 s, which would cut `ask_owner`; 960 covers its 900 s maximum. `codex
exec` cannot ask for a tool's approval, so the three tools are approved.
`wait` stays capped at 45 s (section 8.2) in case a Codex version ignores
the timeout.

### 5.3 `opencode` (slice 4)

Built 2026-12-12 against OpenCode 2.4.1. The lead job is today's `--agent
plan` job (`--session <id>` when resuming, the role prompt on stdin) with
`OPENCODE_CONFIG_CONTENT` holding, on top of the gateway configuration on a
gateway lane:

```json
{"mcp": {"onerig": {"type": "local", "command": ["<abs onerig>", "mcp", "--session", "<id>"],
                    "enabled": true, "timeout": 960000}},
 "permission": {"edit": "deny", "task": "deny", "todowrite": "deny",
                "webfetch": "allow", "websearch": "allow",
                "bash": {"*": "deny", "git log*": "allow", "git diff*": "allow",
                         "git status*": "allow", "git show*": "allow", "git grep*": "allow"}}}
```

`timeout` is in milliseconds; OpenCode defaults an MCP request to 5000,
which would cut `wait` and `ask_owner`. OpenCode merges this with the
owner's own configuration, so their own MCP servers may still load; to be
seen in the live turn.

Checked again on 2.4.6 (2026-12-14, no model call): only a server started
with the caller's environment reads `OPENCODE_CONFIG_CONTENT`, which the
job's `--standalone` gives it; the background service does not. 2.4.6
migrates these 1.x keys on load (`mcp.servers.onerig`, `permissions` rules
with `shell` and `subagent`, `timeout` into `startup`, `catalog` and
`execution`) and appends the rules after the owner's own, last match wins.

A live lead-shaped turn on 2.4.6 (2026-12-14, owner's go-ahead,
`opencode run --format json --archived --standalone --agent plan` with the
lead's permissions and a stand-in stdio server in `mcp.onerig`) started
the server, listed `status` and called it; the model answered its text.
The owner has no MCP servers of their own in
`~/.config/opencode/opencode.json`, so whether one still loads beside
onerig's is unseen. A live worker turn the same day had `git push`
refused by a permission rule and `rm -rf` allowed by the last matching
rule even though the owner's file denies it.

### 5.4 Which harnesses can lead

| Harness | Lead | Why |
|---------|------|-----|
| `claude` | slice 1 | `--mcp-config`, `--strict-mcp-config`, `--resume`. |
| `codex` | slice 4, built | `-c mcp_servers…`, `exec resume`. |
| `opencode` | slice 4, built | `mcp` in its configuration, `--session`. |
| `agy` | no | No MCP server and no session resume checked. |
| `pi` | no | Worker-only today; no MCP server. |
| `hermes` | no | Worker-only today; no MCP server checked. |
| `command` | no | A generic argv program with no MCP or resume contract. |
| `fake` | no | Tests only; it replays a script and cannot speak MCP. |

`HarnessKind::can_lead()` is the one place a later slice extends; it
lives beside `HarnessKind::name`, not in a chat module.

## 6. `onerig mcp --session <id>`

### 6.1 Command and lifetime

A hidden subcommand (like `onerig __guard`) that a harness starts over
stdio. `mcp` declares its own `--session` argument; the top-level
`--session <ID>` (which opens a tab) is a different flag and must not be
confused with it, so a parse test covers both orders. It reads
`<session dir>/mcp.json` (section 7.1), connects to the screen, and
serves MCP on stdin/stdout until stdin closes or the screen disconnects.
It prints nothing on stdout except JSON-RPC messages; diagnostics go to
stderr. `--session` accepts the id or an absolute session directory; the
id must be one path component (no separators, no `..`).

### 6.2 JSON-RPC surface

MCP over stdio: newline-delimited JSON-RPC 2.0 messages, one per line, no
embedded newlines, no `Content-Length` framing. Slice 1 answers:

| Method | Answer |
|--------|--------|
| `initialize` | `protocolVersion` (the client's when it is a known version, else `2025-06-18`), `capabilities: { tools: {} }`, `serverInfo: { name: "onerig", version: <crate version> }`. |
| `notifications/initialized` | no answer (a notification). |
| `ping` | `{}`. |
| `tools/list` | the tools of section 8 that this slice implements. |
| `tools/call` | one tool result, `content: [{type:"text", text: …}]`; a tool that refuses returns `isError: true` with a sentence in `text`. |
| anything else | JSON-RPC error `-32601` (method not found); bad params `-32602`. |

A request that is not an object, or has no `method`, gets `-32600`. Batch
arrays are not supported (MCP does not use them). Notifications never get
a response. The dispatch is a pure function of (request, backend) so the
gates and the mutation run can bite on it.

### 6.3 No new dependency

The server is about 150 lines of `serde_json` plus `std::io`: a line
reader, dispatch, schema constants, and a `ToolBackend` trait so the same
server runs in the MCP process (forwarding to the link) and in unit tests
(a closure). No MCP crate is added: the ones that offer this bring
`tokio` (the workspace has none) or a client/server split we would not
use. `serde_json` is already a dependency.

### 6.4 Failing cleanly

The link's answers and what `onerig mcp` turns them into are one table in
section 7.4; there is no second copy here.

- No endpoint file, unparsable endpoint, or a refused connection: exit 2
  after one stderr line,
  `onerig mcp: the chat screen for session <id> is not running`. Nothing
  is written to stdout.
- The screen stops or closes the link: an in-flight call returns
  `-32603` with the link's message; the server exits 0 when stdin
  closes; a later call in the same process gets `-32603` again instead
  of blocking.
- A wrong or missing token is refused on every call with `unauthorized`
  (section 7.4); no other token is tried.

## 7. The local link

### 7.1 The endpoint file

`<session dir>/mcp.json`, written when the tab's link starts and removed
when the tab closes or the screen exits; mode `0600`, in the session
directory that is already `0700`:

```json
{ "v": 1, "session": "20261208-…-1234", "pid": 4711,
  "transport": "unix", "path": "C:\\…\\sessions\\…\\mcp.sock",
  "port": 0, "token": "<64 hex characters>" }
```

`transport` is `unix` or `tcp`; `path` is used for `unix`, `port` (with
`path` empty) for `tcp`. The token is 32 bytes from `getrandom` (already
a dependency of `onerig-core`), hex encoded, made once per link start.
The file is written atomically (temporary name, then rename) so a reader
never sees half a file. A second `mcp.json` whose pid is alive is refused
rather than overwritten; a dead one is replaced.

### 7.2 Unix

- A `UnixListener` at `<session dir>/mcp.sock`. The socket file is
  `chmod 0600` right after bind; the session directory is `0700`, so only
  the owner's user can traverse to it.
- The client refuses a socket that is not a socket, whose owner uid is not
  ours (`libc::geteuid`), or whose mode has any group or other bit. It
  says which check failed.
- A stale socket file (no listener) is removed at the next start, once
  the checks show it is ours and nothing is listening.

### 7.3 Windows

Windows has no Unix sockets in `std`, and the workspace does not add a
Win32 dependency for pipes just for this. The equivalent is:

- a `TcpListener` bound to `127.0.0.1:0` (loopback only, never `::` and
  never a public interface), the port written into `mcp.json`;
- the same 32-byte token, checked on every connection;
- the endpoint file inside the session directory under the user's own
  data home, so its ACL is the profile's (owner and administrators), not
  a shared folder's.

The token is the boundary against other users on both platforms; Unix
adds the socket's owner and mode check. The `windows-latest` CI job
compiles and runs the same tests through the `tcp` transport; the
ownership and mode tests are `#[cfg(unix)]`, and the Windows test asserts
the loopback bind and a refused wrong token. No test or production path
opens a port on another interface.

### 7.4 Protocol, authentication and what the harness sees

One connection per tool call, newline-delimited JSON:

```text
client → {"v":1,"token":"<hex>","tool":"delegate","args":{…}}
server → {"v":1,"ok":true,"result":{…}}      or
         {"v":1,"ok":false,"error":"unauthorized"|"stopping"|"gone"}
```

The token is compared over all bytes without early exit. The screen's
answer to `onerig mcp` is fixed:

| Link answer | `onerig mcp` returns to the harness |
|-------------|--------------------------------------|
| `unauthorized` | the tool call is a refusal: `isError: true`, text `unauthorized`; the server keeps serving so the harness sees the reason on every call. |
| `stopping` / `gone` | `-32603` with the same word; a later call gets `-32603` at once. |
| connection refused before the handshake | exit 2, `onerig mcp: the chat screen for session <id> is not running`. |
| a tool's `ok:false` | `tools/call` result with `isError: true` and the text. |

An authenticated unknown tool is a tool error, not a panic. One request
line is capped at 256 KiB; above it the connection closes. `wait` holds
its connection open, which is why the cap is on the request line, not on
time.

### 7.5 Thread model

The screen never blocks on the link:

- One **listener thread** per tab: bind, accept, read the handshake,
  check the token, then hand the connection to a **handler thread**.
- One handler thread per connection. `wait` and `ask_owner` park there on
  a `Condvar` with the request's deadline; nothing else.
- Results, tool lines and questions reach the UI as `BgEvent`s on the
  channel the screen already drains, so the panel keeps drawing, Esc is
  read, and an answer can be typed while a call is parked.
- `LeadTools::stop()` wakes every parked handler (declined question,
  current task states, `stopping`), and the listener closes. The tab's
  close does the same and marks queued tasks `stopped`.

No link code runs on the UI thread. A test drives Esc while a `wait` is
parked and asserts the screen redrew.

### 7.6 What the token is and is not

- Other OS users are excluded by the socket's mode and owner check
  (Unix) and by the endpoint file's ACL (Windows).
- Processes of the owner's own user — the lead harness, a worker, any
  script — can read `mcp.json` and therefore the token. That is by
  design: the file is theirs. The token stops another **user** and a
  process that has only the port/socket, not another same-user process.
- So the real limits on a same-user process are the worker guard, the
  enforced review (section 9.1) and one task at a time; the link is not
  an authorization boundary inside the owner's account. Stating it is
  cheaper than pretending otherwise.

## 8. The tools

All results are one compact JSON object as text, so the lead can read
fields instead of parsing prose. A refusal is `isError: true` with a
sentence; a task's failure is a **result**, not a tool error.

### 8.1 `delegate`

```json
{
  "name": "delegate",
  "description": "Give one task to a worker in this repository. Returns a task id at once; the task is queued behind any running one. Every diff is reviewed by another model before onerig commits it.",
  "inputSchema": {
    "type": "object",
    "properties": {
      "title": {"type": "string", "description": "One line, at most 100 characters."},
      "instructions": {"type": "string", "description": "What to change, the files or paths you found, and what to leave alone."},
      "acceptance": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "How a reviewer can tell it is done."},
      "lane": {"type": "string", "description": "Optional worker lane from status(); omit to let onerig choose."},
      "branch": {"type": "string", "description": "Omit to work on the branch that is checked out, which is the normal case. A name switches the checkout to that branch, creating it when it is new."}
    },
    "required": ["title", "instructions", "acceptance"],
    "additionalProperties": false
  }
}
```

Result: `{"task_id":"t3","state":"queued","message":"delegated T3: Add retry to the client"}`.

Refused (tool error, no run): title empty or over 100 characters;
instructions empty; no acceptance criteria; an unknown, `off`, manual or
non-worker lane; the message budget spent; the token cap passed; the
screen stopping. The budget's refusal text is
`delegation limit reached (6 per owner message); ask the owner with
ask_owner, or finish this message`.

### 8.2 `wait`

```json
{
  "name": "wait",
  "description": "Wait until every named task is committed, failed, paused or stopped, or the time is up. Returns each task's state, the worker's summary, git diff --stat, its branch, the check's result and the review's verdict and issues.",
  "inputSchema": {
    "type": "object",
    "properties": {
      "task_ids": {"type": "array", "items": {"type": "string"}, "minItems": 1},
      "seconds": {"type": "integer", "minimum": 1, "maximum": 120, "default": 30}
    },
    "required": ["task_ids"],
    "additionalProperties": false
  }
}
```

- Terminal states: `committed`, `failed`, `paused`, `stopped`. `queued`
  and `running` are pending; `wait` returns when **all** named tasks are
  terminal or the budget expires, and reports `timed_out: true` when the
  budget expires with pending tasks. It does not return early on a
  queued task, so a `delegate` followed by `wait` is one call, not a
  spin.
- Per state, the keys: pending → `id`, `state`, `run`; terminal → plus
  `summary`, `diffstat`, `branch`, `check`, `review`, `commit` (each
  `null` when the task never reached it). `paused` adds
  `{"reason": "quota"|"no_lane"|"attempts_exhausted"|"interrupted"|…,
  "message": "…"}` and keeps the last `review` and its issues.
- `seconds` is capped at 120. Claude's stdio MCP tools have no
  per-request timer (total about 28 h, idle 30 min, docs 2026-12-08), so
  Claude can wait 120 s. Codex gives one tool call 60 s
  (`tool_timeout_sec`, default 60), so a Codex lead's `tools/list`
  publishes `maximum: 45` instead (slice 4); the schema is generated per
  lead lane, not a constant: the codex adapter starts `onerig mcp` with
  `--wait-max 45`, which sets the published maximum and cuts a longer
  `wait` before it reaches the screen.
- An unknown id is a tool error naming it; a mix returns the known tasks
  and lists the unknown ids in `unknown`.
- A task that was `running` when the screen died is reconciled to
  `stopped` at the next start (section 9.6); `wait` never blocks on a
  task no executor owns.

Example:

```json
{"timed_out": false, "unknown": [], "tasks": [
  {"id": "t1", "state": "committed",
   "run": "20261208-…-1234", "branch": "onerig/20261208-…-1234",
   "summary": "Added the retry loop to src/client.rs.",
   "diffstat": " src/client.rs | 24 ++++++++++++++++++--\n 1 file changed, 22 insertions(+), 2 deletions(-)",
   "check": {"command": "cargo test", "passed": true, "exit_code": 0, "tail": "…"},
   "review": {"verdict": "approve", "summary": "Good.", "issues": []},
   "commit": "3f2a1bc"}
]}
```

### 8.3 `ask_owner` (slice 1, minimal)

```json
{
  "name": "ask_owner",
  "description": "Ask the owner a question; the turn waits for the answer. Use it for decisions that are the owner's and when a limit stops you.",
  "inputSchema": {
    "type": "object",
    "properties": {
      "question": {"type": "string", "description": "One question, with the choice you would make and why."},
      "choices": {"type": "array", "items": {"type": "string"}, "maxItems": 4,
                  "description": "Optional short answers; the owner may still type anything."},
      "seconds": {"type": "integer", "minimum": 10, "maximum": 900, "default": 300}
    },
    "required": ["question"],
    "additionalProperties": false
  }
}
```

- The screen shows the question in the tab as a system line, sets
  `Chat.pending_question`, and the **next submitted text** is the answer
  even though `main_busy` is `lead`; Esc declines. The pair is recorded
  as the `owner` entry (so it is part of the conversation) and a system
  line; the answer is not a delegation and not a planner turn.
- `seconds` is `min(the argument, [lead] ask_seconds)`; the schema's
  `default` is the setting. A second question while one is open is
  refused with a tool error.
- Answer `{"answered": true, "answer": "<text>"}`; on timeout, Esc or a
  stop: `{"answered": false, "declined": true}` and the lead decides.
- The lead job's idle limit is `ask_seconds + 60` (section 3.3), so the
  default configuration does not kill the job while the owner answers.
- Slice 1 shows the question in the tab only; the phone and the web page
  get it in slice 2 (section 10.3).

### 8.4 `second_opinion` (slice 2, designed here)

`{question, task_id?, lane?}` runs one read-only reviewer job (Role
`Reviewer`, no schema, `Read`-only tools plus the task's diff when
`task_id` is given) on the reviewer chain, skipping lanes whose vendor is
the lead's, and returns `{lane, answer}`. It never commits and never
changes a task's state.

### 8.5 `status` (slice 2, designed here)

No arguments; returns `{mode, lead_chain, delegations_left, tasks,
lanes}` where `lanes` is today's panel data (name, harness, status,
quota) and `tasks` is the section 8.2 shape without `summary`/`diffstat`.

## 9. How `delegate` reuses the run machinery

### 9.1 One task is a run

`delegate` builds `Plan { tasks: [Task { id: "lead-1", title,
instructions, acceptance, lane, from_owner: false }] }` and calls
`run::start_with(&task_config, &repo, NewRun { goal: title,
plan: Some(plan), base }, env)` on the tab's executor thread — the same
call `/go` makes, with the one task the lead wrote instead of the
planner's plan. There is no second execution path:

- **Checkout and branch**: the checkout the chat was started in, on its
  current branch or the one `branch` names, so tasks build on each other by
  themselves (`docs/designs/in-place/design_draft.md`). Only a run with a
  worktree of its own starts from the base `begin_message` recorded (the
  session's latest **done** run branch) or the last commit of this message.
- **Worker guard** (step 17): the worker job gets the guard like any
  other; a blocked command is a `Blocked` record, shown to the owner.
- **Check** (step 20): `[run] check` runs after the worker attempt and
  before review, as today.
- **Quota fallback and hand-over** (steps 14b, 29, 36, 37): the worker
  chain walks in order; a lane out of quota moves the task on with the
  hand-over the run already builds.
- **Review and commit**: the reviewer chain judges the diff, with today's
  fix rounds; an approved task is committed to `onerig/<run id>`; a
  rejected one is retried, then the run pauses `attempts_exhausted`.
- **Review on another model** (owner's decision): the task's config sets
  `[run] review_other_model = true` (new, default `false`, so pipeline
  runs are untouched). `run::review::ask_reviewer` then orders the
  reviewer chain as given and skips every lane whose harness **and**
  model equal the worker lane's (for a test-only `fake` lane, whose
  model is unset, the lane name stands in). If no lane is left the run
  pauses with `no_lane` and the message
  `no reviewer lane on a model other than <worker lane>`; it never falls
  back to the worker's own model. A test pins approve, skip and
  no-reviewer-left.
- **The lead cannot approve, commit, merge or push anything**: there is
  no tool for it. Nothing is merged or pushed, as today; the branch is
  in the result and in the log.

### 9.2 One at a time

The tab has one executor thread and a FIFO queue. `delegate` appends and
returns; the executor runs one run at a time to completion (or pause),
then marks the task and wakes waiters. A second `delegate` while one runs
is `queued`, never concurrent, which keeps one worktree and one run lock
at a time (owner's decision for this slice).

### 9.3 The run's environment

`Env { git, runner, clock, pid, stop, sink, data_home }` is built exactly
as `Tab::start_run` builds it today. The sink sends each `LogRecord` to
the screen (`BgEvent::MainRecord`), so the transcript, formatter, panel
and milestones behave as for any run. The executor owns a `Lanes` built
for the tab; a lead turn's own `Lanes` is separate, so the two never
share a runner (as with `/btw`).

### 9.4 Verdict, check and summary

When the run ends, the task's record is filled from `Finished.state` and
the records the sink captured:

| Field | Source |
|-------|--------|
| `state` | `queued` (accepted, not started), `running` (executor picked it), `committed` (`Exit::Done` **and** a commit record), `failed` (`Exit::Failed`, or `Done` with no commit), `paused` (`Exit::Paused`, reason from `state.paused`), `stopped` (the halt was set before its run started, or the screen restarted). |
| `run` | `Finished.run_id`. |
| `branch` | `Finished.state.branch`. |
| `commit` | the last `StateEvent::Commit { hash, .. }`. |
| `review` | the last `StateEvent::Verdict { verdict, summary, issues }`. |
| `check` | the last `StateEvent::Check { command, passed, exit_code, tail }`. |
| `summary` | `state.last_output_tail` (the last worker attempt's text), cut at 4 KiB. |
| `diffstat` | `Git::task_diff(worktree, state.task_base)`'s stat, cut at 4 KiB. |
| paused | `state.paused.reason.name()` and `message`. |

### 9.5 Failure of the executor itself

A panic in a task's run is caught (as `start_run` catches it today), the
task becomes `failed` with the panic text, the executor continues with
the next task, and the owner sees one system line. A git error is
`failed` with its message.

### 9.6 The task table and its files

`LeadTools` keeps `BTreeMap<String, TaskRecord>` for the session, in
memory, and writes `<session dir>/tasks.json` on every change:

```json
{ "v": 1, "next": 4,
  "tasks": [
    {"id": "t3", "title": "Add retry", "state": "committed",
     "run": "…", "run_task": "lead-1", "branch": "onerig/…",
     "commit": "3f2a1bc", "summary": "…", "diffstat": "…",
     "check": {"command": "cargo test", "passed": true, "exit_code": 0, "tail": "…"},
     "review": {"verdict": "approve", "summary": "…", "issues": []},
     "paused": null}
  ]}
```

- `t<n>` is the tool-facing id and the table key, never reused; `lead-1`
  is the run's own plan-task id and is never shown to the lead or owner.
- Only the screen writes the file; replay, the prompt and the panel only
  read it.
- At start, every task left `queued` or `running` is reconciled to
  `stopped` with `message: "the screen restarted"`, because no executor
  owns it any more.

### 9.7 The session's run records

`session_runs` derives the base branch and the planner's tree from the
transcript's `Run` records, and `latest_resumable` from their states. A
delegated task therefore writes one `Run { run, lead: true }` record when
its run starts (`lead` is a new serde-defaulted field). `session_runs`
counts a lead run for `latest_done_branch` and `planner_cwd` and **never**
for `latest_resumable`; `waiting_plan` already ignores run records. That
is what makes task 2 start on task 1's branch and keeps `/go` from
resuming a delegated run (section 4.6). A test covers both consumers.

## 10. What the owner sees

### 10.1 Transcript

One line per tool call, before its result exists, plus one when it
returns:

```text
lead → delegate  T3 "Add retry to the client" · queued
lead → wait      T3 running (30s) · still running
lead → wait      T3 committed 3f2a1bc · review approve
lead → ask_owner "Merge or stop here?" — waiting
lead → ask_owner answered: "stop here"
```

The delegated run's own lines (lane selected, attempt, check, review,
commit) appear through the existing `LogFormatter`, exactly as a `/go`
run's do, and the panel's active run follows them. Tool lines are
`System` transcript entries, so they replay with the session and stay out
of both prompts' conversation text. `main_busy` is `lead` for the turn;
the run's own records carry the task's progress, so no second busy field
is added.

### 10.2 Panel

The panel keeps its lane list and quota columns. Its role summary gains
`lead:`. While a lead turn runs, `main_busy` is `lead`; while a delegated
task runs, `task_busy` is that task and the panel's active run is that
task's run (its id and phase), so the owner sees what a pipeline run
shows. With `token_cap` set, one row reads `lead 3/6 · 41k` (delegations
used of the message budget, tokens against the cap).

### 10.3 Phone and web page

Slice 2 mirrors the tool lines and the question to the phone (26/26c) and
the web page (26b), with the question's choices as buttons. Slice 1 keeps
them in the tab. The delegated run's own milestones already reach the
phone and the web page, because they go through the `MainRecord` path
those channels read. **A question asked from a remote message is a slice
1 gap**: the phone's text enters the tab as an owner message, and if the
lead is parked in `ask_owner` the owner cannot see the question from the
phone; it times out and the lead continues without it. The design states
it rather than hiding it, and slice 2 closes it first.

## 11. Esc stops the lead and pauses its tasks

Esc was not bound in the chat screen (only `/stop` and Ctrl-C produced
`StopMain`); slice 1 binds `KeyCode::Esc` to `StopMain` when the input is
empty and no picker or slash menu is open, and the session picker and
`/raw` keep their own Esc. What `StopMain` does:

1. The harness process group is killed by the driver, as for a planner
   turn. `onerig mcp` is normally in that group and dies with it.
2. The screen calls `LeadTools::stop()`: every parked handler wakes and
   answers (an open question is `declined`, a `wait` gets the tasks'
   states and `stopping`), and the listener closes, so a call that
   survives the kill still gets an answer. If the MCP child died with the
   harness, those answers are never delivered — the lead's next turn
   reads the outcome from the task table, which is why the screen does
   both.
3. The executor sees `halt.is_set()` in its `Env.stop`: a running run
   pauses `interrupted` at its next boundary (today's rule) and its task
   becomes `paused`; queued tasks become `stopped` without starting.
4. `lead.json` clears its session id, because a killed job may end with
   a tool call and no result (the state step 18 avoids resuming for
   workers).
5. The next owner message clears `stop`, starts a new lead turn cold
   (message + task table) and the lead finds its paused tasks there.

Nothing is committed after a stop that had not already been committed by
an approved review.

## 12. Security, cost and risks

| Risk | Bound by | Residual |
|------|----------|----------|
| The lead reads too much or runs commands | `--restricted`, `--tools`, `--allowedTools` with five `git` patterns, `dontAsk` (5.1) | `CLAUDE.md` may still load as text; live check owed (17) |
| `[lead] yolo` (default on) lets the lead run any command | The owner's choice (3.3a); `/yolo off` restores the row above; code changes still go through `delegate` and review | A prompt injected into a file the lead reads can run commands as the owner |
| A same-user process starts workers | worker guard, enforced review, one task at a time (7.6, 9.1) | Accepted; the endpoint file is the owner's |
| Another user reaches the link | socket owner/mode (Unix), endpoint ACL and token (Windows) (7.2, 7.3) | A shared data home is out of scope |
| The user's own hooks or plugins run | `--restricted` ignores user, project and local settings files (5.1) | Managed settings still apply; live check owed |
| Cost | one resumed session, `[lead] delegations`, `token_cap`, the panel row (3.3) | The cap cannot see the current job mid-job |
| Runaway delegation | message budget, one task at a time, no task-spawns-task tool (3.3, 9.2) | A lead that loops just runs out of budget |
| Stale endpoint | pid check, atomic replace, exit 2 when the screen is gone (6.4, 7.1) | A crashed screen leaves a file the next start replaces |
| A paused task's uncommitted work | It stays uncommitted in the checkout | The next task leaves files it does not change uncommitted; `onerig resume <run id>` continues the paused one, and the pause message names the run |

## 13. Open questions 5 to 7 — proposals

Marked **proposed, owner to confirm**; slice 1 is built on them, so
changing one changes the slice, not the design.

### 13.1 Question 5: the default limits

**Proposed, owner to confirm: 6 delegations per owner message, and a
token cap that is off by default (`token_cap = 0`).**

Why 6: a message that needs a plan, three implementation tasks, a fix
round and a final check is six; more usually means the message was a
project, which should be split by the owner. Why no cap by default: the
lead's own session is the expensive part, and a token figure that
silently stops work is worse than the owner seeing `lead 6/6` and
replying. Both are configuration, so an owner who wants 3 or 120000 sets
it.

### 13.2 Question 6: what `wait` returns

**Proposed, owner to confirm: the summary, `git diff --stat`, the
branch, the check's result and the review's verdict and issues — not the
whole diff.** The lead reads the committed files in the worktree the
next message starts in (section 4.4), which keeps its context small and
its cost down; a whole diff in a resumed session is paid for on every
later message. Inside the message that delegated the task, the lead's
tree is the one the message started with, so it decides from the summary
and the review. A `diff(task_id)` or `read_task(task_id, path)` tool is
a candidate for slice 2 if the owner wants in-turn reading.

### 13.3 Question 7: `/mode` or configuration only

**Proposed, owner to confirm: configuration and profiles only for now;
`/mode` later.** A mode switch mid-session changes what plain text means
and where conversations live; doing it right needs the pipeline's waiting
plan and the lead's tasks shown side by side, which is slice 5. Until
then `mode` is one line in `config.toml` or a profile, both already
edited by `/model` and `/profile`.

## 14. What changes where

New code goes in new files; `chat/mod.rs` (1,869 lines), `chat/tabs.rs`
(3,302) and `main.rs` (1,457) only gain a call.

| File | Contents |
|------|----------|
| `crates/onerig-core/src/lead/mod.rs` (new) | `LEAD_ROLE`, the per-turn prompt, `TaskRecord`/`TaskState`, `LeadLimits`, `LeadTools` (budget, open question, dispatch, `begin_message`, `stop`), `describe_call`. |
| `crates/onerig-core/src/lead/host.rs` (new) | the listener's accept loop, the tool handler threads, the one-task executor, `HostEvent`, the task record's provenance. |
| `crates/onerig-core/src/lead/link.rs` (new) | `Endpoint` (`mcp.json` read/write, token), the Unix/TCP listener and client, the handshake and request line, the 256 KiB cap, `wake`. |
| `crates/onerig-core/src/lead/turn.rs` (new) | `run_turn`: walks `roles.lead`, writes `mcp-client.json`, builds the `Role::Lead` job, returns text, session id and usage. |
| `crates/onerig-core/src/mcp.rs` (new) | JSON-RPC 2.0 dispatch, the `ToolBackend` trait, the tool schemas, `serve_stdio`. |
| `crates/onerig-core/src/runner.rs` | `Role::Lead`. |
| `crates/onerig-core/src/adapter/claude.rs` | the `Role::Lead` argv (section 5.1); `--no-session-persistence` gated on `job.persist`; `role_prompt` for the lead. |
| `crates/onerig-core/src/run/review.rs` | `[run] review_other_model` filter (section 9.1). |
| `crates/onerig-core/src/config.rs` | `WorkMode`, `[run] mode`, `[lead]`, `Roles::lead`, `Profile`, `review_other_model`, `RawProfile`, `to_toml`. |
| `crates/onerig-core/src/session.rs` | `TranscriptEntry::Run { lead }`, `session_runs` (section 9.7). |
| `crates/onerig-core/src/turn.rs` | unchanged; the lead has its own turn function. |
| `crates/onerig/src/chat/lead_mode.rs` (new) | per tab: the core `Host`, its events drained into the tab, and the runner factory the host runs tasks with. |
| `crates/onerig/src/chat/mod.rs` | the dispatch on `mode`, the fallback notice, the lead turn's thread, `lead.json`, the answer path, Esc. |
| `crates/onerig/src/chat/state.rs` | `pending_question`, `task_busy`, the Esc binding, the answer submit path. |
| `crates/onerig/src/mcp_cmd.rs` (new) | `onerig mcp`: endpoint, link client, `serve_stdio`. |
| `crates/onerig/src/main.rs` | the hidden `mcp` subcommand (its own `--session`). |

Every new file stays under 800 lines; the pure functions the gates and
the mutation run bite on are `mcp::dispatch`, `link::read_request`,
`LeadTools::delegate`, `LeadTools::wait_result` and
`TaskRecord::from_finished`.

## 15. Tests and gates

Every slice is test-first and passes, before each commit:
`cargo fmt --all -- --check`;
`cargo clippy --workspace --all-targets -- -D warnings`;
`cargo test --workspace --no-fail-fast`;
`crapper --changed --threshold 10` (each changed non-test function below
10);
`dryer --changed` (no duplicate lines);
`mutator` on the changed production lines in the `target/mut` copy after
deleting `.metrics/mutate`, plus one mutant no test can catch, which must
SURVIVE.

No live harness is started. The tests, each mapped to a slice in section
16:

1. **MCP over stdio, end to end** (`crates/onerig/tests/lead_mode.rs`):
   the test is the scripted fake lead harness. It starts the screen's
   `LeadMode` in-process with a `FakeRunner`, then spawns the real
   `onerig mcp --session <id>` (the integration test's
   `CARGO_BIN_EXE_onerig`), and performs `initialize`, `tools/list`,
   `delegate`, `wait` over its stdin/stdout. It asserts the task
   committed, the branch has the commit, and the result carries
   summary/diffstat/check/review. This is the gateway's
   `examples/harness_check.rs` pattern with the test as the harness.
2. **A rejected review never commits**: a worker step writes a file, the
   reviewer answers `revise` until attempts are exhausted; the branch has
   no task commit and the task is `paused` with the issues.
3. **Review on another model**: a reviewer lane with the worker's own
   harness and model is skipped; the next lane approves; with no other
   lane the task pauses `no_lane` and names the worker.
4. **Wrong token and another user's socket**: a tampered token is
   refused by the link; on Unix a socket with group/other bits or another
   uid is refused before connecting; on Windows the wrong token is
   refused and the listener is bound to `127.0.0.1`.
5. **The message budget**: `delegations = 1`; the second `delegate`
   returns a tool error naming `ask_owner` and starts no run.
6. **Pipeline mode gives today's results**: a `mode = "pipeline"`
   fixture runs a planner turn as today and writes no endpoint file.
7. **The lead's argv**: a `Role::Lead` job carries `--mcp-config`,
   `--strict-mcp-config`, `--restricted`, no `--safe-mode`, no
   `--no-session-persistence`, the MCP names and git patterns in
   `--allowedTools`, `Bash` in `--tools`, and `--resume` when a session
   is given; planner, reviewer and worker argv are asserted byte for byte
   against today's.
8. **The lead turn** (`lead::turn` with a scripted runner): a `Done` with
   text and no structured value answers the turn; the session id is
   captured; a second call resumes; a lane switch starts cold with the
   message and task table.
9. **Configuration**: `mode` default and values; `roles.lead` defaulting
   to the planner chain; a profile with `mode` and `lead`; a lead-only
   lane round-trips through `models.toml`; old files parse.
10. **Fallback and Esc**: an `agy` lead chain runs the planner and pushes
    the notice once; Esc while a `wait` is parked wakes it (`stopping`)
    and the screen still redraws; a stop pauses a running task and
    `stopped`s a queued one.
11. **Two tasks chain**: two sequential `delegate`s, the second run's base
    equals the first run's branch, and neither appears in
    `latest_resumable`.
12. **The link wakes on stop**: closing the host returns without waiting
    for another caller, and a parked `wait` wakes with `stopping`
    (unit tests in `lead` and `lead::host`).

No new wall-clock waits: the link and the tools wait on channels and
condition variables. The tests' only deadlines are a generous
`recv_timeout` (60 s) on a channel, so a bug fails instead of hanging.

## 16. Slices

Slice 1 is one deliverable with three internal steps, built in order;
each is test-first and passes the gates on its own.

| Step | Contents | Done when | Live harness |
|------|----------|-----------|--------------|
| 1a | `Role::Lead`, `Job::mcp`/`idle`, the `claude` argv; `lead::link`, `lead::turn`, `mcp.rs`, `onerig mcp`; `LeadTools` with `delegate`/`wait` (and the minimal `ask_owner`); the executor, one task at a time; the review-on-another-model rule; `mode` and `roles.lead` with **pipeline as the default for now** | tests 1-5, 7-9, 11 green | fake only |
| 1b | `mode` defaults to lead; the dispatch, the fallback notice, the task lines, the panel row, `lead.json`; the first-turn conversation tail | tests 6, 9-10 green | one real `claude` lead turn on the owner's Windows machine |
| 1c | `ask_owner` answer input, Esc binding, stop handling, `tasks.json` reconciliation | test 10 green | none |

| Slice | Contents |
|-------|----------|
| 2 | `second_opinion` and `status` (**built 2026-12-27**, with optional `stance` `for`/`against`/`neutral`); tool lines, questions and answers on the phone and the web page (**built 2026-12-29**, sent quietly and skipping the waiting `ask_owner` line before `HostEvent::Question`); choices as buttons; `diff(task_id, path?)` (13.2) (**built 2027-01-01**). |
| 3 | The 36/37 hand-over on a lead lane switch (files read, decisions, earlier tasks). **Built 2026-12-31**: `lead::handover` (12 KiB budget), per-lane prompts with conversation/hand-over/memory, saved tool steps in `lead.json`, `ContextOverflow` same-lane cold retry. |
| 4 | `codex` and `opencode` leads, the flags of 5.2/5.3, and the 45 s `wait` cap. |
| 5 | Several tasks at once (more than one worktree), `/mode`, and a lead row in the picker and the panel. |

## 17. Open items

Owed before slice 1 is called done, on the owner's machine:

- A real lead job's `init` event: does `CLAUDE.md` load under
  `--restricted`, and does `--strict-mcp-config` keep foreign MCP servers
  out? (Only `--help` was read here.)
- Whether Claude Code's `--mcp-config` accepts a JSON **string** as
  readily as a path in the installed version. If not, onerig writes
  `<session dir>/mcp-client.json` and passes that path instead (one line
  of code, same content).
- The measured cost of a real lead session on `opus`; `delegations = 6`
  may want to depend on the lead's model.

Not in this work:

- `ask_owner` from `pipeline` mode; several tasks at once; `/mode`; a
  lead row in the `/model` picker; a per-task panel; in-turn file reading
  from a delegated worktree.
- Merging or pushing anything, as today.

## 18. Review log

Draft 1 was read by five independent reviewers on 2026-12-08. What draft
2 changed:

- **Blocker — resume was dead**: `--no-session-persistence` was pushed
  for every job except a persisting worker, so a lead job would never
  keep a session to resume. The flag is now gated on `job.persist`, and
  the lead argv is keyed on `Role::Lead`.
- **Blocker — `--safe-mode` and hooks**: dropping `--safe-mode` loads
  user/settings-file hooks. The lead job now passes `--restricted`
  (ignores user, project and local settings files) instead, and the
  remaining `CLAUDE.md` question is an owed live check, not a claim.
- **Blocker — no lead turn existed**: `turn::run_turn` hard-codes the
  planner role, the turn schema and `persist: false`, and retries a
  `Done` without a structured value. Added `lead::run_turn`.
- **Blocker — `ask_owner` would be killed by the idle timeout**: the
  driver kills a job that writes no stdout for `[run] idle_timeout`
  (300 s). `Job::idle` now sets the lead job's limit to `ask_seconds +
  60`.
- **Blocker — Esc was never bound**: added the binding, and the
  `ask_owner` answer path around the busy check; the stop model no longer
  promises answers a killed MCP child cannot deliver.
- **Blocker — the tests could not reach a lead turn**: the MCP test is
  now the fake lead harness itself (it spawns `onerig mcp`), the lead
  turn is tested over a scripted runner in core, and the dispatch is
  tested through the `agy` fallback.
- **Major — no thread model**: one listener thread, one handler thread
  per connection, `BgEvent` to the UI, `stop()` waking parked calls.
- **Major — task chaining was broken**: no `Run` transcript record was
  written for a delegated task, so every task started from `HEAD`.
  `TranscriptEntry::Run` gains `lead`, and `session_runs` counts lead
  runs for the base and the planner's tree but never for
  `latest_resumable`.
- **Major — "reviewed on another model" was not a rule**: no code
  compares the reviewer's model with the worker's. Added
  `[run] review_other_model`, set for delegated tasks only, with a
  `no_lane` pause when no other model is left.
- **Major — `wait` was not implementable**: terminal vs pending states,
  per-state keys, `timed_out`, `unknown`, and the codex 45 s cap moved to
  the per-lane schema.
- **Major — the config data model**: profile tables stay flat via
  `RawProfile` (no serde `flatten` with `deny_unknown_fields`), the lead
  chain rides `Roles`, `models.toml` and `state.json`, and the `/model`
  picker carries it unchanged instead of growing a fourth row now.
- **Major — token cap semantics**: it gates a delegation on the previous
  message's lead usage plus this message's finished tasks, and says so.
- **Major — the lead could not see a committed task inside the message**:
  the design now states the cwd rule and the reviewer's view, and keeps
  in-turn reading as a slice 2 candidate (13.2).
- **Structure**: added "What changes where" (14), a gates paragraph
  (15), the upgrade path (3.5), the risk table (12), the split of open
  items (17), real `Done when` columns (16), and the `[help]` tag that
  separates `--help` text from observed behaviour.
- **Scope**: slice 1 is split into 1a/1b/1c internally, with pipeline as
  the default until 1b.

Not adopted: spawning `onerig mcp` in its own process group (the harness
owns the child; the screen answers parked calls and the next turn reads
the table), returning the whole diff from `wait` (the owner's answer to
question 6), a fourth `/model` row in slice 1, and a `command` lane as a
test lead (the test is the harness instead).

What building slice 1 corrected in this draft:

- `Job` gained no MCP or idle field: the lead turn writes
  `mcp-client.json` in the job's own directory and hands over a
  configuration clone whose idle limit is `ask_seconds + 60`; the
  adapter keys on `Role::Lead`.
- An explicit refusal of non-leading harnesses at parse time was wrong: an old planner chain may hold a `command` lane. The chain loads,
  and dispatch drops what `can_lead()` rejects.
- An unauthorized token is a tool refusal on every call, because the MCP
  server has no handshake with the screen before the first tool; the
  screen cannot answer `-32600` at startup.
- The host calls `LeadTools::finish` itself, so a parked `wait` wakes
  even when no screen drains the events (the integration test).
- A committed task advances the base branch inside a message, or the
  second delegate would start from `HEAD` again.
- The link gained `wake`: `Client::connect` does not open a connection
  (one per call), so closing a tab needed a real one-connection wake.
- No second busy field: the run's own `LogFormatter` records carry the
  task's progress while `main_busy` stays `lead`.
