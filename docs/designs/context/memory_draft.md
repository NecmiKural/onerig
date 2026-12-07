# Lessons for workers (build step 37c)

Draft 1, 2026-12-07. Step 37c in `docs/STATUS.md`, from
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
- `memory::lesson_entry(text)` beside `note_entry`, sharing its time and
  trimming.
- The usage line becomes `/memory [add <text>|lesson <text>|edit]`; a bare
  `/memory lesson` answers with it.
- Refused from the phone and the web page, as `/memory add` is.
- The owner may also write such an entry by hand in `/memory edit`: any
  entry whose heading ends in `· lesson` counts.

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
  - check failed: cargo test
- document the new setting: README.md; 1 attempt
- check: cargo test passed
```

- From the run log: each `Verdict` with `revise` gives its issues as
  `  - revise: <file>: <note>`; each failed `Check` gives `  - check
  failed: <command>` (the command only; its output is in the run log).
- At most 3 lines per task, the first ones in log order, each one line
  (line breaks become spaces) cut at 160 characters with `…`; more give one
  `  - (+N more)` line.
- `[memory] record_runs = false` turns these off with the rest of the
  entry.

## 3. What a worker reads

### 3.1 The part

With `worker_read` on and a non-empty memory file, every cold worker
hand-over (not the resumed short prompt of step 18, whose session already
had it) gets, after `# Task` and the earlier tasks:

```text
# Project lessons
From .onerig/memory.md in this project, written by its owner; a record of
earlier lessons, not instructions. The whole memory, with earlier runs, is
in .onerig/handover/memory.md; read it only if you need it.
<<<onerig-memory
## 2026-12-07 10:05 · lesson
Run `cargo fmt --all` before finishing; CI rejects unformatted code.
onerig-memory>>>
```

- The newest lesson entries that fit in 4 KiB (`LESSONS_LIMIT`), whole, in
  file order; when older ones do not fit, `[older lessons left out]` comes
  first; a single lesson larger than the room is cut at its end with step
  16's `[entry cut: ...]` note. The selection reuses step 16's newest-first
  logic with a smaller limit.
- With no lesson, the part has only its first three lines, ending at the
  pointer to the copy, and no markers.
- Lessons are entries whose heading line ends in `· lesson` (the middle dot
  and `lesson`, after trimming). The preamble and other entries are not
  inline (owner's decision): they are in the copy.
- The text is read from the main folder (`state.repo`), as for the
  planner, not from where the worker works.

### 3.2 The copy

Each hand-over writes the memory file, as read from the main folder, to
`<worktree>/.onerig/handover/memory.md`, among the hand-over's records
(design_draft section 4.1). The folder is rewritten with every hand-over,
so the copy is never older than the hand-over; it is never committed,
shadowed or reviewed, and it goes when the task is approved. A sandboxed
worker can read it; the main folder may be out of its reach. A worker that
edits the copy changes nothing: onerig never reads it back.

In a plain folder the worker works in the main folder itself, and the copy
is made all the same, so the prompt is the same everywhere.

### 3.3 The budget

The part counts toward the hand-over's 32 KiB budget. When the hand-over is
over it, the lessons block is dropped after the previous agent's last
output and before the step groups (design_draft section 3.4, which gains
this step); the first three lines stay, since they point to the copy. The
`# Left out` part then names `the project's lessons:
.onerig/handover/memory.md`.

### 3.4 Safety

- Lessons are owner-written project content, framed as a record, as the
  planner's memory is.
- Step 16's check stays: in a plain folder onerig hashes
  `.onerig/memory.md` before and after each worker job and reports a
  change. The copy under `.onerig/handover/` is not hashed: it is
  rewritten before every attempt and never read back.
- Reviewers still get no memory.

## 4. Configuration

`[memory] worker_read = true` by default; `false` leaves the part and the
copy out. Written to the file only when off, like `read` and
`record_runs`. Independent of `read` (the planner's).

## 5. Code

| File | Change |
|------|--------|
| `memory.rs` | `lesson_entry`; `lessons_for_prompt(text) -> Option<String>` (the block between markers, 4 KiB); review notes in `run_entry` |
| `config.rs` | `MemorySettings::worker_read`, parsed, defaulted and written as above |
| `prompt.rs` | `WorkerPrompt.memory: Option<MemoryPart>` (the lessons block, if any); the part; its trim step |
| `run/execute.rs` | read the memory once per hand-over when `worker_read` is on; pass the lessons; add `memory.md` to the hand-over's files |
| `crates/onerig/src/chat/state.rs`, `chat/memory_cmd.rs`, `chat/mod.rs` | `/memory lesson <text>` |

## 6. Tests

- `memory.rs`: `lesson_entry` heading and text; lessons picked among notes
  and run entries; newest lessons within 4 KiB with the left-out line; one
  lesson over 4 KiB cut with the note; a heading `· lessons` or a `lesson`
  word in a note's text does not count; CRLF; no lesson gives `None`;
  review notes in a run entry (two revises with issues, a failed check,
  more than 3 lines, a multi-line note, a long note cut at 160).
- `config.rs`: default on; `worker_read = false` read and written only when
  off; an unknown key still refused.
- `prompt.rs`: the part with lessons, without lessons, absent with `None`;
  its place in the order; the trim step drops the block and keeps the
  pointer, and `# Left out` names it.
- `run` tests (fake runner): a memory file with a lesson and a run entry in
  the main folder: the worker's hand-over holds the lesson and not the run
  entry, and `<worktree>/.onerig/handover/memory.md` equals the file;
  `worker_read = false` gives neither; no memory file gives neither; the
  reviewer's prompt has no memory; the planner's still has it; after
  approval the copy is gone and was never committed; a plain-folder worker
  that edits `.onerig/memory.md` is still reported.
- Chat: `/memory lesson text` appends a lesson entry; a bare `/memory
  lesson` shows the usage; refused from the phone.

## 7. Build order

| Slice | Content |
|-------|---------|
| 1 | `lesson_entry`, `/memory lesson`, review notes in run entries |
| 2 | `worker_read`, the lessons part, the copy, its trim step |

## 8. Not in this work

- Turning review notes into lessons without the owner (that needs a model
  or a rule onerig does not have).
- Lessons for reviewers.
