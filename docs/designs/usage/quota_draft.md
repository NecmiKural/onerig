# Each lane's remaining quota and reset time (build step 14b)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 7
lists what changed). Part of step 14 (see `design_draft.md` beside this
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
  `HarnessEvent::Quota` carrying every window it names: each window of
  `unifiedWindows` (or the single `rate_limit_info` window when there are
  none) with its kind, remaining fraction and reset (`resetsAt` seconds,
  kept as milliseconds). A window's kind is a `Copy` enum (`FiveHour`,
  `SevenDay`, `Other`), so `QuotaReport` stays `Copy`.
- Remaining is `1 - utilization`. A window whose `status` is `rejected`
  counts as 0 whatever its utilization says; a window without
  `utilization` is skipped, not read as full.
- Overage: when `isUsingOverage` is true, or `overageStatus` is not
  `rejected`, the account keeps working on paid overage after a window
  runs out. Then the lane is not passed over early (it would keep running
  and paying); the panel says `using overage`. Only `rejected` overage
  makes a spent window block the lane.

## 2a. Pools

One function, `pool_key(lane)`, says which lanes share a quota, used both
for the reports and by `mark_exhausted` (replacing today's `shares_pool`):

- a gateway lane (`base_url`): the `base_url` and the model, as step 28;
- otherwise the harness, the account (step 13) or `default` for the
  harness's usual login, and, for `agy`, the lane's `quota_group` (Gemini
  and Claude-and-GPT models have different remaining amounts on one
  login).

This changes one thing on purpose: two lanes of one harness without an
account now share an exhausted mark, since they use the same login.

## 2b. Where reports live

- In one store, `<data home>/onerig/quota.json`: pool key → windows, each
  with remaining, reset and the time it was seen. No copy in the run state;
  lane selection reads the store, so a run also sees reports that chat
  tabs or other runs wrote.
- Written after each job that reported, by read, merge (newest `seen_at`
  per window wins) and write through a temporary file with a unique name
  (process id and a random suffix), then a rename. Two writers at once can
  lose one update; the next job writes it again.
- A window is current until its reset passes. When reading, the tightest
  current window of a pool is its report.

## 3. Using it

- Lane selection already skips an automatic worker lane whose `quota()`
  report is below `[policy] min_remaining` (`policy::blocked_by`, which
  also marks it exhausted until the reset). When the runner has no live
  report (every harness except `agy`), the pool's current report from the
  store is used instead. A live report wins over a stored one.
- A stored report above `min_remaining` that is newer than a lane's
  exhausted mark clears that mark: the window has room again.
- The minimum mark of 60 s still applies, so a reset time in the past or
  a clock that differs from the server's cannot make a lane spin.
- Planner and reviewer chains record their reports (from `turn.rs` and the
  review job) but do not yet skip a lane by quota; that is step 14c's
  routing.

## 4. Showing it

- The chat panel's lane list shows, for a lane with a current report,
  `14% of 7-day left, resets Tue 13:00` (local time), the tightest window,
  and `using overage` when that applies. Lanes without one show nothing
  new.
- `onerig doctor` adds the stored report to each lane's line (its
  `with_quota` uses the store when `runner.quota` has none): `ok 2.1.330,
  14% of 7-day left (seen 2 h ago), resets Tue 13:00`. A window past its
  reset is not shown. The file holds no secret: pool keys are the harness,
  the account name, the quota group or the gateway URL.
- The new event gets an arm in every match on `HarnessEvent` (plain, live
  screen, chat formatting and remote, store, fake), shown nowhere but the
  panel.

## 5. Tests

- Claude adapter: the fixture's `rate_limit_event` gives both windows with
  their kinds, remaining and resets in milliseconds; a line without
  `unifiedWindows` uses `rate_limit_info`; a `rejected` window is 0; a
  window without `utilization` is skipped; overage in use is reported.
- Pools: `pool_key` for each case; two lanes on one login share, different
  accounts, `agy` quota groups and gateways do not; two no-account lanes of
  one harness now share an exhausted mark.
- One window expiring leaves the other as the report.
- Selection (fake runner reporting `Quota` events): a lane under
  `min_remaining` is passed over and marked until its reset; a report past
  its reset is ignored; a live `quota()` report wins over a stored one.
- `quota.json`: written after a job, merged by newest `seen_at` when two
  writers race (unique temporary names), read by `doctor` and by selection,
  expired windows left out; a newer report above `min_remaining` clears an
  exhausted mark; the 60 s minimum mark still holds; overage keeps a lane
  in play; the doctor line and the panel text.
- No test reaches a network.

## 6. Done when

The tests pass, and the owner sees a Claude lane's window in the panel and
in `doctor` after a real job, with the go-ahead for that live run.

## 7. Changes from draft 1

- One `pool_key` for reports and exhausted marks, with `agy` quota groups,
  and no-account lanes of one harness sharing on purpose.
- Every window is stored; the tightest current one is the report.
- `rejected` windows are 0, windows without utilization are skipped, and
  overage in use keeps a lane in play.
- `QuotaReport` stays `Copy` with a window-kind enum.
- One store, `quota.json`, with unique temporary names and a merge; no copy
  in the run state.
- A newer report clears a mark; planner and reviewer chains only record.
