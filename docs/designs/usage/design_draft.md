# Token and cost totals, and a cost brake (build step 14a)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 7
lists what changed). Step 14 in `docs/STATUS.md` holds three things; this
note is the first, and the other two get notes of their own:

- **14a (this note):** per-run token and cost totals in the panel and the
  plain output, and `[run] max_cost_usd`, which pauses a run before it
  spends more.
- **14b:** each lane's remaining quota and reset time, in the panel and in
  `doctor`, warning before a limit is hit.
- **14c:** routing modes for a chain beside `order` (`smart`, `pace`).

## 1. What the harnesses report

From the captured fixtures (`crates/onerig-core/tests/fixtures/`):

| Harness | Where | Tokens | Cost |
|---|---|---|---|
| `claude` | the `result` line only (never the per-message usage) | `usage.input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens` | `total_cost_usd` (list price; on a subscription it is what the work would cost, not what is billed) |
| `codex` | `turn.completed` | `usage.input_tokens` minus `cached_input_tokens` (the first includes the second), `cached_input_tokens`, `output_tokens` | none |
| `opencode` | `step_finish` | `part.tokens` (not in any captured fixture: field names unchecked until the live run) | `part.cost` (same) |
| `pi` | `message_end` lines whose message role is `assistant` (usage also repeats on `message_update`, `turn_end` and `agent_end`) | `usage.input`, `output`, `cacheRead`, `cacheWrite` | `usage.cost.total` |
| `agy` | the `result` line only (its `step_update` usages add up to it) | `usage.input_tokens`, `output_tokens` plus `thinking_tokens`, `cache_read_tokens` | none |

So tokens are known for most jobs and cost only for some.

## 2. Usage per job

- A new `HarnessEvent::Usage(Usage)` with `input`, `output`, `cache_read`,
  `cache_write` (tokens, `u64`) and `cost_micros: Option<u64>` (millionths
  of a dollar, so `HarnessEvent` keeps `Eq`). Each adapter's
  `parse` reports it from the lines of section 1; a job's usage is the sum
  of the events it reported (OpenCode reports one per step).
- Where a harness gives tokens but no cost, the lane may say what its model
  costs:

  ```toml
  [lanes.deepseek]
  harness = "codex"
  model = "deepseek-flash"
  price = { input = 0.27, output = 1.10, cache_read = 0.07 }  # USD per million tokens
  ```

  onerig then works out the cost from the tokens. A `price` on the lane
  wins over the harness's own cost, since a proxy can report $0 (pi through
  the M365 proxy reports all zeros). Usage whose tokens and cost are all
  zero is treated as unknown. With neither a cost nor a `price`, the job's
  cost is unknown.
- A job that reported no usage at all (a timed-out Claude job never writes
  its `result` line) counts as unpriced, not as $0. Manual and hand-over
  lanes run no harness job and count as nothing.
- A resumed job (step 18) may report its session's running total: Claude
  restores a session's cost on `--resume`, and Codex's `turn.completed`
  may sum the whole thread. Neither is confirmed by a fixture yet. So the
  task's `TaskSession` keeps the last usage its session reported, and a
  resumed job counts the difference when its figures are not smaller; when
  they are smaller, they were per job and count as they are. The live run
  captures one resumed job per harness as a fixture.
- `price` is checked at load (each value finite and not negative; at least
  one given), written by `config::save`, kept by the `/model` picker on a
  model change only when the model stays the same, and shown in the project
  approval summary.

## 3. Totals

- The run state keeps totals per lane: tokens by kind, known cost, and the
  number of jobs whose cost was unknown (`#[serde(default)]`, state format
  stays 1). Planner, reviewer and worker jobs all count, each to its lane.
- Each finished job writes one `StateEvent::JobUsage { lane, role, usage }`
  to the run log; the raw `Usage` harness events are not logged one by one
  (`Machine::job` logs every harness event today, which would count it
  twice), and the plain and live screens ignore them.
- A job stopped by the owner still adds what it reported to the totals,
  and the state is saved before the stop returns.
- The chat panel and the dashboard show the run's totals: tokens in and out
  (with cache reads), and the known cost as `$0.42`, followed by `+ 3 jobs
  unpriced` when some were unknown. The plain output prints one line at the
  end of each job with the job's tokens and cost, and the run's total.
- The chat screen also shows a session's total across its runs and planner
  turns (planner turns outside a run count too: the planner's `result` line
  has its cost). `run_turn` adds up usage across its proposal retry and its
  lane fail-over; the session keeps its total in its session file
  (`chat/sessions.rs`).

## 4. The cost brake

```toml
[run]
max_cost_usd = 5.0
```

- The brake is checked before planning, before each worker attempt (in
  `execute()`, before the attempt is counted, so a pause spends no
  attempt) and before each review. It is not checked between a lost
  session and its cold retry (step 18): both are one attempt.
- When the run's known cost is at least its allowance, the run pauses with
  a new reason `CostLimit` and the message "the run's known cost $5.02
  reached its allowance of $5.00 (max_cost_usd); `onerig resume` allows
  another $5.00". The allowance starts at `max_cost_usd`; resuming a
  `CostLimit` pause adds `max_cost_usd` to it (kept in the state), so each
  resume grants one more budget of the same size. Raising `max_cost_usd`
  in the configuration changes the size of the next one.
- An older onerig cannot read a state paused with `CostLimit`; `onerig
  resume` from such a binary fails with its format error.
- Only known cost counts. When jobs were unpriced, the pause message and
  the panel say so, so the owner knows the true cost may be higher. A run
  whose lanes report no cost and have no `price` is never stopped by the
  brake; `onerig run` prints a warning at start when `max_cost_usd` is set
  and no lane in the run can report or work out a cost (each adapter says
  whether it reports cost; a lane with `price` can always work it out).
- A job that is running is not stopped: the brake acts between jobs, so a
  run can end a little above the limit, by at most one job.
- `max_cost_usd` is per run. Without it, nothing stops.

## 5. Tests

- Each adapter: its fixture's usage line gives the expected `Usage`;
  OpenCode's per-step usage adds up; a line without usage gives none.
- `price`: loads, refuses negative or empty, saves; cost worked out from
  tokens; a harness's cost wins.
- Run (fake runner with a `usage` field per step): totals per lane and role;
  unpriced jobs counted; a `Usage` log entry per job; the brake pauses
  before the job that would follow the limit, not during one; resume goes
  on and the next check uses the same limit; no `max_cost_usd`, no pause;
  the warning when no lane can report a cost.
- Panel and plain output show the totals and the unpriced count.
- No double count: agy's `step_update` and pi's repeated usage lines are not
  added; codex's cached tokens are not counted as plain input; all-zero
  usage is unknown; a lane `price` wins over a reported $0; a job without a
  usage line is unpriced; a stopped job is still counted; a resumed job with
  larger figures counts the difference; the brake is not checked before a
  cold retry and spends no attempt; resuming a `CostLimit` pause allows one
  more budget; a planner turn's usage across its retry and fail-over adds
  up.
- No test reaches a network.

## 6. Done when

The tests pass, and the owner sees the totals in a real run, and a run with
a small `max_cost_usd` pause, with the go-ahead for that live run.

## 7. Changes from draft 1

- Fields fixed: Claude and agy from their `result` line only, pi from
  assistant `message_end` only, Codex input without its cached part;
  OpenCode's fields marked unchecked.
- Resumed sessions: running totals counted as a difference.
- A reported $0 does not hide a lane's `price`; all-zero usage is unknown;
  a job without usage is unpriced.
- The brake: where it is checked, no attempt spent, no check before a cold
  retry, and resuming grants one more budget instead of pausing again at
  once.
- Cost in micro-dollars; one `JobUsage` log entry per job; a stopped job
  still counted; chat turn totals across retries; the older-binary note.

## 8. A budget per lane (step 50)

`max_cost_usd` caps one run and `[lead] token_cap` one lead session. A budget
caps a lane over a day, a week or thirty days, whatever ran on it.

- **Where it is checked.** Every job of a planner, reviewer, worker, kibitzer or
  the lead goes through `Lanes` in the binary. It counts a job's usage after the
  job and refuses the next one with a quota failure, so each chain falls through
  as it does for a harness's own limit. A run also asks before it picks a worker
  or a reviewer, so a spent lane costs no attempt.
- **One lane, not its login.** A harness's quota failure marks every lane on the
  same login. A budget is the lane's own, so nothing is marked and it is read
  again before each job: a budget raised in the configuration counts at once.
- **The period** starts with the first job after the last period ended, as a
  harness's own window does. One sum per lane is enough, no usage history is
  kept, and the end is known for the pause's `until`.
- **Going over.** A running job is not cut short: the work would be lost and
  paid for. The lane can go over by one job.
- **Resumed sessions** count the difference of section 2, from the last usage of
  the lane's twenty newest sessions, kept across periods.
- **`budget.json`** is written under a lock, since tabs and other onerigs end jobs
  at the same time. When it cannot be read, lanes with a budget stop and say
  which file to delete; starting from zero would spend the budget twice.
- **Not counted:** `onerig raw`, a native lead, and a `command` lane, which
  reports no usage and may not have a budget. A lane with a budget in dollars and
  no known cost gets a warning at the start.
