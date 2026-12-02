# Each lane's remaining quota and reset time (build step 14b)

Draft 1, 2026-12-02. Part of step 14 (see `design_draft.md` beside this
file for 14a). Goal: see how much quota each lane has left and when it
resets, in the chat panel and in `onerig doctor`, and move on from a lane
that is nearly spent before it fails with a 429.

## 1. What can be observed, for free

| Harness | Source | What it says |
|---|---|---|
| `agy` | `agy -p /usage` (today's `quota_spawn`) | remaining fraction and reset, per quota group |
| `claude` | `rate_limit_event` lines in every job's stream (fixture: `rate_limit_info` with `status`, `rateLimitType`, `utilization`, `resetsAt`, and `unifiedWindows` holding each window, such as `five_hour` and `seven_day`, with its own `utilization`, `resetsAt` and `status`) | how much of each window is used, and when each resets |
| `codex`, `opencode`, `pi` | nothing captured so far | unknown; the live run looks for it (OpenAI Codex may report its windows) |

onerig makes no extra model call to learn quota: Claude's figures arrive
with jobs it runs anyway, and `agy`'s `/usage` is the existing free probe.

## 2. Reports from jobs

- The Claude adapter's `parse` turns a `rate_limit_event` into a new
  `HarnessEvent::Quota(QuotaReport)`: for each window in `unifiedWindows`
  (or the single `rate_limit_info` window when there are none), remaining
  is `1 - utilization` and reset is `resetsAt` (seconds, kept as
  milliseconds). The lane's report is the window with the least remaining;
  its name (`five_hour`, `seven_day`) is kept for display. `QuotaReport`
  gains `window: Option<String>`.
- The run keeps the last report per quota pool with the time it was seen
  (`State`, `#[serde(default)]`). A pool is a login: lanes with the same
  harness and the same account (step 13; no account is the harness's usual
  login) share one, except lanes with a `base_url`, which are the gateway's
  (step 28) and keep their own.
- A report is current until its reset time passes; then it is dropped.

## 3. Using it

- Lane selection already skips an automatic lane whose `quota()` report is
  below `[policy] min_remaining`. When the runner has no live report (every
  harness except `agy`), the last current report of the lane's pool is used
  instead. So a Claude lane whose seven-day window is at 97% is passed over
  before it fails, and the hand-over moves to the next lane, as for `agy`
  today; the log says `Quota { lane, remaining_fraction, reset_at }` as now.
- A lane passed over this way is marked exhausted until the report's reset,
  like a lane that failed with quota.

## 4. Showing it

- The chat panel's lane list shows, for a lane with a current report,
  `14% of 7-day left, resets Tue 13:00` (local time; `5-hour` for that
  window). Lanes without one show nothing new.
- The reports are also kept outside runs, in `<data home>/onerig/quota.json`
  (pool → report and time seen), written after each job that reported one
  and by the chat screen. `onerig doctor` adds them to each lane's line:
  `ok 2.1.330, 14% of 7-day left (seen 2 h ago), resets Tue 13:00`. A report
  past its reset is not shown. The file holds no secret: pool names are the
  harness and the account name.

## 5. Tests

- Claude adapter: the fixture's `rate_limit_event` gives the report of the
  window with the least remaining, with its name and reset in milliseconds;
  a line without `unifiedWindows` uses `rate_limit_info`.
- Pools: two Claude lanes on one account share a report; different accounts
  and gateway lanes do not.
- Selection (fake runner reporting `Quota` events): a lane under
  `min_remaining` is passed over and marked until its reset; a report past
  its reset is ignored; a live `quota()` report wins over a stored one.
- `quota.json`: written after a job, read by `doctor`, expired reports left
  out; the doctor line and the panel text.
- No test reaches a network.

## 6. Done when

The tests pass, and the owner sees a Claude lane's window in the panel and
in `doctor` after a real job, with the go-ahead for that live run.
