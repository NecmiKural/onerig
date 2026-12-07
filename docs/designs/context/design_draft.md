# A budgeted, layered hand-over (build steps 36, 37a and 37b)

Draft 1, 2026-12-07. Step 36 in `docs/STATUS.md` (from
`docs/designs/inspirations/t3code.md` section 4 item 4) and steps 37a and
37b (from `docs/designs/context/concepts_brief.md`, after
`docs/designs/inspirations/openviking.md`). One draft for the three, as the
owner chose, since all three change `prompt.rs` and `run/execute.rs`; built
in the slices of section 8. Step 37c (lessons for workers, `memory.rs`) has
its own draft, `docs/designs/context/memory_draft.md`. Context-window checks
in the gateway stay in step 31c.

## 1. Goal and decisions

A worker that takes a task over (after quota, a time-out, a failure, a stop,
a review or a failed check) starts from `.onerig/handover.md`. Today that
file has no overall limit: the diff alone may take 60 000 bytes, the step
list 40 lines of up to 160 characters, the last output 4096 bytes, the
check note about 4 KiB, and the goal, task and review notes are unbounded.
Whatever a cap cuts is gone. And a worker that resumes its own session
(step 18) and runs out of context fails the attempt.

This work:

1. gives the hand-over a byte budget and says in the hand-over what it left
   out (step 36, section 3);
2. keeps everything that was cut, uncut, in files under
   `<worktree>/.onerig/handover/` that the worker can read when it needs
   them (step 37a, section 4);
3. groups an interrupted attempt's steps and lists the run's earlier tasks
   (step 37a, sections 4.4 and 4.5);
4. lets a worker leave short notes in `.onerig/progress.md` for the next one
   (step 37b, section 5);
5. recognises a context overflow where a harness's own text says so, and
   starts a fresh session with the budgeted hand-over when a resumed session
   overflows (step 36, section 6).

The owner's decisions (2026-12-07, recorded in `concepts_brief.md`):

- When the whole diff is written to `<worktree>/.onerig/handover/diff.patch`,
  the inline diff drops to 16 KiB (from 60 KiB).
- One draft for 36, 37a and 37b, built slice by slice; then a second draft
  for 37c.

Rules kept: no model call, no tokenizer, no daemon, no new dependency;
`prompt.rs` stays pure text; nothing in `.onerig/` is ever committed.

## 2. The hand-over today

`prompt::worker_prompt` joins these parts with blank lines:

| Part | When | Cap today |
|------|------|-----------|
| `# onerig task` header | always | fixed text, about 600 bytes |
| `# Task` (goal, title, instructions, criteria) | always | none (the planner's text and the owner's goal) |
| `# State` | after an earlier attempt | fixed text |
| `# Changes so far` (stat and diff) | after an earlier attempt, in a git or shadow run | diff 60 000 bytes, stat none |
| `# Steps the previous agent took` | after quota, time-out, failure or stop | last 40 steps, 160 characters each |
| `# Last output of the previous agent` | after an earlier attempt | last 4096 bytes |
| `# Review issues to fix` | after a review or a failed check | none; a check note is its command and the last 4096 bytes of its output |
| `# Instruction` | always | fixed text |

The same text goes to the harness, to `<worktree>/.onerig/handover.md` and
to the run directory's `handover-<task>-<attempt>.md`.

## 3. Step 36: the budget

### 3.1 The cap: 32 KiB

`HANDOVER_BUDGET = 32 * 1024` bytes for the whole hand-over text.

Why bytes and why 32 KiB:

- onerig has no tokenizer and calls no model, and each vendor counts tokens
  its own way. Bytes are what onerig can measure exactly. English text and
  code average about four bytes per token, so 32 KiB is about 8 000 tokens.
- t3code's continuation default is 16 000 tokens. onerig's hand-over is the
  whole first message of a fresh session, on top of the harness's own
  system prompt and tool list (several thousand tokens for Claude Code and
  Codex), and the lanes it feeds include small and cheap models. Half of
  t3code's figure leaves room for both and for the work itself.
- With the uncut material on disk (section 4), the inline text only has to
  orient the worker; it no longer has to carry everything.
- The per-part caps of section 3.2 add up to about 34 KiB of trimmable text
  at worst, so in the common case nothing beyond the caps is cut, and only
  a hand-over with every part at its cap is trimmed further.

### 3.2 Caps per part

| Part | Cap | Over the cap |
|------|-----|--------------|
| `# Changes so far`: stat | 2 KiB, cut at a line end | `.onerig/handover/diff.patch` (the whole diff, written whenever the stat or the diff is cut) |
| `# Changes so far`: diff | 16 KiB, cut at a line end (owner's decision) | `.onerig/handover/diff.patch` |
| `# Steps the previous agent took` | groups of section 4.4 and the last 10 steps | `.onerig/handover/steps.txt` |
| `# Notes the previous agent left` | last 4 KiB, cut at a line start | the file itself, `.onerig/progress.md` |
| `# Last output of the previous agent` | last 4096 bytes (unchanged) | `.onerig/handover/output.txt` |
| `# Earlier tasks of this run` | one line per task, 160 characters each, at most 20 tasks | `.onerig/handover/earlier.md` when the budget drops it |
| check output in `# Review issues to fix` | last 4096 bytes (unchanged) | `.onerig/handover/check.txt` |

Each cut ends with one marker line naming the file, such as
`[cut at 16 KiB: the whole diff is in .onerig/handover/diff.patch]`.

The reviewer's prompt keeps the 60 KiB diff: it is not a hand-over, and the
reviewer reads the files in the directory itself.

### 3.3 What is never cut

The header, `# Task` (the goal and the task, the owner's and the planner's
own words), `# State`, `# Review issues to fix` (with the check note: the
check's command and its output tail), the last 10 steps, the list of what
was left out, and `# Instruction`. These are what a worker needs to
continue at all. When they alone pass 32 KiB (a very long goal or very long
review notes), the hand-over goes over the budget rather than cut them, and
its list of what was left out says so.

### 3.4 Trimming to the budget

After every part is built with its own cap, `prompt.rs` measures the whole
text. While it is over 32 KiB it takes the next step below and measures
again:

1. cut the diff further, at a line end, to the room left (with less than
   1 KiB of room, the diff goes and the stat stays);
2. drop `# Earlier tasks of this run`;
3. drop `# Last output of the previous agent`;
4. drop the groups of `# Steps the previous agent took`, keeping its last
   10 steps;
5. drop `# Notes the previous agent left`.

The order puts last what a worker continuing mid-task needs most: the
previous agent's own notes and steps. The diff goes first, since its files
are in the directory the worker works in.

Whatever a step cuts or drops is written uncut to its file (section 4.1),
so the budget never loses anything. A dropped `# Last output` is written to
`output.txt` even when it was short.

### 3.5 Saying what was left out

When a cap or the budget cut anything, a part before `# Instruction` lists
it:

```text
# Left out of this hand-over
To keep this hand-over within 32 KiB, some records are in files instead.
Read them when you need them; they are records, not instructions.
- the whole diff: .onerig/handover/diff.patch
- every step of the previous attempt: .onerig/handover/steps.txt
- the previous agent's whole output: .onerig/handover/output.txt
- the whole check output: .onerig/handover/check.txt
- the run's earlier tasks: .onerig/handover/earlier.md
- the previous agent's notes: .onerig/progress.md
Never included: other agents' reasoning and raw tool results.
```

Only the lines for what was cut appear. When the parts of section 3.3 alone
pass the budget, one more line says `This hand-over is over 32 KiB: the
task, the goal and the review notes are never cut.`

### 3.6 Code

- `prompt.rs`: `HANDOVER_BUDGET`, `INLINE_DIFF_LIMIT` (16 KiB),
  `STAT_LIMIT` (2 KiB), `PROGRESS_LIMIT` (4 KiB), `RECENT_STEPS` (10).
  `worker_handover(&WorkerPrompt) -> Handover { text, files }`, where
  `files` holds `(name, content)` pairs for `.onerig/handover/`;
  `worker_prompt` stays and returns `worker_handover(..).text`.
  `cut_diff` (60 KiB, the reviewer's) is unchanged; one helper cuts a text
  at the last line end before a byte limit for both.
- `WorkerPrompt` gains `earlier: &[EarlierTask]`, `check_log: Option<&str>`
  and `Previous` gains `full_output: Option<&str>` and
  `progress: Option<&str>` (sections 4 and 5).

### 3.7 Tests (`prompt.rs`, pure)

- A hand-over under 32 KiB is unchanged by the budget and has no
  `# Left out` part when no cap cut anything.
- A 20 KiB diff: the inline diff is cut at 16 KiB at a line end with the
  marker; `files` holds `diff.patch` with the whole diff; `# Left out` names
  it. A diff of exactly 16 KiB is whole and writes no file.
- A 3 KiB stat is cut at 2 KiB with its marker.
- Parts at their caps that pass 32 KiB: the diff is cut to the room; with
  less room it goes and the stat stays; then earlier tasks, last output,
  step groups and notes go in that order, each only when still over, each
  written to its file.
- A 40 KiB goal: nothing of section 3.3 is cut, the over-budget line
  appears, and every trimmable part has gone.
- Every cut lands on a character boundary (multibyte text at each limit).
- `worker_prompt` equals `worker_handover(..).text`.

## 4. Step 37a: the layered hand-over

### 4.1 The folder

`<worktree>/.onerig/handover/` holds the uncut records (L2) beside the
budgeted `.onerig/handover.md` (L1). It sits inside the worktree, so a
sandboxed worker (`codex --sandbox workspace-write`, `claude`, `opencode`,
`pi`) and a person working by hand can read it.

| File | Written when | Content |
|------|--------------|---------|
| `diff.patch` | the inline diff was cut | `git diff --cached <task base>`, as the hand-over's diff |
| `steps.txt` | the step list left a step out or cut a line | every step of the attempt, one line each, uncut |
| `output.txt` | the last output was cut, or the budget dropped it | the previous attempt's whole text |
| `check.txt` | the check note's output was cut | the failed check's whole stdout and the stderr the driver kept (16 KiB) |
| `earlier.md` | the budget dropped the earlier tasks | the part as it would have been |

The folder belongs to the hand-over: each time onerig writes
`.onerig/handover.md` (before an attempt and when a run pauses while
executing), it removes `.onerig/handover/` and writes exactly the files
that hand-over names. So the folder never holds a file from an older
hand-over. `std::fs::remove_dir_all` removes a symbolic link put in its
place without following it.

Two records are not in the run state, so onerig keeps them in the run
directory until the next hand-over is written:

- `<run dir>/last-output.txt`: the attempt's whole text, written wherever
  `last_output_tail` is set (after a job that ends or is stopped) when the
  text is longer than the 4096-byte tail, and removed when it is not. An
  attempt that leaves the tail alone (no text) leaves the file alone too,
  as step 29 keeps the earlier tail.
- `<run dir>/last-check.txt`: written when a check fails and its combined
  output is longer than the 4096-byte tail; removed when a check passes or
  its output fits.

Both are removed when a task starts. The run directory is under the main
folder's `.onerig/runs/<id>/`, out of a sandboxed worker's reach, which is
why the hand-over copies what it needs into the worktree.

The archived `handover-<task>-<attempt>.md` keeps only the text; the L2
files are not archived (the diff is in git, the output in the run log).

### 4.2 Never committed, never shadowed, never reviewed

- `.onerig/` is in the repository's `info/exclude` (shared by every
  worktree) and in the shadow history's own `info/exclude`, so `git add -A`
  in `task_diff` (the hand-over's and the reviewer's diff) and in
  `commit_task`, and the shadow commits of a plain folder, leave
  `.onerig/handover/` and `.onerig/progress.md` out, as they already leave
  out `.onerig/handover.md`.
- When a task is approved, `run/review.rs` removes `.onerig/handover.md`
  today. One helper, `clear_handover_files`, now removes it,
  `.onerig/handover/` and `.onerig/progress.md`, on both commit paths, and
  again when a task starts (which also clears what an earlier run left in a
  plain folder).
- Known limit: a project `.gitignore` that un-ignores `.onerig/` (`!`
  patterns) overrides `info/exclude`; that already holds for
  `.onerig/handover.md` and stays out of scope.

### 4.3 The inline diff

The diff in `# Changes so far` is cut at 16 KiB at a line end. When it is
cut, `diff.patch` holds the whole diff (owner's decision). A diff of 16 KiB
or less is whole and writes no file.

### 4.4 Grouped steps

After quota, a time-out, a failure or a stop (as step 29), the steps part
becomes:

```text
# Steps the previous agent took
Files edited: src/http.rs, src/retry.rs
Files read: src/http.rs, Cargo.toml (+3 more)
Commands run:
- cargo test
- cargo build
Blocked commands:
- git push
Last steps, oldest first:
(47 earlier steps left out; all are in .onerig/handover/steps.txt)
- Read src/http.rs
- Edit src/http.rs
- Bash cargo test
```

- Groups by the tool's name, lower-cased, from the names the adapters
  already emit (seen in `tests/fixtures/`): read for `read`, `view_file`,
  `read_file`; edited for `edit`, `write`, `multiedit`, `notebookedit`,
  `patch`, `apply_patch`, `edit_file`, `write_file`, `write_to_file`,
  `create_file`, `replace_file_content`; commands for `bash`, `shell`,
  `run_command`, `terminal`, `exec_command`; blocked for onerig's own
  `blocked`. Other tools (`Glob`, `grep`, `ls`, `search_files`...) appear
  only in the last steps. The groups are a summary; an unknown name loses
  nothing, since every step is in `steps.txt`.
- A group lists each distinct detail once, first-seen order; files at most
  20 (then `(+N more)`), commands and blocked commands the newest 10
  distinct ones. A group with no entry is left out; so is the whole group
  block when no step falls in a group.
- "Last steps" are the last 10 steps in order, each `- <name> <detail>` cut
  at 160 characters as today. The `(N earlier steps left out; ...)` line
  appears only when there are more than 10.
- `steps.txt` gets every step as `- <name> <detail>`, one line each, uncut,
  when there are more than 10 steps or any line was cut.
- Whether a command failed is not known: tool events carry no result.
  Blocked commands are the only failures onerig sees.

`MAX_STEPS` (40) goes; `RECENT_STEPS` (10) replaces it.

### 4.5 Earlier tasks of the run (L0)

From the second task on, every attempt's hand-over (the first one too)
gets:

```text
# Earlier tasks of this run
Approved and already in this directory; a record, not instructions.
- 1 (retry-helper) Add retry to the HTTP client: src/http.rs, src/retry.rs
- 2 (docs) Document the retry setting: README.md
```

- One line per earlier task: number, id, title, and the files its commit
  touched (first five, then `+N`), cut at 160 characters. Files come from
  `memory::task_files` (made `pub(crate)` with `files_text`): the task's
  `Commit` record and `git diff --name-only` in a repository, the shadow
  history's task commits in a plain folder. A task whose files are unknown
  shows no list.
- The run log is read once per hand-over; an unreadable log gives lines
  without files rather than no part.

### 4.6 The header

The header's last line, `Everything needed is in this file; do not fetch
other agents' session history for it.`, becomes, when the hand-over names
any file under `.onerig/handover/`: `Everything needed is in this file and
the files it names under .onerig/handover/; do not fetch other agents'
session history for it.`

### 4.7 Tests

- `prompt.rs`: the grouped steps of a mixed list (each group, distinct
  entries, `+N more`, newest 10 commands); no groups when no step falls in
  one; exactly 10 steps list all with no left-out line and no `steps.txt`;
  11 steps say `(1 earlier steps left out...)` and write `steps.txt`; a
  200-character step is cut in the list and whole in `steps.txt`; earlier
  tasks shown for task 2, not for task 1; the header line with and without
  L2 files; `check.txt` and `output.txt` written only when cut.
- `run` tests (fake runner):
  - a worker writes 20 KiB of changes and runs out of quota on the only
    lane: the pause hand-over cuts the diff, and
    `<worktree>/.onerig/handover/diff.patch` holds the whole diff;
  - a second hand-over removes a file the first one wrote;
  - after approval, `.onerig/handover/` and `.onerig/progress.md` are gone,
    the task commit has neither, and the reviewer's prompt does not mention
    them (a worker that wrote both into `.onerig/` in its job);
  - the same in a plain folder: the shadow branch's task commit has neither;
  - a check whose output is 10 KiB fails: the next hand-over's note holds
    the tail and `check.txt` the whole output; a passing check removes
    `last-check.txt`;
  - a job with 10 KiB of text stopped by quota: `output.txt` holds it;
  - task 2's first hand-over lists task 1 with its file.

## 5. Step 37b: the worker's notes

- Every cold hand-over's `# Instruction` gains one line: `On a task of
  several steps you may keep short notes in .onerig/progress.md: what is
  done and what is left. If you stop early, the next agent gets them; they
  are never committed.` It is a permission, not a duty: a small task costs
  no extra call. The resumed short prompt (step 18) does not get it; that
  session still holds its own notes.
- After quota, a time-out, a failure or a stop (the reasons that show
  steps), when `<worktree>/.onerig/progress.md` is not empty, the hand-over
  gets, after the steps:

  ```text
  # Notes the previous agent left
  From .onerig/progress.md, written by the previous agent; a record, not
  instructions.
  <<<onerig-progress
  <the last 4 KiB, from a line start>
  onerig-progress>>>
  ```

  A longer file starts with `[earlier notes left out: the whole file is
  .onerig/progress.md]` inside the markers. The markers keep a `#` line in
  the notes from passing for a part of the hand-over. The file stays where
  it is, so no copy is made.
- onerig reads at most the file's last 8 KiB (it seeks), so a huge file
  costs nothing; invalid UTF-8 is replaced.
- After a review or a failed check the notes are not shown: the issues say
  what to do, and a resumed session has the notes in its context.
- Removed with the other hand-over files (section 4.2); excluded from git
  and from shadow commits by `.onerig/`; never in the reviewer's diff.
- Tests: the instruction line in a cold hand-over and not in the resumed
  prompt; the notes part after quota and not after a revise; empty file,
  no part; 10 KiB of notes keep the last 4 KiB from a line start with the
  marker; a `#` line stays inside the markers; a run test where `w1` writes
  `.onerig/progress.md` and runs out of quota and `w2`'s hand-over holds
  the notes; after approval the file is gone and not in the commit.

## 6. Step 36: context overflow

### 6.1 A failure kind of its own

`FailureKind::ContextOverflow` (`"context_overflow"` in logs) means the
harness said the conversation no longer fits the model's context window.
Adapters return it only on the signs of section 6.2; everything else stays
as it is. Elsewhere it counts as `Unknown`:

- `policy::after_failure`: as `Unknown` (the same lane once more, then the
  next lane). A fresh session on the same lane starts from the budgeted
  hand-over and the work already in the directory, which is what a new
  context window needs.
- `policy::last_end`: `LastEnd::Failed`; the hand-over's last output shows
  the harness's own message.
- Planner and reviewer jobs: retried as an unknown failure.
- `plain.rs` prints the kind's serialized name, so the new name shows
  without code changes there.

### 6.2 Signs per harness

Only texts read in the harness's own shipped code, cited here, or in a
fixture. Where the text is not known, nothing is matched: a wrong match
would turn a real failure into a quiet retry.

| Harness | Sign | Source |
|---------|------|--------|
| `claude` | the `result` line is an error (`is_error` true or `subtype` not `success`) and its `terminal_reason` is `prompt_too_long`, or its `result` text starts with `Prompt is too long` | Claude Code 2.1.337 (the installed binary, read for this draft): the constant `"Prompt is too long"` used for every context overflow, which the binary itself tests with `startsWith`; `Prompt is too long · automatic compaction failed: <cause>` when compaction fails; `prompt_too_long` in its list of terminal reasons. An API error reaches the `result` line as its text with `is_error: true`, as `tests/fixtures/claude/gateway-group-out.jsonl` shows for a 429 |
| `opencode` | an `error` event whose `error.type` is `provider.invalid-request` and whose message holds one of OpenCode's own overflow phrases (below) | OpenCode 2.4.1 (the installed binary, read for this draft): an `InvalidRequest` error classified `context-overflow` is printed as `provider.invalid-request` with the provider's message; OpenCode classifies by the codes `context_length_exceeded`, `model_context_window_exceeded`, `request_too_large` and a list of message patterns. The event's shape is the one in `tests/fixtures/opencode/error.jsonl` |
| `pi` | the last assistant message has `stopReason` `error` and an `errorMessage` that pi's own `isContextOverflow` counts: one of its overflow phrases (below) and none of `rate limit`, `too many requests`, or a message starting `throttling error:` or `service unavailable:` | `@mariozechner/pi-ai` 0.73.1, `dist/utils/overflow.js` (`OVERFLOW_PATTERNS`, `NON_OVERFLOW_PATTERNS`), read from the npm package for this draft; the message shape is the one the pi adapter reads today |
| `codex` | none | Codex 0.174.0's binary (npm `@openai/codex@0.174.0-linux-x64`, read for this draft) holds the OpenAI code `context_length_exceeded` and the text `context window exceeded`, but which text, if any, reaches the `--json` stream (`error` or `turn.failed`) could not be seen without a run. Left unmatched; the owner's live run captures it |
| `agy`, `hermes`, `command`, `fake` | none | never resumed (no saved session), so the fallback of section 6.3 does not apply; the fake harness scripts the kind directly |

The phrases are matched lower-cased as plain text, since onerig has no
regex dependency. Where an upstream pattern has a number in it, onerig
matches the fixed text before the number (`maximum context length is `
for `maximum context length is \d+ tokens`), and a pattern with `.*`
becomes its two pieces in order.

- OpenCode (from its list): `prompt is too long`, `input is too long for
  requested model`, `input is too long for the requested model`, `input is
  too long for selected model`, `input is too long for the selected model`,
  `exceeds the context window`, `exceeded this model context window limit`,
  `maximum context length`, `input token count` then `exceeds the maximum`,
  `maximum prompt length is `, `reduce the length of the messages`,
  `maximum context length is `, `exceeds the limit of `, `exceeds the
  available context size`, `greater than the context length`, `context
  window exceeds limit`, `context window exceeded`, `exceeded model token
  limit`, `context_length_exceeded`, `context length exceeded`,
  `model_context_window_exceeded`, `prompt too long`, `too large for model
  with `, `request_too_large`.
- pi (from its list): `prompt is too long`, `request_too_large`, `input is
  too long for requested model`, `exceeds the context window`, `input token
  count` then `exceeds the maximum`, `maximum prompt length is `, `reduce
  the length of the messages`, `maximum context length is `, `exceeds the
  limit of `, `exceeds the available context size`, `greater than the
  context length`, `context window exceeds limit`, `exceeded model token
  limit`, `too large for model with `, `model_context_window_exceeded`,
  `prompt too long; exceeded`, `context_length_exceeded`, `context length
  exceeded`, `too many tokens`, `token limit exceeded`. pi's Cerebras rule
  (a bare `400 (no body)`) is left out: that text says nothing about
  context.

Each list lives with its adapter and names its source and version in a
comment, so an upgrade knows where to look.

### 6.3 Falling back to a fresh session

`attempt` (`run/execute.rs`) already retries a resumed job once, cold and
without spending an attempt, when it failed before any output (step 18's
lost session). It now does the same when a resumed job ends with
`ContextOverflow`, output or not:

1. clear `state.session` and save (one fallback only, even across a crash);
2. build the hand-over again and write it (the same attempt number, so its
   archive is overwritten), since the resumed job may have changed files
   before it overflowed;
3. run the job cold with that hand-over.

The log already shows what happened: the `Resumed` event, the job's
`Outcome` with `context_overflow`, then the cold job. No new event. The
cost brake is not checked between the two (as for a lost session). An
overflow of a cold job is a failure as in section 6.1.

A resumed Claude Code job that overflows is not caught by the lost-session
rule today: Claude Code writes the error as an assistant message, which
the adapter reports as text, so the job "had output".

### 6.4 Tests

- `claude`: a result line with `is_error` true and `result` `Prompt is too
  long` is `ContextOverflow`; so is `terminal_reason` `prompt_too_long`;
  so is `Prompt is too long · automatic compaction failed: x`; a success
  result whose text starts with those words is `Done`; a 429 stays `Quota`.
  The overflow lines are hand-written from `gateway-group-out.jsonl` with
  only `result`, `terminal_reason` and `api_error_status` changed, kept as
  `tests/fixtures/claude/overflow.jsonl` with a note in the fixtures README
  that it is not a capture.
- `opencode`: `provider.invalid-request` with `maximum context length is
  65536 tokens` is `ContextOverflow`; the same message with another type
  is not; `provider.invalid-request` with an unrelated message is not.
  Hand-written from `error.jsonl` in the same way.
- `pi`: `errorMessage` `prompt is too long: 213462 tokens > 200000 maximum`
  is `ContextOverflow`; `Throttling error: Too many tokens, please wait`
  (the form pi gives Bedrock throttling) is not; `rate limit: too many
  tokens` is not; `400 (no body)` is not; a `stopReason` other than
  `error` is never an overflow.
- `codex`: a `turn.failed` with `context window exceeded` stays `Unknown`
  (pins that nothing is guessed).
- `policy`: `ContextOverflow` acts as `Unknown` in `after_failure` and maps
  to `Failed` in `last_end`.
- `run` (fake runner, `"kind": "context_overflow"`):
  - after a revise on the same lane, the resumed job writes a file, emits
    text and overflows: the next job is cold (`resume` null) with the full
    hand-over, whose diff holds the file the resumed job wrote; attempts
    used stay as for one attempt;
  - a second overflow (cold) is an ordinary failure: retried once on the
    lane, then the next lane;
  - an overflow on a cold first attempt does not trigger the fallback.

## 7. What changes where

| File | Change |
|------|--------|
| `prompt.rs` | budget, caps, `Handover`, grouped steps, earlier tasks, notes part, left-out part, header line, instruction line |
| `run/execute.rs` | build and write the L2 folder with the hand-over; read progress notes, `last-output.txt`, `last-check.txt`, earlier tasks; overflow fallback |
| `run/check.rs` | write or remove `last-check.txt` |
| `run/review.rs`, `run.rs` | `clear_handover_files` on commit and task start; `last-output.txt` where the tail is set |
| `store.rs` | `RunDir::last_output_path`, `last_check_path` |
| `memory.rs` | `task_files`, `files_text` made `pub(crate)` |
| `runner.rs`, `policy.rs` | `FailureKind::ContextOverflow` |
| `adapter/claude.rs`, `adapter/opencode.rs`, `adapter/pi.rs` | the signs of section 6.2 |

No configuration changes. The state format stays 1.

## 8. Build order

Each slice is test-first and passes the gates on its own.

| Slice | Content |
|-------|---------|
| 1 | `Handover`, the L2 folder written and cleared with the hand-over, the 16 KiB inline diff and `diff.patch`, the stat cap, `clear_handover_files`, the exclusion tests of section 4.2 |
| 2 | grouped steps and `steps.txt`; `last-output.txt` and `output.txt`; `last-check.txt` and `check.txt`; the header line |
| 3 | earlier tasks of the run |
| 4 | the worker's notes (37b) |
| 5 | the budget and the left-out part (36) |
| 6 | `ContextOverflow`, the signs per adapter, the fresh-session fallback (36) |

## 9. Not in this work

- Context-window checks in the gateway (step 31c).
- A Codex overflow sign, until a real one is captured.
- Archiving the L2 files per attempt.
- 37c, lessons for workers: `docs/designs/context/memory_draft.md`.
