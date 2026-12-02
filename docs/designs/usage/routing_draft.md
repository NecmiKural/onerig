# Routing modes for the worker chain (build step 14c)

Draft 2, 2026-12-02, after one independent review of draft 1. Part of step 14 (14a: `design_draft.md`, 14b:
`quota_draft.md`, beside this file). From magpie
(`docs/designs/inspirations/magpie.md`): besides taking lanes in the
order written, choose by quota.

## 1. Modes

```toml
[policy]
routing = "order"   # or "smart" or "pace"
```

- `order` (the default): today's rule, the first usable lane in chain
  order.
- `smart`: of the usable lanes with a current quota report (step 14b), the
  one whose report resets soonest: its quota renews anyway, so it is the
  cheapest to spend. Lanes without a report come after them, in chain
  order.
- `pace`: of the usable lanes with a current report, the one with the most
  quota left per hour until its reset (`remaining_fraction / hours to
  reset`, with at least one minute to reset), so no window runs dry long
  before it renews while another sits full. Lanes without a report come
  after them, in chain order.

- A lane's report is its tightest current window (the one with the least
  left, as 14b shows it), and `smart` uses that window's reset. So a lane
  whose seven-day window is tightest ranks by its seven-day reset even if
  its five-hour window renews sooner; this is on purpose, since the
  tightest window is the one that stops the lane.
- A report without a reset time counts as no report in both modes.
  `remaining_fraction` is clamped to 0..1, and a reset already past counts
  as one minute away (live reports, unlike stored ones, are not filtered
  for expiry).
- Lanes are ranked in three groups: lanes with a usable report, by the
  mode; then lanes without one, in chain order; then lanes running on paid
  overage (14b), in chain order, since they cost money and lanes without a
  report may not.
- Ties keep chain order. Lanes on one pool get the same report, so they
  keep chain order between them and nothing oscillates.
- `smart` spends a lane down to `min_remaining`, so a long task is more
  likely to run out midway than with `order`; the task then moves lanes
  (step 29 hand-over) and loses a resumed session (step 18). Raise
  `min_remaining` to keep more headroom.

## 2. What stays the same

- Only the choice among usable automatic worker lanes changes. A lane that
  is off, failed its probe, is exhausted, is skipped for the task or is
  below `min_remaining` is not usable, as today.
- A task keeps its current lane while it is usable (today's rule), so a
  revise resumes its session (step 18) whatever the mode.
- A pinned task (`@lane`) uses its lane only.
- Manual lanes come last, as today, when no automatic lane is usable.
- Planner and reviewer chains keep their order; routing them is later.
- `config::save` writes `routing` when it is not `order`; the project
  approval summary shows it when it is not `order`.

## 3. Code

- `config.rs`: `Routing { Order, Smart, Pace }` in `[policy]`.
- `policy::select` takes the routing mode; `pick` orders the usable
  automatic lanes by the mode before taking the first, after the current
  lane. A pure function `route(mode, candidates, now)` so it is tested
  alone.
- `run/execute.rs`: passes the mode; the log's `LaneSelected` entry gains
  the mode when it is not `order`.

## 4. Tests

- `route`: `order` keeps chain order; `smart` picks the soonest reset;
  `pace` picks the most left per hour, with the one-minute floor for a
  reset in the past; unreported lanes come after reported ones and
  overage lanes after both, each in chain order; a report without a reset
  is unreported; remaining is clamped; ties and lanes on one pool keep
  chain order; live and stored reports mix.
- `select`: the current usable lane is kept in every mode even when
  another ranks higher; blocked lanes are never chosen; a lane whose mark a
  stored report cleared takes part; manual lanes come last; a pinned task
  ignores routing; the mode is in the `LaneSelected` log entry.
- Config: parses, refuses an unknown mode, saves only when not `order`;
  the approval summary.
- Run (fake runner with stored reports): `smart` sends the first attempt
  to the lane that resets soonest.

## 5. Done when

The tests pass and the owner sees `smart` choose a lane by its reset in a
real run, with the go-ahead for that live run.
