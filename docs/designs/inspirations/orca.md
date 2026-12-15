# What onerig could take from Orca

Notes of 2026-12-15. The owner pointed at `orca.dev` and
`github.com/stablyai/orca` as another project worth reading. Orca's landing
page, README and the orchestration docs were read, and the schema was read in
the source at `main`: `src/main/runtime/orchestration/db/schema/
create-core-tables-sql.ts`, `create-graph-tables-sql.ts`,
`db/contract-constants.ts` (`SCHEMA_VERSION = 58`),
`db/decision-gates/decision-gate-store.ts`, `db/messages/message-insert.ts` and
`src/shared/rpc-contract/orchestration/orchestration-params.ts`. Nothing was
installed and nothing ran; every claim below is read from the files or the
docs, not observed. The Turkish working notes live outside the repo at
`projects/onerig-notes/orca-orchestration-vs-onerig.md`.

## 1. What it is

An "agent IDE", MIT licensed, Electron on macOS, Windows and Linux with iOS and
Android companions and a remote/SSH server. It runs 27+ CLI agents (Claude Code,
Codex, OpenCode, Grok, Gemini, Pi, Hermes Agent, …) in parallel, each in its own
worktree, with a coordinator agent starting worker agents, bots taking jobs from
Slack, Linear, GitHub or a webhook, a phone app for "needs you" and a CLI that
does everything the app does. It is the GUI/desktop twin of what onerig already
does in a terminal (worktrees, lead/worker, phone bridge), so its multi-agent
layer is the interesting part.

## 2. The orchestration schema

SQLite, schema v58. The core tables:

- **runs** — `id, objective, coordinator_handle/pane_key/orca_session_id
  (+generation), consumer_generation, legacy`. A durable namespace and the
  coordinator's home inbox; a Run never schedules or places workers.
- **messages** — `id, run_id, from_handle, to_handle, subject, body, type,
  priority (normal|high|urgent), thread_id, payload JSON, read, sequence,
  delivered_at, sender_pane_key, delivery_contract`. `type` is one of
  `status, dispatch, worker_done, merge_ready, escalation, handoff,
  decision_gate, question, heartbeat`.
- **deliveries** — `message_ids JSON, mailbox_handle, consumer_generation,
  status (outstanding|acknowledged|fenced)`. `check` returns the oldest unread
  mail as one Delivery and marks it handled; `--peek/--all` consume nothing;
  bumping the generation fences the prior consumer's outstanding Delivery.
- **tasks** — `id, run_id, parent_id, spec, task_title, status (pending|ready|
  dispatched|completed|failed|blocked), deps JSON, result, created_by_*,
  completed_at`. `deps` is a DAG; `parent_id` nests sub-tasks.
- **dispatch_contexts** — one attempt of a task: `id, task_id, assignee_*,
  status (pending|dispatched|completed|failed|circuit_broken), failure_count,
  last_failure, termination_reason, depth, retry_of_dispatch_id,
  follow_up_of_dispatch_id, last_heartbeat_at, progress_note,
  progress_updated_at, brief_context`. `depth` is 1 for a coordinator's worker
  and the default nesting limit is 4 (a missing depth fails closed as 1).
  Completing a dispatch needs the active attempt: `worker_done` carries both
  `taskId` and `dispatchId`, so a stale retry cannot settle the wrong attempt.
- **decision_gates** — `id, task_id, question, options JSON, status (pending|
  resolved|timeout), resolution`. Blocks the task until resolved; the first
  resolution is kept and a different second one fails with `answer_conflict`.
- **mutation_receipts** — `caller_fingerprint, request_id, payload_hash,
  state, receipt`: every mutation is idempotent by request id.
- Remote/federated tables (`remote_dispatch_attachments` with nine states
  including `start_unknown`/`stop_unknown`, `federation_relay_items`,
  `remote_questions`, `peer_mail_*`) are for paired machines; skip for now.

### Message rules

- `worker_done` is sent exactly once by the worker, with `--outcome succeeded|
  failed`, `--task-id`, `--dispatch-id` and `--files-modified`. `failed` means
  only "could not finish" (no repo access, …); finished work is `succeeded`
  even when tests found bugs — the problems go in the body. A task that
  succeeds unblocks its dependents even when its report lists problems.
- `escalation` carries `stopReason`: `exited` (process exit is proven), `lost`
  (pane closed, restart recovery — the original agent may still be running,
  inspect `worker-show`), `unverifiable` (liveness unknown; no mail or retry
  authorization). No `stopReason` means the worker stopped without
  `worker_done`. "Silence, a timeout or unverifiable liveness alone never
  proves exit or authorizes autonomous recovery."
- `ask` (worker → coordinator question) records the question and returns
  `pending: true`; the answer wakes the worker as mail (or `--wait/--resume`
  blocks). `status` does not wake bots; `question`/`handoff` do. `heartbeat`
  is a JSON line every 15 s while a wait is active and `last_heartbeat_at` on
  the dispatch; `task-update --note` (≤500 chars) records progress without
  waking anyone.
- Group addresses (`@all, @idle, @claude, …`) fan out to the live dispatches
  of the sender's own Run, never used for `worker_done`.
- Every CLI command takes `--json` (`{"ok":true,"result":{…}}`); failures
  exit non-zero with `error: <code>`.

## 3. What onerig has today

| Orca | onerig |
|------|--------|
| run | `store::State` in `state.json`: `phase (Planning|Executing|Reviewing|Paused|Done|Failed)`, `paused { reason, resume_phase, message, until }`, `task_index, task_base, attempt, attempts_used, lane, skipped, approved, issues, last_output_tail, last_steps, session, last_worker_session, job_seq, lanes, usage, revised_diff, base_commit` — one richer row instead of a run plus inbox |
| task + deps | `plan::Task { id, title, instructions, acceptance, lane?, from_owner }`, linear `task_index` + `attempt`; no deps, parent, ready/blocked |
| dispatch | only the `attempt` counter and `attempts_used`; per-attempt files are `handover-<task>-<attempt>.md` and `log.jsonl`; no durable attempt row, no status, no heartbeat |
| messages | `log.jsonl`: append-only `LogRecord { ts, task, attempt, lane, entry: State|Policy|Harness|Outcome }`; and `session` `TranscriptRecord { Owner|Planner|Run|System }`. No per-recipient read/delivery, no FIFO ack, no thread |
| decision gate | the lead's `pending_question` chooser (TUI and phone); a pipeline run has no gate bound to a task — only review verdicts and `PauseReason` |
| heartbeat / progress | `last_steps`, `idle_timeout`, `job_seq`; no `progress_note`, `last_heartbeat_at`, `stop_reason` |
| worker outcome | worker exit plus review verdict; "could not finish" and "finished, tests red" both burn an attempt (fe68 used all 5 attempts this way) |
| resume | `onerig resume [id|--all]`; `--all` takes every run that is not done or failed (fe68 only looked skipped once: the process running 8c82 died before reaching it). A missing worktree directory fails as `git_error` (seven PMS-Backend runs sit there, and their `onerig/<id>` branches were deleted too) |

Review loop extras onerig has that Orca's schema does not show: `PauseReason::
Stuck` when the reviewer asks for the same changes twice on an unchanged diff
(seen live on run 20261215-195213-8c82), `idle_timeout` per lane, steering a
running lead's next tool result, and the phone bridge.

## 4. Ideas, in the order they are worth doing

1. **Attempt as a first-class dispatch record.** Replace the bare `attempt`
   counter with rows such as `{ dispatch_id, task_id, lane, session_id, status,
   started_at, ended_at, failure_count, retry_of, follow_up_of }`. Every worker
   result carries its `dispatch_id` so a late result cannot settle the wrong
   attempt; repeated failures on one task give the `Stuck`/exhausted pause real
   data; `onerig runs --json` shows the history. Fits the existing
   `revised_diff`/`Stuck` work. Medium.
2. **A durable typed message inbox beside `log.jsonl`.** Keep `log.jsonl` as
   the audit log, add `messages`-like records (`type: dispatch|worker_done|
   escalation|question|heartbeat|revise|approved|status|progress`, `from`,
   `to`, `subject`, `body`, `payload`, `thread_id`, read/delivered) and FIFO
   delivery with a run generation so a resume never handles the same message
   twice. Medium-high.
3. **A decision gate bound to a task.** `{ gate_id, task_id, question,
   options[], status pending|resolved|timeout, resolution }`, first resolution
   wins, conflicting one refused, `onerig gate-resolve --id --resolution`. The
   lead chooser already exists; a pipeline run could raise a gate for a worker
   permission request or a check that keeps failing and wait task-level in the
   TUI and on the phone. Medium.
4. **Heartbeat and a progress note.** A worker-side `task-update --note` (≤500)
   equivalent, `progress_note`/`progress_updated_at`/`last_heartbeat_at` next
   to `last_steps` and `idle_timeout`; the panel can say what a lane is doing
   versus how long it has been silent, without waking anyone. Low.
5. **`stop_reason` — exited, lost, unverifiable.** For the silent-lane retry
   and `idle_timeout`: silence is not proof of exit; no automatic retry while
   liveness is unverifiable; write the reason into the handover and state. Low-
   medium; less double work and fewer duplicate commits.
6. **Worker outcome semantics: succeeded ≠ tests pass.** `outcome succeeded|
   failed` with `failed` meaning only "could not finish"; a red check or review
   is `succeeded` plus problems, which becomes a `revise` instead of a burned
   attempt. Low; saves attempts.
7. **CLI parity and idempotency.** `--json` on `runs`/`resume`; a request id on
   mutations so a retried command is not applied twice. Low.
8. **Resume with a missing worktree.** Orca creates a worker's worktree in
   `worker-start`; onerig's resume fails with `git_error` when the directory is
   gone. Restore it on resume: prune stale entries, check the branch out again
   when `refs/heads/onerig/<run>` still exists, otherwise create it at the
   run's `task_base` (or `base_commit`, or HEAD). Low-medium; unblocks the
   seven PMS-Backend runs.
9. **DAG deps, parent/child and a depth limit** (default 4, fail-closed) —
   only when the lead starts producing parallel plans. Later.

## 5. Also noticed, further away

- Inline diff line comments sent back to the agent as one line-anchored batch
  (Orca's Annotate AI Diff); the onerig review could collect notes per line
  instead of one `revise()` message.
- A "needs you first" jump palette across tabs, worktrees and paused runs.
- Subscription quota percentages with reset times and account switching; onerig
  prints a quota line and knows `Paused { until }` per pause.
- Design mode (click an element, get its HTML/styles/selector into the prompt),
  dictation, an emulator pane, split panes — GUI things, not TUI things.
