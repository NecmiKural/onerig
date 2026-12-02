# `/raw` through copass (build step 15b)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 9
lists what changed). Step 15b in `docs/STATUS.md`, split from step 15
(`design_draft.md` beside this file).

## 1. What copass already does

copass (github.com/NecmiKural/copass, read at its `main` on 2026-12-02)
builds a hand-over from the local session logs of the agent last used in a
project (Claude Code, Codex, OpenCode, pi, Antigravity and others) plus
the repository's verified state, and with `--to <agent>` starts that agent
in the project with a short prompt pointing at `.copass/latest.md`. It
already reads onerig's runs (`agents/onerig.js`: an unfinished run's goal
and current task, from `.onerig/runs/<id>/state.json` and `plan.json`).

Since step 18, worker sessions in a run's worktree are saved by their
harness, so copass finds the last worker's own session there: what it read,
ran and changed, in its own words. That is more than onerig's hand-over
holds. So the integration is the other way round from the step 15 draft:
`/raw` runs copass, not copass a command of onerig's.

## 2. The option

- `/raw --copass [<lane>]` once, or `[raw] handover = "copass"` to make it
  the default (`"onerig"`, today's behaviour, is the default).
- `onerig raw --copass [<lane>]` the same from the shell.

## 3. What runs

Attached to the terminal exactly as step 15 runs a harness (screen
suspended, Ctrl-C to the child, the run locked, the lane's environment:
account folders, gateway variables, removed variables):

```text
copass --dir <folder> --to <agent> --no-copy --exclude onerig
       [--session <id> | --from <worker's agent>] --goal "<goal>"
```

- `<folder>`: the run's worktree, else the repository or plain folder, as
  step 15.
- `<agent>`: the lane's harness in copass's names: `claude` →
  `claude-code`, `codex` → `codex`, `opencode` → `opencode`, `pi` → `pi`,
  `agy` → `antigravity`. `command` and `fake` lanes are refused as in
  step 15.
- `<goal>`: copass shows it as the user's own instruction, so it holds no
  planner-written text: `Continue task <n> of <total> of onerig run <id>;
  onerig's hand-over, written by its planner, is in <hand-over file>.`
  (or, without a run, `Continue the work in this repository.`), as one
  argument, never through a shell; the hand-over file is still written as
  in step 15. It holds no quote, `%` or line break, so it passes through
  `cmd.exe` on Windows.
- Choosing the session. copass ranks sessions run in print mode (`claude
  -p`, `codex exec`, which is how onerig runs workers) after every
  interactive one, and matches every worktree of the repository, so on its
  own it would pick an unfinished onerig run or the owner's own session in
  the main checkout. So onerig always passes `--exclude onerig`, and:
  - `--session <id>` with the last worker session of the task in progress,
    when onerig knows it and the worker ran on the same account as this
    lane (copass reads the logs from the lane's account folder, step 13).
    The run state keeps that id as `last_worker_session` (lane, account,
    id), which a pause does not clear (step 18's resumable session is
    cleared by a pause; this one is only a pointer for copass);
  - otherwise `--from <the copass name of the last worker's harness>`, or
    nothing more without a run.
- copass starts the agent its own way (`claude`, `codex`, `agy` and so on
  from `PATH`, not the lane's own program path), so the lane's `model`,
  program path and a kept step 18 session are not used; the tab says so
  when the lane sets a model or a program path. The kept session is left
  as it is.
- On Windows, copass starts the agent without a shell, which can fail for
  an agent installed as a `.cmd` shim (Codex, OpenCode, pi from npm); copass
  then exits 1 and may copy the hand-over to the clipboard despite
  `--no-copy`. onerig reports the exit code as for any raw session; the
  README says so.

## 4. When copass is missing

`copass` is found with `process::which`. When it is not there, `/raw
--copass` says `copass is not installed; npm install -g @necmikural/copass
(Node 22.5 or later)` and does nothing; with `handover = "copass"` as the
default, plain `/raw` says the same and also that `/raw` without copass is
`[raw] handover = "onerig"`.

## 5. Coming back

As step 15: the exit line, the changed files, the transcript line `raw
<lane> via copass, exit <code>`. copass's own files stay in `.copass/` of
the folder (copass gives that folder its own `.gitignore`).

## 6. Code

- `crates/onerig/src/raw.rs`: a `Handover` choice in the plan; the copass
  command line from the plan's folder, lane and goal; the agent-name map;
  the missing-copass message.
- `config.rs`: `[raw] handover`.
- `chat`: `/raw --copass`; `main.rs`: `onerig raw --copass`.

## 7. Tests

- The command line per harness (agent names), folder, `--exclude onerig`
  always, `--session` with the last worker id on the same account, `--from`
  when the account differs or no id is known, nothing more without a run;
  the goal without planner text and without quote, `%` or line break, as
  single arguments; `last_worker_session` survives a pause; an exit 1 from
  copass is reported; the lane's environment is passed; refused for
  `command` and `fake`; the missing-copass message for the option and for
  the default; the model note; the kept session untouched; config parse and
  save; the transcript line. A tiny script named `copass` on a temporary
  `PATH` stands in for copass, recording its arguments.
- No test reaches a network or needs Node.

## 8. Done when

The tests pass and the owner runs `/raw --copass` on a paused run with
copass installed, and the agent starts with copass's hand-over.

## 9. Changes from draft 1

- copass's own ranking would pick the wrong session: onerig passes
  `--exclude onerig` and `--session` or `--from`, and keeps the last
  worker's session id across pauses for it.
- The goal holds no planner text, since copass presents it as the owner's.
- Windows: a goal safe for `cmd.exe`; copass's own `.cmd` limitation
  named.
- The tab names what copass does not pass: model, program path, session.
