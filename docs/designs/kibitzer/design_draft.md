# The kibitzer: one cheap check before the work starts

Draft 1, 2026-12-14. The owner's choice from
`docs/designs/inspirations/pal-zen-and-omo.md` section 3, idea 1 (OmO's
"Kibitzer"): onerig hands a worker its lessons but never checks them against
the task in front of it.

## 1. The gap

A worker's hand-over already carries the project's lessons
(`prompt::MemoryPart::Read`, step 16). Those lessons are a wall of past
mistakes in file order; the worker reads them under time pressure and takes
the ones that look relevant. The run itself never asks *which* of them bear
on this task, so a lesson about a fixture in `session.rs` sits beside one
about a Windows path and both weigh the same.

## 2. The shape

One call, once per run, before the first worker attempt:

- the lane named by `[run] kibitzer`, run with `Role::Reviewer`, so the call
  is read-only on every harness (Claude gets `Read`/`Glob`/`Grep` and no MCP
  server, and no adapter gives a reviewer an edit tool);
- its prompt carries the run's goal (first line), the task with its
  acceptance criteria, and the lessons block, and asks for at most five
  lines that tie a past failure to this task, or `NONE`;
- its answer goes into the state (`state.json`, `kibitz`) and into the block
  that closes every worker hand-over of the run.

Cost: one cheap call; the failure mode is a slightly longer prompt.

## 3. The request

`kibitz::request` builds it. The lessons are cut to their newest 4 KiB from a
line start, with `(older lessons left out)` behind the cut, exactly as the
planner's own block does. The goal is one line: a multi-line goal's first
line is what the worker's own hand-over shows. The task's instructions and
acceptance criteria are copied, not summarised, because the kibitzer is
judging *this* task and a summary could lose the detail that matters.

The kibitzer is told it calls no tools and reads no files: the answer must
come from the lessons it was given. That keeps the call cheap and stops a
harness from wandering the worktree before a worker gets it.

## 4. The answer

`kibitz::answer` reads the reply:

- code fences, headings and blank lines are dropped, and every line is given
  one `- ` marker, so a model's formatting never leaks into the hand-over;
- `NONE` alone (any case) means the kibitzer found nothing, and the run gets
  no block at all — the normal case for a project with few lessons;
- at most `MAX_LINES` (5) lines within `MAX_BYTES` (600) bytes, cut at a line
  boundary. A single line longer than the whole cap leaves no answer.

## 5. The hand-over block

`handover::kibitz_block` adds, after the hand-over's own budget has been
spent, a final section:

```text
# Watch out on this task
A cheap check read the project's lessons against this task before you
started. What it found, as hints and not orders:
- the CRLF fixture broke three times; do not rewrite it
```

"hints and not orders" is deliberate: the kibitzer is a cheap model looking
at a memory file, and the worker is the one with the repository. The block is
added *after* the 32 KiB budget, so it can never push the diff, the issues or
the notes out; it is at most 600 bytes.

## 6. What cannot go wrong

| Situation | What happens |
|-----------|--------------|
| `[run] kibitzer` unset or `"off"` | no call, no block, no log line (the default) |
| the named lane is missing or off | the configuration is refused when it is read (`run.kibitzer`) |
| the project has no lessons, or worker reads are off | skipped, one log line: `kibitzer <lane> skipped: the project has no lessons to check` |
| the call fails (quota, a broken harness, a stop) | skipped, one log line; the run goes on with the worker exactly as before |
| the answer is `NONE` or unreadable | skipped, one log line |
| the run is resumed | the stored answer is reused; the run never pays twice |
| a manual lane pauses for the owner | the block is in the hand-over the owner reads |

The call never pauses a run, never marks a lane exhausted on its own account
(a failed kibitzer job is not an attempt), and never writes to the worktree:
it runs before the worker's attempt is prepared, so `handover::diff_for` sees
only the worker's own changes.

## 7. Configuration and state

```toml
[run]
kibitzer = "gemini"   # a lane of this configuration; "off" or unset for none
```

`to_toml` writes the key only when it is set, so an owner who never used it
never sees it. In `state.json` the answer is `kibitz` (absent when there is
none); the format stays version 1, since fields are only added.

## 8. What slice 1 leaves out

- **Lead mode.** A lead turn builds its own prompt in `lead::turn`; the
  kibitzer's block belongs there too, but lead mode decides its own tasks, so
  "the task in front of it" needs a different trigger (before a delegation,
  most likely). Open.
- **Per-task lines.** One call covers the whole run, as the owner asked. A
  second task of the same run reuses the first task's lines; if that proves
  wrong, the state can key them by task index.
- **A timeout knob.** The call is bounded by `[run] job_timeout`; a cheap
  model answers in seconds, so a second setting waits for evidence.
- **A live run.** Built against the scripted harness only (the gates below);
  the owner's own run on a real lane is the acceptance step.

## 9. Tests

- `kibitz`: the request carries the goal's first line, the task, its
  criteria and the lessons, and says what to answer; lessons past 4 KiB keep
  their newest lines and say so; an answer becomes dash lines without fences
  or headings; `NONE` and blank answers say nothing; five lines at most; a
  byte cap that cuts at a line boundary; a single line over the cap leaves
  nothing.
- `config`: `kibitzer` is a lane name or off, it round-trips through
  `to_toml`, an unset kibitzer writes no key, and a missing or off lane is
  refused with `run.kibitzer`.
- `handover`: the block closes the worker's hand-over and is absent without
  it, and it adds no file.
- Open: a scripted end-to-end run where the kibitzer lane answers and the
  worker's hand-over file carries the block (needs the fake harness's
  per-lane script split), and the live run of section 8.
