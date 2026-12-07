# Concepts brief: cross-lane context continuity (step 37)

Owner's decision, 2026-12-05, following
`docs/designs/inspirations/openviking.md`: adopt the low-overhead,
zero-daemon context ideas that help tasks survive mid-attempt lane switches
and keep recurring lessons across runs.

Builds on step 16 (`.onerig/memory.md`), step 18 (same-lane session resume),
step 29 (continuation hand-over) and step 36 (budgeted continuation
hand-over and context-overflow recovery). Stays strictly within onerig's rules:
single lightweight Rust binary, no daemon, no vector database, no extra LLM
calls in core and no credentials held.

## Direction (to be drafted)

1. **Step 37a — L0/L1/L2 layered hand-over and grouped attempt steps
   (highest value, build first).**
   - Pairs directly with step 36: step 36 bounds inline `.onerig/handover.md`
     and states what was omitted, while 37a keeps the uncut L2 artifacts
     readable on disk under `<worktree>/.onerig/handover/` (`diff.patch`,
     `steps.txt`, `output.txt`, `check.txt`) whenever an attempt's diff, step
     list, output tail or check log exceeds inline caps, so trimmed details
     are never lost. Keeping L2 inside the
     worktree keeps it reachable for sandboxed workers (`codex --sandbox
     workspace-write`, `claude`, `opencode`, `pi`) and manual hand-overs;
     `run/review.rs` cleans up `<worktree>/.onerig/handover/` alongside
     `.onerig/handover.md` on task approval/completion so nothing leaks into
     commits or plain-folder snapshots.
   - Group interrupted-attempt steps deterministically in the prompt (files
     read, files edited, commands run, blocked/failed commands, plus the last
     few chronological steps) with file pointers to `.onerig/handover/<file>`
     when trimmed; update the prompt header line in
     `crates/onerig-core/src/prompt.rs` when L2 files exist.
   - Add a concise L0 summary of earlier completed tasks in the same run
     (task id/title and touched files) so a worker starting a later task sees
     what earlier tasks already landed.

2. **Step 37b — Optional worker scratchpad (`.onerig/progress.md`).**
   - Lightweight, opt-in hint in the worker prompt: on multi-step tasks, the
     worker may jot brief working notes and remaining work in
     `<worktree>/.onerig/progress.md`. No mandatory extra tool call on small
     tasks.
   - On a subsequent cold attempt after an interrupted end (`Quota`,
     `Timeout`, `Failed`, `Interrupted`), include `.onerig/progress.md`
     bounded (e.g. 4 KiB) between markers (`<<<onerig-progress` ...
     `onerig-progress>>>`), labelled as a record from the previous agent, not
     instructions (uncut copy kept under `.onerig/handover/` if larger).
   - Cleaned up on task approval/completion alongside `.onerig/handover.md`;
     excluded from git (`info/exclude`) and plain-folder shadow commits; never
     sent to the reviewer as part of the diff.
   - Low implementation cost (~30–50 lines), so even if only some harnesses
     write it before running out of quota, it costs nothing when absent.

3. **Step 37c — Project lessons / pitfalls in `.onerig/memory.md` and bounded
   worker context.**
   - Extend step 16 (`crates/onerig-core/src/memory.rs`): capture concise
     `revise` issue notes in run entries (or dedicated `## <time> · lesson`
     entries via `/memory lesson <text>`), so recurring review and check
     pitfalls are not dropped when a run finishes.
   - Optionally pass a short, strictly bounded block of lasting project notes
     or lessons (e.g. up to 2–4 KiB, inside `<<<onerig-memory` ...
     `onerig-memory>>>` markers, labelled as a record, not instructions) to
     workers too, controlled by `[memory] worker_read`. Preserves step 16's
     plain-folder tamper hash check.

4. **Folded into step 31c (`onerig-gateway`) — Context-window awareness.**
   - Optional `context_window` per member in `gateway.toml` for mixed-vendor
     groups (step 31c). Before forwarding or failing over, estimate the
     incoming request size cheaply from bytes (without full JSON parsing,
     matching `serve`'s existing design) and skip members whose configured
     window is clearly too small.

## Open questions before drafting

1. **Inline diff cap when L2 `diff.patch` exists (37a):** Keep the current
   60 KiB inline cap (and write `diff.patch` only when exceeded), or lower the
   inline cap (e.g. 16 KiB) whenever `diff.patch` is written on disk so
   smaller or cheaper workers save tokens?
2. **Worker memory scope and default (37c):** Should `[memory] worker_read`
   default to `true` or `false`, and should workers receive only explicit
   lessons/preamble (not recent run logs) to keep worker prompts focused?
3. **Build order:** Start with a design draft and Goldfish review for
   **37a + 37b** together (both touch `prompt.rs` and `run/execute.rs`), then
   **37c** (`memory.rs`), and leave context-window checks for **31c**?

Answers (owner, 2026-12-07):

1. When the full diff is written to `<worktree>/.onerig/handover/diff.patch`,
   the inline diff in the prompt drops to 16 KiB (today 60 KiB).
2. `[memory] worker_read` defaults to `true`. Workers get only lessons
   inline (bounded to 2 to 4 KiB, between `<<<onerig-memory` and
   `onerig-memory>>>`, labelled a record, not instructions). Older run
   records are not inline, but a worker that needs them can read them on
   demand: the prompt points to a copy it can reach from the worktree (for
   example under `.onerig/handover/`, which sandboxed workers can read), not
   to the main folder. Step 16's plain-folder tamper hash check stays.
3. One design draft for 36, 37a and 37b together (they share `prompt.rs`
   and `run/execute.rs`), built slice by slice; then a second draft for 37c
   (`memory.rs`). Context-window checks stay in step 31c, not in this work.

The drafts: `docs/designs/context/design_draft.md` (36, 37a, 37b) and
`docs/designs/context/memory_draft.md` (37c).
