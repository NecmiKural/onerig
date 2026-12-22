# From the chat screen to a harness's own screen, and back (build step 15)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 8
lists what changed). Step 15 in `docs/STATUS.md`: one command that opens a
harness's own interactive screen in the run's workspace, with the
hand-over already given, instead of copying it by hand; leaving it returns
to onerig.

## 1. The command

`/raw [<lane>]` in a tab:

- Without a lane: the lane of the task in progress (the run's current
  lane), else the tab's first worker lane.
- It is refused while any tab works (the same busy rule as `/model`), and
  for `fake` and `command` lanes (no interactive screen of their own).
- onerig leaves its screen and comes back, which nothing does today
  (`/update` quits instead): `TerminalGuard::suspend()` turns mouse
  reporting off, drains pending input, leaves the alternate screen and
  turns raw mode off; `resume()` does the reverse and clears ratatui's
  buffers so the whole screen is drawn again.
- The harness runs attached to the terminal in onerig's own process group
  (not through `process.rs`, whose own group would put it in the
  background and stop it on its first read). While it runs, onerig sets a
  do-nothing handler for SIGINT and SIGQUIT (not `SIG_IGN`, which the
  child would inherit), and on Windows a console control handler that
  returns true, so Ctrl-C reaches the harness and onerig keeps waiting.
  The handlers are restored when it ends.
- Background threads keep running: the daily update check, and remote
  control (step 26), whose phone commands queue meanwhile. The web page
  shows `raw <lane> in progress`; phone commands that arrived during the
  raw session are answered `not run: onerig was in a raw session` on
  return, not run.
- The run's lock (`store::Lock`, or the plain folder's lock) is held for
  the whole raw session, so another onerig cannot start or resume the run
  meanwhile.

## 2. Where and with what

- **Folder:** the run's worktree when the tab has a run (paused or
  waiting), else the repository (or the plain folder).
- **Context:** the hand-over text onerig would give the next worker
  attempt (`worker_prompt`, step 29's steps included), written to the
  run's hand-over file as today, is the first message where the harness
  takes one, and named by path otherwise:

| Harness | Command |
|---|---|
| `claude` | `claude [--model <model>] "<prompt>"`, or `claude --resume <id> "<prompt>"` when step 18 kept a session for this lane and task |
| `codex` | `codex [--model <model>] "<prompt>"`, or `codex resume <id>` with the prompt when a session was kept |
| `opencode` | `opencode --standalone --prompt "<prompt>"`, or `--session <id>` when kept; the model goes in `OPENCODE_CONFIG_CONTENT`, because only `opencode run` takes `-m` (2.6.6) |
| `pi` | `pi [--model …] "<prompt>"` with the lane's `PI_CODING_AGENT_DIR`, or `--session <id>` |
| `agy` | `agy` with no prompt; onerig prints the hand-over file's path before starting it |

  Without a run, the prompt is a short note naming the tab's session and
  the repository, and the owner types the rest.
- A long hand-over does not go on the command line: when it is over 6,000
  characters for a `.cmd`/`.bat` program on Windows (cmd.exe's limit, and
  quote characters are refused there), or over 100 KiB elsewhere (Linux
  takes at most 128 KiB per argument), the first message is instead
  `Read <hand-over file> first; it holds this task and what was done.`
- Whether `opencode --prompt` sends the message or only fills the input
  box is checked in the live run and pinned by a fixture-free note in the
  test; either way the owner sees it.
- pi gets the same flags as its jobs (`--provider`, `--session-dir` under
  the lane's home), plus `--session <id>` when a session was kept.
- A kept session (step 18) is resumed only when its account (step 13) is
  the lane's account now.
- **Environment:** the same as the lane's jobs: account folders (step 13),
  gateway variables (step 28), removed variables, pi's home. The worker
  guard is **not** applied: the owner is at the keyboard and the harness
  asks them as it normally does.
- The prompt is passed as one argument, never through a shell.

## 3. Coming back

- When the harness ends, the tab says `back from <lane> (<harness>), exit
  <code>` and, when there is a run, shows `git status --short` of the
  worktree (or the plain folder's changed files) so the owner sees what
  changed.
- The run does not continue by itself. A paused run waits for `/go` as
  today; its next attempt starts from the worktree as the owner left it
  (any changes made in the raw screen are already there, step 29 shows
  them in the hand-over). A session id is not taken from the raw screen.
- When the raw screen resumed a kept session, the owner's turns changed
  it: onerig clears the task's kept session, so the next attempt starts
  cold (step 18) and step 14a does not count the owner's turns as the next
  job's usage.
- Changed files: `git status --short` in a worktree; in a plain folder, the
  files that differ from the folder's last snapshot (step 17b's shadow
  history).
- The transcript gets `raw <lane> (<harness>), exit <code>`.

## 4. Elsewhere

- `onerig raw [<lane>]` from the command line does the same for the latest
  run of the repository (or the repository alone), without the chat
  screen.
- From the phone (step 26) `/raw` is refused: it needs the terminal.
- `copass` hand-over is not part of this step: its command must first be
  checked against the copass repository; it becomes step 15b.

## 5. Code

- `crates/onerig/src/raw.rs` (new): what to run for a lane (program,
  arguments, environment, folder), a pure function tested without a
  terminal; and the attached run.
- The adapters expose their account, gateway and home environment so
  `raw.rs` uses the same values as jobs (one function per adapter, used by
  both).
- `chat/terminal.rs`: `suspend` and `resume`.
- `chat/tabs.rs`: `/raw`, suspending and resuming the screen around the
  attached child, redraw, queued phone commands refused on return.
- `main.rs`: `onerig raw`.

## 6. Tests

- The command line per harness, with and without a model, with and without
  a kept session, with the hand-over as one argument; `agy` gets no prompt
  and the path is printed; the folder is the worktree, the repository or
  the plain folder; the environment equals the lane's job environment
  without the guard.
- Refusals: a busy tab, `fake`, `command`, from the phone, a run locked
  by another onerig.
- A long or (on Windows `.cmd`) quoted hand-over becomes the short
  "Read <file> first" message; pi's flags match its jobs; a kept session
  on another account is not resumed; the kept session is cleared after a
  raw resume.
- `suspend` and `resume` restore raw mode, the alternate screen and mouse
  state, and resume redraws everything; the signal handlers are set during
  the wait and restored after (Unix; a test sends SIGINT to onerig during
  a tiny script's wait and onerig keeps waiting).
- Phone commands queued during raw are answered, not run.
- The run is unchanged after a raw session; the transcript line; the
  status listing.
- No test starts a real harness or reaches a network; the attached run is
  tested with a tiny script.

## 7. Done when

The tests pass and the owner opens `/raw` on a paused run, works in
Claude Code, leaves it, and continues the run with `/go`.

## 8. Changes from draft 1

- Suspending and resuming the screen is new code, not the `/update` path.
- Ctrl-C and the attached child: onerig's own group, a do-nothing handler,
  a Windows console handler.
- Long or quoted hand-overs go by file path; pi gets its job flags; kept
  sessions are checked against the account and cleared after use.
- Background threads keep running; queued phone commands are refused; the
  run is locked during raw.
- copass moved to step 15b.
