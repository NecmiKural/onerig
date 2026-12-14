# What onerig could take from the Agentic Context Framework

Notes of 2026-12-14. The owner pointed at
`github.com/ichbinsoftware/agentic-context-framework` as another project worth
reading. The whole repository was read at `main` — all 27 files — but the 60 KB
agent specification only in parts: its front matter, the hard rules, the state
management, the retrieval discipline, the stage list and the ADC policy. Nothing
was installed and nothing was run; every claim below is read from the files, not
observed.

## 1. What it is

Not software: a methodology plus prompts. A repository of Markdown that a team
copies into its own repo, and one 60 KB agent specification per AI tool — five
copies of nearly the same file (`.claude/`, `.codex/`, `.cursor/`, `.gemini/`,
`.github/agents/acf-context-agent.md`). No build, no binary, no tests; 18 commits
and 17 stars, last commit April 2026.

Its thesis: the missing layer for AI-assisted teams is not a better model but
better *context*, treated as a versioned engineering artefact — three pillars:

| Pillar | Where | What |
|--------|-------|------|
| Agent instructions | `AGENTS.md` (≤ 250 lines, hard cap 400) | repo-specific boundaries, conventions, exact build/test commands, and a **Retrieval Discipline** |
| Architecture docs | `docs/ARCHITECTURE-OVERVIEW.md` + `docs/*.md` | a system map in 10 required sections, then one deep dive per complex area, with verbatim code quotes |
| Decision context | `docs/adc/` | **ADC** records — what changed, why, what was rejected, what it affects, how to roll it out and back — plus optional execution plans |

The work happens in seven stages run as separate model sessions: `1 Onboard` →
`1.5 Verify` → `2 Instructions` → `3 DeepDive` → `3.5 Audit` → `4 Review`, with
`5 Update` on a schedule afterwards. Four rules carry the design:

- **Verification runs in a fresh session**, because "models can't separate what
  they know from what they just wrote" — a fresh verifier catches what a
  same-session one confirms. Stage 4 is meant to be a *different model* when a
  team can afford it, and a fresh session at minimum (`LIMITATIONS.md` says a
  fresh session is enough for most teams).
- **Generation and verification use different models by default**: the runner
  scripts hard-code `GENERATE_MODEL=claude-sonnet-4-6`,
  `VERIFY_MODEL`/`REVIEW_MODEL=claude-opus-4-6`, one `claude -p` per stage,
  `--max-turns 200`, `--max-budget-usd 30.00`.
- **Progress lives in a file**: `docs/.acf-state.md` is a checklist of stages
  with the date and the model id that completed each, plus a corrections table
  of what the verifiers fixed; an interrupted session resumes from the last
  checkpoint, and Stage 3 skips the deep dives that already exist.
- **No delegation**: every claim in a generated doc is written by the main
  thread's model, never by a subagent.

Two details are better than the rest of it:

- **Provenance on every generated doc**: a footer with `Created by:
  claude-sonnet-4-6`, `Created`, `Created stage`, `Updated by`, `Updated stage`,
  and `Review status: Unreviewed | Reviewed` — which only Stage 4 may set to
  `Reviewed`. A reader can tell who wrote a paragraph, with which model, in
  which stage, and whether anyone independent ever looked at it.
- **Three claim rules** in the agent's hard rules: "only document what you can
  verify from files"; "a count without a visible list is not a valid claim —
  write `7 parameters: A, B, C, D, E, F, G`"; and never use line numbers as
  references, because they go stale after any edit — name the function.

Plus an authored-retrieval idea: the generated `AGENTS.md` carries a numbered
**Retrieval Discipline** — "read the task, read the architecture doc for that
area, then *these* repo-specific layers in this order (controllers → handlers →
models → repositories → tests, with this repo's own words)" — ending in an exit
condition: the task is not done until the affected docs are updated too. And an
**ADC retrieval policy**: agents must NOT read `docs/adc/` unless an ADC is
referenced by the task, to keep context from filling with history.

The evidence it offers is its own: 17 open-source repos in 9 languages, ACF
better on 15/17, "median 60–70% fewer tool calls to reach a correct plan"; and
462 baseline factual errors across repos reduced by 88% before Stage 4.
`LIMITATIONS.md` is unusually honest — convention inference, behavioural
inference from method names, and "true but incomplete" claims survive every
verification stage and are called model limits, not fixable by more prompt.

## 2. Mapped onto what onerig already has

ACF's pipeline is a **run**: a goal ("onboard this repo"), a list of stages in a
fixed order, a cheap model generating, another model verifying in a session the
generator cannot see, a state file that survives an interruption, and one
artefact per stage. That is onerig's own machine, arrived at from the other end.

| ACF | onerig today |
|-----|--------------|
| Stage list 1 → 1.5 → 2 → 3 → 3.5 → 4 | a plan of tasks; `plan.json` + `state.json` resume it, and `State.task_index` is exactly its checkpoint |
| `GENERATE_MODEL` vs `VERIFY_MODEL` | role chains: `planner`, `worker`, `reviewer`, each its own lane and model, with fail-over |
| Verification in a fresh session | a reviewer is a separate job with its own session; `review_other_model` can force a different model |
| `docs/.acf-state.md` checkpoints | `state.json` (`phase`, `task_index`, `attempt`, issues), `/go` resumes a paused run |
| Per-stage budget `--max-budget-usd 30` | `cost_allowance_micros`, quota probing and `policy.quota` |
| One artefact per stage | the run's commit per approved task, plus `progress.md` and the hand-over archive |
| ADC records | `docs/designs/<area>/design_draft.md` — same instinct (what, why, what was rejected, the decisions left to the owner), no status lifecycle and no `related:` links |
| `AGENTS.md` Retrieval Discipline | `AGENTS.md` has rules and gates but **no locator**: an agent working here learns where things live by searching |
| Model id + stage on every doc | the log records lane, role and attempt; the *artefacts* carry no provenance |

So ACF is not a competitor to onerig, and it is not a harness: it is a **plan
shape** that onerig could execute better than five bash scripts, because onerig
already reviews every diff and can resume.

## 3. What is genuinely missing here, worth taking

1. **An onboarding run, as a documented plan/profile.** Six tasks —
   *map the repo*, *verify the map*, *write AGENTS.md*, *deep-dive each area*,
   *audit the docs*, *review with another model* — with `worker` on a cheap lane
   and `reviewer` on a strong one. onerig has `/go`, `--profile` and the plan
   format; nobody has written that plan down. This is the cheapest real win:
   a `docs/profiles/onboard.md` (or a `plan.json` template plus a paragraph in
   the README) and a profile in the example config. No code.
2. **Provenance on the files a run writes.** `progress.md`, the hand-over and
   the exported transcript should end with who wrote them — lane, model, role,
   attempt, and whether a reviewer ever read them — mirroring ACF's footer.
   Small: one helper in `run/execute.rs` and a line in the docs.
3. **The three claim rules in onerig's own prompts.** "Only what you can point
   at", "a count needs a list", "name functions, not line numbers" belong in the
   planner's and worker's instructions (and in onerig's `AGENTS.md`), and cost
   one paragraph each. They are the difference between a plan that names files
   and a plan that sounds right.
4. **A locator in `AGENTS.md`.** A numbered "read this first, then this" path
   for the three layers that exist here (`crates/onerig-core`, `crates/onerig`,
   `crates/onerig-gateway`), ending in the exit condition that the gates and
   `docs/STATUS.md` must be updated. ACF generates this per repo; here it is
   three lines and saves every agent (and me) an exploration pass.
5. **A corrections list.** onerig logs verdicts and issues per attempt; a run
   could also keep one appended `corrections.md` naming what the reviewer
   caught and what the worker changed — ACF's corrections table, which is what
   makes the verification worth its cost visible afterwards.

## 4. What to refuse, and why

- **The 60 KB stage-running specification, in five copies.** It exists because
  each tool loads agents its own way. onerig's answer is the opposite: one
  pipeline, harness adapters, and a small hand-over per job. Copying that
  document into a repo would make the prompts the product.
- **"No delegation."** ACF needs its main-thread model to write every claim
  because it has no review step of its own beyond other model sessions. onerig's
  whole premise is cheap workers plus an independent review; adopting ACF's rule
  would delete that.
- **Documentation as the deliverable.** ACF's product is a docs tree; onerig's is
  a branch with commits. The docs are a means, and a run that produces both
  should keep the code as the artefact that is reviewed.
- **Manual Stage 5.** "Schedule it or the docs rot" is a cron job. onerig can
  run a stale-check as a task; a human calendar reminder is the weakest part of
  ACF's design.
- **The legacy `YYYY-MM-DD--slug` namespace without a status lifecycle here.**
  ADC's `status`/`related`/`superseded_by` front matter is good and could be
  added to `docs/designs/`, but the date-prefixed file names would rewrite every
  existing design note for no gain.

## 5. The owner's call

Order matters less than the first item: (1) is a document, (2) and (3) are an
afternoon inside `run/execute.rs` and the prompts, (4) is three lines in
`AGENTS.md`, (5) is a field on the run. Nothing here needs a decision about
destructive behaviour, so any order is safe; the note exists so the ideas are
not lost, not as a queue.
