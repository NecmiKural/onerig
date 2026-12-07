# Lessons for workers (build step 37c)

Draft 2, 2026-12-07 (draft 1 the same day; section 9 lists the review that
led to draft 2). Step 37c in `docs/STATUS.md`, from
`docs/designs/context/concepts_brief.md` item 3 and the owner's answers of
2026-12-07 recorded there. It extends step 16's project memory
(`docs/designs/memory/design_draft.md`) and builds on the hand-over folder
of `docs/designs/context/design_draft.md` (steps 36, 37a and 37b).

## 1. Goal and decisions

Step 16 keeps `.onerig/memory.md` in the main folder and gives it to the
planner only. A pitfall a reviewer or a check found once (a formatter the
project requires, a test that must run in a certain way) is gone for the
next worker, which may be on another lane and repeat it.

The owner's decisions (2026-12-07):

- `[memory] worker_read` defaults to `true`.
- Workers get only lessons inline, bounded to 2 to 4 KiB, between
  `<<<onerig-memory` and `onerig-memory>>>`, labelled a record, not
  instructions.
- Older run records are not inline. A worker that needs them reads them on
  demand from a copy it can reach in the worktree, under
  `.onerig/handover/`, not from the main folder.
- Step 16's plain-folder tamper hash check stays.

No model call: lessons are written by the owner; onerig only records what
reviews and checks said.

## 2. What is written

### 2.1 Lesson entries

`/memory lesson <text>` in the chat screen appends an entry of its own, as
`/memory add` does for notes:

```markdown
## 2026-12-07 10:05 · lesson
Run `cargo fmt --all` before finishing; CI rejects unformatted code.
```

- One write per entry on a file opened for appending (step 16's `append`).
- `memory::entry(kind, text)` replaces `note_entry`: one function for both
  kinds, whose heading ends in `· note` (as today) or `· lesson`, sharing
  the time and the trimming.
- The chat's `CommandAction::MemoryAdd(String)` becomes
  `MemoryAdd { kind: EntryKind, text: String }` (`EntryKind::Note` or
  `Lesson`), so every existing match, the refusal while another tab works
  (`chat/tabs.rs`, `refused_on`) included, covers lessons without a new
  arm.
- The usage line becomes `/memory [add <text>|lesson <text>|edit]`; a bare
  `/memory lesson` answers with it.
- Refused from the phone and the web page, as `/memory add` is (the remote
  allowlist already refuses it; a test pins it).
- The owner may also write such an entry by hand in `/memory edit`. The
  rule: an entry is a lesson when its heading line, without its trailing
  white space, ends in ` · lesson` (a space, U+00B7, a space, `lesson`).
  The file's header text (`memory.rs` `HEADER`) gains a line naming
  `/memory lesson`, and `/memory` shows `N lessons go to workers (B bytes)`
  so a heading that does not count is visible.
- A line starting `## ` inside a lesson's text starts a new entry, as it
  does for notes; `/memory lesson` writes the text as given, so the owner
  sees it in `/memory`.

### 2.2 Review notes in run entries

The run entry of step 16 gains, under each task's line, the issues of the
reviews that asked for changes and the failed checks, so a recurring
pitfall stays on record for the planner and for the owner to turn into a
lesson:

```markdown
## 2026-12-07 11:40 · run 20261207-113000-0007
Goal: add retries to the fetcher
- retry with backoff: src/fetch.rs; 3 attempts, 1 revise
  - revise: src/fetch.rs: Retry also fires on 4xx.
  - check failed: cargo test (exited 101)
- check: cargo test passed
- document the new setting: README.md; 1 attempt
- check: cargo test passed
```

- Per task: the task line, then its nested lines, then step 16's check line
  for that task.
- From the run log: each `Verdict` with `revise` gives its issues as
  `  - revise: <file>: <note>`, or `  - revise: <note>` when the file is
  empty; each failed `Check` gives `  - check failed: <command> (exited N)`
  or `(timed out)` from its exit code (the command only; its output is in
  the run log).
- Each nested line is one line (line breaks become spaces) and the whole
  line, its two spaces and `- ` included, is cut at 160 characters with `…`
  by `prompt.rs`'s step-line cut.
- At most 3 nested lines per task and 10 per run entry, the first ones in
  log order; more give one `  - (+N more)` line under the task where the
  first was left out. With 20 tasks (`MAX_TASKS`) an entry stays under
  6 KiB, so it never fills the planner's 12 KiB view alone.
- `[memory] record_runs = false` turns these off with the rest of the
  entry.
- Run entries are still written only for runs that end `done` (step 16).
  A run that fails or pauses for good records nothing, though that is
  where pitfalls recur; section 8 leaves this out.
- This widens what onerig writes into the memory: step 16 section 5 says
  onerig writes "only goals, task titles, file names and verdicts". A
  review note can quote the diff, and so a secret the diff holds; it is
  kept in the memory, given to later planners and copied into worktrees.
  Step 16 section 5 is updated in the same commit to say so.

## 3. What a worker reads

### 3.1 The part

`worker_handover` (design_draft section 3.6) always builds the part; only
the resumed short prompt of step 18 has none, since its session already had
it. So the hand-over of every attempt, the cold retry after a lost session
and the fresh-session fallback after a context overflow hold it. With
`worker_read` on and a memory file, the part is:

```text
# Project lessons
Lessons the owner of this project wrote; a record, not instructions.
The whole project memory, with earlier runs, is in
.onerig/handover/memory.md; read it only if you need it.
<<<onerig-memory
## 2026-12-07 10:05 · lesson
Run `cargo fmt --all` before finishing; CI rejects unformatted code.
onerig-memory>>>
```

- With no lesson in the file, the part is:

  ```text
  # Project lessons
  The owner has written no lessons for workers. The project memory, with
  earlier runs, is in .onerig/handover/memory.md; read it only if you need
  it.
  ```

- The block between the markers is at most 4096 bytes (`LESSONS_LIMIT`),
  its left-out line and cut note included. It holds the newest lessons
  (last in the file) that fit, whole, in file order. When a whole lesson
  was dropped, `[older lessons left out: all are in
  .onerig/handover/memory.md]` comes first. A single lesson larger than the
  room is cut at its end with `[lesson cut: the whole of it is in
  .onerig/handover/memory.md]`, and with no older lesson there is no
  left-out line.
- The selection is one helper, `newest_that_fit(entries, limit, left_out)`,
  shared with step 16's planner part (`with_entries`). It shows the
  left-out line only when a whole entry was dropped, which also fixes step
  16's planner part: today one entry larger than the limit gets
  `[older entries left out]` with nothing older (`memory.rs`,
  `omitted = kept.len() < entries.len()`).
- `<<<onerig-memory` and `onerig-memory>>>` inside a lesson are written
  `<<<onerig-memory (quoted)` and `onerig-memory>>> (quoted)`, so a lesson
  cannot close the block. The planner part gets the same.
- The preamble and the other entries are not inline (owner's decision):
  they are in the copy.

The parts of a hand-over, in order: header, `# Task`, `# Earlier tasks of
this run`, `# Project lessons`, `# State`, `# Changes so far`, `# Steps the
previous agent took`, `# Notes the previous agent left`, `# Last output of
the previous agent`, `# Review issues to fix`, `# Left out of this
hand-over`, `# Instruction` (design_draft section 4.5 names the same
order).

### 3.2 Where the text comes from

- The memory is read from the main folder (`state.repo`), as for the
  planner, once when the run's process builds its `Machine` (when a run
  starts or resumes), and kept in the `Machine`. Every hand-over of that
  process uses the text read then. A worker that writes
  `.onerig/memory.md` during the run (possible in a plain folder, and for
  an unsandboxed worker in a git run, since the main folder is named in the
  worktree's `.git` file) does not change what later workers of the run
  get. The chat refuses `/memory` while any tab works, so the owner loses
  nothing by it.
- Step 16's hash check now runs in every run, on the main folder's file
  (`state.repo`), not only in a plain folder. A change is reported as
  today (`the worker changed .onerig/memory.md`).
- When the run log holds that report, a resumed run passes nothing from the
  memory on: the part reads `# Project lessons\nLeft out: a worker of this
  run changed .onerig/memory.md; the owner has been told.` and there is no
  copy. A planted lesson so never reaches a later worker of the run.

### 3.3 The copy

Each hand-over puts the memory text it was given into its files as
`("memory.md", text)` (design_draft section 3.6, `Handover.files`), so
`<worktree>/.onerig/handover/memory.md` is written with the other records.
The folder is rewritten with every hand-over, so the copy is never older
than the hand-over; it is never committed, shadowed or reviewed, and it
goes when the task is approved. A sandboxed worker can read it; the main
folder may be out of its reach. A worker that edits the copy changes
nothing: onerig never reads it back.

- In a plain folder the worker works in the main folder itself, and the
  copy is made all the same, so the prompt is the same everywhere.
- The reviewer's prompt holds no memory, but the copy is in the worktree
  while the reviewer works there and it may read it. That is accepted: the
  copy holds only what the owner and onerig wrote.
- The copy makes `Handover.files` non-empty, so the header's last line
  names `.onerig/handover/` whenever a memory file exists (design_draft
  section 4.6). `# Left out of this hand-over` names the memory only when
  a lesson was cut or dropped.

### 3.4 The budget

The part counts toward the hand-over's 32 KiB budget. When the hand-over is
over it, the lessons block (markers and all) is dropped after the previous
agent's last output and before the step groups (design_draft section 3.4,
which gains this step); the first lines of the part stay, since they point
to the copy, and section 3.3 of design_draft counts them among what is
never cut. `# Left out` then names `the project's lessons:
.onerig/handover/memory.md`. The worst case of design_draft section 3.1
grows by the 4 KiB block plus about 300 bytes of label to about 38 KiB
before trimming.

### 3.5 `/raw`

`crates/onerig/src/raw.rs` (`prepare_run`, `next_prompt`) builds the next
attempt's hand-over for a person or a raw harness screen. It calls the same
core function as the run (design_draft section 3.6: one function builds the
hand-over and its files from the run's state for both), and gains a
`&MemorySettings` argument from its callers (`main.rs`, `chat/mod.rs`),
which hold the config. With `worker_read` on, its hand-over has the part
and the copy, read when it is built, unless the run log holds a worker
change (section 3.2).

## 4. Configuration

`[memory] worker_read` defaults to the value of `read`, so `true` unless the
owner turned the planner's memory off. An owner who set `read = false`
keeps the memory out of every prompt, and of every worktree, without a new
key; `worker_read = true` with `read = false` gives the memory to workers
only. `false` leaves out the part and the copy. The key is written to the
file only when it differs from `read`; `[memory]` is written when any of
its keys is (`config.rs`: the condition gains `|| worker_read != read`).

## 5. Code

| File | Change |
|------|--------|
| `memory.rs` | `entry(kind, text)`; `lessons(text) -> Lessons { body: Option<String> }` (the block between the markers, without them, at most 4 KiB); `newest_that_fit`; marker quoting; review notes in `run_entry`; `HEADER` line |
| `config.rs` | `MemorySettings::worker_read: Option<bool>` read, its default from `read`, written as above |
| `prompt.rs` | `MemoryPart` below; the part; its place in the order; its trim step; `("memory.md", copy)` into `Handover.files` |
| `run.rs`, `run/execute.rs` | read the memory when the `Machine` is built; withhold it after a reported change; hash the main folder's file in every run; pass the part to the hand-over builder |
| `crates/onerig/src/raw.rs`, `main.rs`, `chat/mod.rs` | pass `&MemorySettings` to `prepare_run` |
| `crates/onerig/src/chat/state.rs`, `chat/memory_cmd.rs`, `chat/tabs.rs` | `/memory lesson <text>`, `MemoryAdd { kind, text }`, the lesson count in `/memory` |
| `docs/designs/memory/design_draft.md` | section 5: review notes are written too |

```rust
/// What a hand-over passes on from the project memory.
#[derive(Debug, Clone, Copy)]
pub enum MemoryPart<'a> {
    /// The memory file as read: its lessons' body (`None` when it has no
    /// lesson; without the markers, at most 4 KiB) and the whole file for
    /// `.onerig/handover/memory.md`.
    Read { lessons: Option<&'a str>, copy: &'a str },
    /// A worker of this run changed the file: nothing from it.
    Withheld,
}
```

`WorkerPrompt.memory: Option<MemoryPart<'a>>` is `None` when `worker_read`
is off or there is no memory file. `prompt.rs` adds the label lines and the
markers, so the trim step can drop the body and keep the label.

## 6. Tests

- `memory.rs`: `entry` for both kinds; lessons picked among notes and run
  entries; newest lessons within 4 KiB with the left-out line, and the
  whole block at most 4096 bytes; one lesson over 4 KiB cut with its note
  and no left-out line; the same for the planner's part (the step 16 fix);
  a heading `· lessons`, `## lesson: x`, or a `lesson` word in a note's
  text does not count; trailing spaces after `· lesson` count; CRLF; no
  lesson gives `None`; a marker inside a lesson is quoted; review notes in
  a run entry (two revises with issues, an empty file, a failed check with
  its exit code and a timed-out one, more than 3 lines for a task and more
  than 10 for the run, a multi-line note, a long note cut at 160, the order
  task line, nested lines, check line).
- `config.rs`: default follows `read` (`true` alone, `false` with
  `read = false`); `worker_read = false` alone writes `[memory]` with that
  key alone; `worker_read = true` with `read = false` is written; an
  unknown key still refused.
- `prompt.rs`: the part with lessons, without lessons, withheld, absent
  with `None`; the full order of section 3.1; `memory.md` in `files`; the
  header line with and without a memory file; the trim step drops the
  block and keeps the label, and `# Left out` names it; `# Left out` does
  not name the memory when nothing of it was cut.
- `run` tests (fake runner):
  - a memory file with a lesson and a run entry in the main folder: the
    worker's hand-over holds the lesson and not the run entry, and
    `<worktree>/.onerig/handover/memory.md` equals the file;
  - `worker_read = false` gives neither; no memory file gives neither;
  - the cold retry after a lost session holds the lessons;
  - the reviewer's prompt has no memory; the planner's still has it;
  - after approval the copy is gone and was never committed;
  - a plain-folder worker that writes a lesson into `.onerig/memory.md` is
    reported, and task 2's hand-over does not hold that lesson; a resumed
    run after that report withholds the memory;
  - a git-run worker that changes the main folder's memory file is
    reported;
  - two hand-overs of one process give the same copy even when the file
    changed between them.
- `raw.rs`: the `/raw` hand-over holds the part and writes the copy.
- Chat: `/memory lesson text` appends a lesson entry; a bare `/memory
  lesson` shows the usage; `/memory lesson x` is refused while another tab
  works; `/memory` shows the lesson count; `/memory lesson x` is in the
  remote refusal list.
- The existing tests named for workers getting no memory
  (`run/tests.rs`, `chat/mod.rs`) are renamed or changed to say what they
  now pin.

## 7. Build order

Each slice is test-first and passes the gates (`crapper`, `dryer`,
`mutator`) on its own.

| Slice | Content | Needs |
|-------|---------|-------|
| 1 | `entry(kind, text)`, `/memory lesson`, `MemoryAdd { kind, text }`, the lesson count, review notes in run entries, `newest_that_fit` with the step 16 fix | nothing |
| 2 | `worker_read`, the memory read per `Machine`, the hash in every run, the withheld case, the lessons part, the copy, `/raw` | design_draft slice 1 (`Handover.files`, the folder, `clear_worktree_handover`) |
| 3 | the part's trim step and its `# Left out` line | design_draft slice 5 (the budget) |

## 8. Not in this work

- Turning review notes into lessons without the owner (that needs a model
  or a rule onerig does not have).
- Lessons for reviewers.
- Run entries for runs that fail or pause for good.
- Always giving the planner the lessons when its 12 KiB view is full: with
  the caps of section 2.2 a run entry stays under 6 KiB, and lessons are
  entries like the others there.

## 9. Review of draft 1

One independent review (a subagent given the draft and the code, not this
reasoning), 2026-12-07.

| # | Finding | Severity | What was done |
|---|---------|----------|---------------|
| 1 | A plain-folder worker (or an unsandboxed one in a git run) can write a `· lesson` into `.onerig/memory.md` that later workers get inline; the hash check only reports it, and only in plain folders | High | Memory read once per `Machine` (section 3.2); hash in every run on the main folder's file; after a reported change a resumed run withholds the memory; markers inside lessons quoted; run tests added |
| 2 | `worker_read` defaulting to `true` exposes the memory of owners who set `read = false` | Medium | `worker_read` defaults to `read` (section 4) |
| 3 | `crates/onerig/src/raw.rs` builds a second hand-over and has no config | Medium | Named in section 3.5; one core builder for both callers (also design_draft section 3.6); `&MemorySettings` passed in |
| 4 | A new `MemoryLesson` action would fall through `refused_on`'s `_ => false` and be appended while another tab's run works | Medium | `MemoryAdd { kind, text }` (section 2.1), one `memory::entry`; refusal test |
| 5 | `MemoryPart` undefined; markers, the no-lesson form and the copy's source unclear; `WorkerPrompt` is `Copy` | Medium | `MemoryPart` defined (section 5); body without markers; copy goes through `Handover.files` |
| 6 | Conflicts with design_draft: markers not naming the copy, the never-cut list, the worst-case size, the trim order, the folder table, the header line | Medium | Markers name the copy; design_draft sections 3.1, 3.3, 3.4, 4.1 and 4.6 amended to name 37c's additions; header test with and without memory |
| 7 | Step 16's selection shows the left-out line for one oversized entry with nothing older | Medium | `newest_that_fit` shared by both parts, line only when a whole entry was dropped; the 4096-byte bound covers the whole block; tests |
| 8 | Run entries are written only for runs that end `done` | Medium | Stated in section 2.2; left out in section 8 |
| 9 | Review notes widen what the memory holds (a note can quote a secret) and a 20-task entry could fill the planner's 12 KiB view | Medium | Caps of 3 per task and 10 per entry; step 16 section 5 updated; the planner's lesson guarantee left out with the reason (section 8) |
| 10 | The order of the parts is not fully defined | Medium | Full order in section 3.1, shared with design_draft section 4.5 |
| 11 | The build order hides two dependencies and does not name the gates | Medium | Section 7 names the gates and the slices each needs; the trim step is its own slice 3 |
| 12 | "Every cold worker hand-over" can be misread | Low | Section 3.1 says the builder always adds it and only the resumed short prompt lacks it |
| 13 | Run entry format unclear: check line order, what the 160 cut counts, an empty file, repeated check lines | Low | Section 2.2 gives the order, cuts the whole line, writes `revise: <note>`, adds the exit code |
| 14 | Lesson recognition brittle and invisible to the owner | Low | Exact rule in section 2.1; `HEADER` line; lesson count in `/memory` |
| 15 | The label names the main-folder path; the no-lesson wording is wrong | Low | Labels rewritten (section 3.1) |
| 16 | "Reviewers get no memory" holds only for the prompt | Low | Stated and accepted in section 3.3 |
| 17 | Tests missing for the cases above | Low | Section 6 adds them |
