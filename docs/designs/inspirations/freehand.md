# What onerig could take from Freehand

Notes of 2026-12-14. Read at `github.com/microsoft/FreeHand`'s README and
`docs/`, and in its source at `main`: `src/freehand/prompt.md`, `cli.py`,
`ui.py` (`JsonEvents`, `run_headless`), `runtime/agent.py` (the config and
prompt load), `meter.py`, `session.py`, `runtime/compaction.py` and `acp.py`.
The owner pointed at it as a possible harness and as inspiration. Nothing was
installed and nothing ran, so every behaviour below is read from the code or
its docs, not observed.

## 1. What it is

An agent harness, not a tool: a Python CLI (macOS and Linux, WSL2 on Windows;
native Windows "coming soon") that runs its own loop against a model, with:

- **one tool, `bash`**, and a **202-word** description of the runtime
  (`prompt.md`), which prescribes nothing: no workflow, no rules, no tool
  suite, no timeout policy;
- **a context the model manages itself**: the transcript is a file at a path
  the prompt names, written after every turn, and the model may edit it —
  remove, shorten, reorganise — and its version is what the next request
  carries. Automatic compaction exists but is off by default, with a
  last-resort summary only when the window would not fit;
- **a meter after every turn**: the turn number, the context size, tokens and
  cost so far, and elapsed time;
- **headless and machine-readable runs**: `freehand -p TASK` puts activity on
  stderr and the final reply on stdout, and `-p --json` prints one JSON object
  per line — `session` (schema 1, id, path, version, resumed), `text` and
  `reasoning` deltas, `model_call`, `tool_start`, `tool_end`, `context_edit`,
  `retry`, `transport_fallback`, `compaction*`, and a final `result` carrying
  `usage: {model_calls, tool_calls, input_tokens, cached_tokens,
  cache_write_tokens, output_tokens, cost_usd}`;
- **sessions**: `-c`, `--resume [ID|prefix]`, `--fork`, `--model`, `--effort
  none…max`, `--provider`, `--api-base`, `--api-key-env`, and
  `~/.freehand` (or `$FREEHAND_HOME`) for auth, sessions and settings;
- **per-turn snapshots**: the files are snapshotted into a private repository
  under `~/.freehand/snapshots/` before each of the owner's messages, so
  `/undo` restores one turn at a time; `/diff` shows what changed;
- **a security stance**: no sandbox at all — "the model's commands run with
  your permissions and nothing asks first" — a per-repository trust answer,
  and **no project configuration**: a repository cannot change the harness's
  settings;
- **ACP v1** (`freehand acp`) beside the CLI, web and desktop shapes.

Its claim, from `README`: the Bitter Lesson applied to harnesses — presets
help weaker models and cage frontier ones — with benchmark numbers against
Codex, Claude Code, Gemini CLI, OpenCode, Pi and DeepSeek Harness.

The prompt, whole (MIT, `microsoft/FreeHand`, `src/freehand/prompt.md`):

```text
You are a coding agent. You run inside a minimal framework: one loop that
sends this conversation to you, executes the tools you call, and appends
their results. Nothing else is decided for you. How you approach the task,
how you use your context, and so on are all yours to manage. We do not
restrict how you complete the task; your goal is to complete it as
efficiently and accurately as possible, giving it your best effort.

Tool: bash.

Your editable context is stored in {transcript_path}. The framework writes it
after every turn. You can edit it to remove, shorten or reorganize anything;
if the file changes, your version is what gets sent next. Good context
management should reduce overhead and remove irrelevant information from the
context so you can stay more focused and do better work. To view an image, add
it as {image_part} to {transcript_path}; you will see it on the next turn.

After each turn the framework appends one line with the turn number, the
current context size, tokens and cost so far, and elapsed time. When the task
is done, reply without calling a tool: that reply ends the task, so say what
was produced and where.
```

## 2. As a harness: a worker lane, and only a worker

Freehand has everything an adapter needs for a **worker** and one thing
missing for the other roles:

| What an onerig lane needs | Freehand |
|---------------------------|----------|
| A prompt on the command line, unattended | `-p TASK`; a resumed turn takes its message the same way |
| A stream onerig can parse | `-p --json`, one object per line, with a versioned schema — text, tool start/end, and a final `result` |
| Usage and cost | `result.usage` has input, output, cache read, cache write and `cost_usd`, which is onerig's `Usage` field for field |
| Resume a session | `--resume <id>` (prefix), and the `session` event carries the id |
| Model, effort, provider, gateway | `--model`, `--effort`, `--provider`, `--api-base` |
| A home per account | `FREEHAND_HOME`; auth and sessions live under it |
| **A structured result for a planner or reviewer** | **none**: no JSON schema and no `--json-schema`-like flag, so only a worker can be driven |
| Windows | no; WSL2 only, so the lane is optional on this computer and fine on the Mac |

Two caveats beyond the table:

- **No permission model and no sandbox.** onerig's worker job is guarded by the
  PATH shims, but a harness whose only tool is `bash` can call an absolute
  path and step around them. That is already true of `onerig raw` and of a
  worker in a terminal, but it is worth saying: a Freehand worker is guarded
  less than a Claude or Codex worker, which at least honour the flags onerig
  passes.
- **It runs its own loop**, like pi and hermes: onerig would hand it a task and
  a worktree and read its stream, not drive its tools.

So the natural slice is a `harness = "freehand"` worker lane, refused for
planner, reviewer and lead, exactly as `hermes` is refused today.

## 3. As an idea: four things worth taking whatever the lane does

1. **The meter line.** onerig shows per-session usage in the panel and per-job
   usage in the log, but never *context size*, and never per turn. A line after
   each planner or worker turn `⏱ turn 4 · ctx 42k · in 8k out 1.2k (cache 6k)
   · $0.04 · 12s` is a small change in `chat/format.rs` reading what the
   adapters already parse, and it is the number that explains a compaction or a
   context overflow before it happens.
2. **Per-turn snapshots and undo.** onerig's `/rewind` is per task, so a bad
   *attempt* inside a task can only be dropped by rewinding the task. Freehand
   snapshots before every owner message into a private git repository under its
   home — which is `shadow.rs`'s design, already in onerig for plain folders. A
   per-attempt snapshot in the run's worktree would give `/rewind <task>
   <attempt>` without new machinery.
3. **A context the model may edit.** onerig hands the worker `.onerig/progress.md`
   notes and a hand-over file; Freehand goes further and lets the model rewrite
   its own transcript. onerig cannot hand over its own transcript (the harness
   owns it and the adapters' sessions differ), but the idea has a home already:
   the hand-over could invite the worker to *edit* `progress.md` rather than
   only append to it, and the next attempt would read what it wrote.
4. **ACP.** `freehand acp` and `agy acp` both exist, and an agent-client
   protocol would replace argv-scraping for those harnesses with one transport.
   That is an architectural slice of its own — a lane that onerig *speaks to*
   instead of spawns — and not a small one. It belongs in a concepts brief, not
   in a sprint.

Two smaller ones: its **`⌘K` switcher over sessions and their contents** (onerig's
Ctrl+K palette covers commands only), and its **per-repository trust answer**,
which onerig answers differently — project configuration is allowed, but only
after an exact-content approval (step 19). Freehand's "a repository cannot
change the harness's settings at all" is the strict end of that axis; worth
noting that onerig chose the middle.

## 4. What not to take

- **The Bitter Lesson as a default.** Dropping onerig's planner/worker/reviewer
  pipeline and its guard for "one bash tool and a descriptive prompt" would
  delete the two things onerig exists for (a model other than the worker's
  reviews every diff; the harnesses are interchangeable). The right reading is
  the opposite: Freehand is a *measurement* of what a frontier model does
  without scaffolding, and onerig can run it as a worker inside the scaffolding
  it already has, then compare cost and outcome against a Claude or Codex
  worker on the same plan.
- **A bash-only planner or reviewer.** onerig's planner and reviewer have to
  answer in a schema; a harness with one shell tool and free-form text cannot.
- **No sandbox by default.** A lane that runs anything with the owner's
  permissions must stay opt-in and named as such, which is why the caveat in
  section 2 belongs in the README next to the lane, not in a footnote.

## 5. What is worth building, in order

1. **A `freehand` worker lane** (step 59): the adapter against the JSON event
   stream with `JSON_SCHEMA = 1` pinned, `--resume` for a kept session,
   `FREEHAND_HOME` per account, the quota signs the `result` event gives
   (`status` values and a usage-limit status), `doctor`'s `--version` probe, and
   the README's caveat about the guard. Blocked on a machine that can run it:
   the owner's Mac, or WSL2 here.
2. **The meter line** in the chat, for every harness, from what is already
   parsed.
3. **Per-attempt snapshots**, so `/rewind` can reach inside a task.

Sections 1 and 2 say what it costs; the owner picks the order.
