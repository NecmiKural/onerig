# Onboarding a repository

A recipe, not a feature: six tasks, the lanes that suit them, and the shape a
plan should have. It comes from the Agentic Context Framework's pipeline
(`docs/designs/inspirations/agentic-context-framework.md`), which is a set of
scripts and prompts for the same job. onerig already has the machine it needs —
a plan, a worktree, a reviewer on another model, a state file that resumes — so
this is a profile and a paragraph of goal text.

## The profile

The point is not the model names; it is that **the worker is cheap and the
reviewer is another model**, because a reviewer that shares the writer's model
and session confirms what the writer just wrote.

```toml
[profiles.onboard]
planner  = ["plan"]
worker   = ["work", "work-backup"]
reviewer = ["review"]

[lanes.plan]
harness = "claude"
model = "opus"
effort = "medium"

[lanes.work]
harness = "opencode"          # cheap, and it may fall over to the next lane
model = "opencode/deepseek-v4.1-flash-free"

[lanes.work-backup]
harness = "codex"
model = "deepseek-flash"

[lanes.review]
harness = "claude"
model = "sonnet"
effort = "low"
```

## The goal

```
onerig run --profile onboard "Onboard this repository for coding agents: map
its architecture, verify the map against the source, write AGENTS.md, then one
deep-dive document per complex area, and have every document reviewed by a
model that did not write it."
```

That single line is enough for the planner, but say what you expect, so its
plan can be checked before `/go`:

| # | Task | Acceptance, in the planner's words |
|---|------|-----------------------------------|
| 1 | `docs/ARCHITECTURE-OVERVIEW.md` | every module, entry point and test suite named with its path; each claim traceable to a file; nothing invented |
| 2 | verify the map | each claim in the overview checked against the source; wrong and unsupported claims corrected or cut, and the list of what was cut kept in the commit message |
| 3 | `AGENTS.md` | under 250 lines; the build, test and lint commands exactly as they run here; where a change lives; what a task must do before it is done |
| 4 | deep dives, one file per complex area | one document per area the overview marks complex; the public surface, the data flow and the invariants, with paths and function names |
| 5 | audit the documents | every path, command and name in every document checked against the repository; the list of corrections |
| 6 | review with another model | a reviewer that did not write any of it names what is wrong, missing or misleading, and the fixes land in the same task |

Twenty tasks are the cap; six fit easily. If the repository is small, tasks 1
and 2 merge, and 4 may disappear — a plan of three tasks is a good plan.

## Rules the plan should carry

onerig's prompts already tell the planner and the reviewer to point at files and
function names rather than line numbers, and that a count needs its list
(`PLANNER_ROLE` and `REVIEWER_ROLE` in `crates/onerig-core/src/prompt.rs`).
Three more belong in the task instructions, because they are about documents:

- **Only what you can point at.** No framework, command or convention that is
  not visible in a file; mark the rest `unknown` and name the file that would
  settle it.
- **A count needs its list.** "Seven gates: fmt, clippy, tests, …, and …", not
  "several gates".
- **Never a line number.** Line numbers go stale on the first edit; a function
  or type name does not.

## Running it

- Read the plan before `/go`. A task's `acceptance` is what the reviewer will
  judge the diff against, so the criteria are worth a minute.
- Watch the meter row after each job: `ctx` says how much the worker had to read,
  and a runaway `ctx` is the sign that a task should have been split.
- A pause is normal: `/go` resumes, and an attempt that ran out of attempts can
  be rewound with `/rewind <task>` once the instructions are fixed.
- `onerig run --plain` prints one line per event if you would rather read a log
  than a screen.

## Keeping it fresh

Documents drift. The cheapest maintenance is the same run again later: task 5
compares the documents with the source as it is today, and the reviewer catches
what the audit misses. onerig's own notes on what it did are in
`docs/STATUS.md`, which is the habit this recipe is imitating.

## What it does not do

- It does not rewrite design notes you already keep: a deep dive documents what
  the code is, not what you decided it should be.
- It does not write documents without a review; every task is reviewed like a
  code change, and a task's documents arrive in one commit.
- It is not a substitute for code review: the run's own diff is reviewed, and
  so is the documentation in it.
