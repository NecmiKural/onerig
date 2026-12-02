# A generic `command` harness (build step 21)

Draft 2, 2026-12-02, after one independent review of draft 1. Step 21 in `docs/STATUS.md`: a lane that runs any
command line tool that reads a prompt on stdin and writes its answer to
stdout, so a CLI onerig has no adapter for (a local model runner, a
company tool, a script) can be a lane without new code.

## 1. Configuration

```toml
[lanes.local]
harness = "command"
command = ["llm", "-m", "qwen-coder"]   # program and arguments, no shell
probe = ["llm", "--version"]            # optional
quota_signs = ["rate limit", "429"]     # optional, case-insensitive
auth_signs = ["unauthorized"]           # optional
idle_timeout = "10m"                    # optional, this lane only
```

- `command` is required: a non-empty list, the first item the program. It
  is run directly, never through a shell, so no quoting or expansion
  happens; the prompt never becomes part of the command line.
- `bin` and `model` do not apply (the program is `command[0]`; a model, if
  any, is in the arguments) and are refused, as are `base_url`, `account`,
  `provider`, `effort`, `mode`, `accept_vendor_terms_risk` and the other
  harness-specific keys. `price` is allowed, since the lane reports no cost
  and the owner may know it (step 14a). `model` is not required.
- Inside onerig the lane's `bin` is `command[0]` (so the approval summary,
  the panel and the logs name the program); `config::save` never writes
  `bin` for a `command` lane. `doctor` probes it but skips the
  out-of-date check of step 30, which is for the known harnesses.
- `idle_timeout` overrides `[run] idle_timeout` for this lane: many tools
  print their whole answer at the end, and the idle limit counts the time
  since the last line of output.
- `probe` is optional: run with the probe limits; exit 0 passes and its
  first stdout line is the version. Without it, the probe passes when the
  program is found (`process::which`), with version `unknown`.
- `quota_signs` and `auth_signs` are optional lists of text; when a failed
  job's output (stdout tail and stderr tail) contains one, the failure is
  `Quota` or `Auth`, so the chain moves on as for any harness. Without
  them every failure is `Unknown` (retried once on the same lane, then
  skipped, as today). Signs are lowercased at load and must not be empty
  (an empty sign would match every failure).

## 2. The job

- The prompt goes to stdin, as it does for every adapter, with the role's
  text in front (`prepend_role`) and, when a structured answer is wanted
  (planner, reviewer), the schema instruction appended
  (`append_schema_instruction`), as for OpenCode and DeepSeek.
- `command[0]` is resolved with `process::which` against onerig's own
  `PATH` when the adapter is built (an absolute path is kept), before the
  guard puts its own folder first on the job's `PATH`; so a tool named like
  a guarded command (`git`, `rm`) still runs the tool, and its own children
  are guarded. A program that is not found fails the probe.
- Each stdout line becomes a `Text` event, so the screen shows the tool's
  output as it comes. The `Done` text keeps the last 256 KiB of stdout,
  with a line saying how much was left out before it.
- On Windows, a `.cmd` or `.bat` program runs through `cmd.exe` (Rust does
  this), and Rust refuses an argument it cannot quote safely for it; that
  is reported as a clear probe or job failure naming the argument's
  position, not a crash.
- Exit 0 ends the job as `Done` with the whole stdout as the text; with a
  schema, the JSON object is taken from it (`structured_or_done`), and no
  object is a failure. Any other exit is a failure classified by section 1.
- The worker runs in the worktree like any worker; the guard's `PATH` and
  deny rules apply to the spawn as to every harness, so the tool's own
  child processes are guarded the same way. A command tool cannot edit
  files unless it does so itself; onerig reviews the worktree as usual.
- No session (step 18 never resumes it), no usage (step 14a counts its
  jobs as unpriced unless the lane has a `price`), no quota report (14b).

## 3. Roles

`command` lanes may be workers, planners and reviewers. A planner or
reviewer must answer with the JSON the schema asks for; a tool that cannot
fails each turn, which the owner sees at once. `doctor` probes it like any
lane.

## 4. Safety

- A project's own `.onerig/config.toml` can already name any program as a
  lane's `bin`; `command` gives it no more. The approval summary shows the
  whole command line, so the owner sees exactly what would run.
- No shell: the arguments are passed as they are written.
- No secret is read or written by onerig for this lane; the tool reads its
  own environment as any harness does.

## 5. Code

- `config.rs`: `HarnessKind::Command`, `Lane.command: Vec<String>`,
  `probe`, `quota_signs`, `auth_signs`; their checks; `out_lane`; the
  summary.
- `adapter/command.rs`: the adapter (probe, spawn, parse, outcome).
- `lanes.rs` `adapter_for`; the chat panel and picker show the lane as
  `command · <program>`; the `/model` picker does not offer `command`
  (it is set in the file) and leaves such a lane as it is.

## 6. Tests

- Config: a `command` lane loads in worker, planner and reviewer chains;
  an empty `command`, `model`, `bin`, `base_url`, `account` and
  `accept_vendor_terms_risk` on it are refused; `price` and `idle_timeout`
  are allowed; signs are lowercased and an empty one refused; save and load
  keep it without writing `bin`; the summary shows the command line.
- `doctor` skips the out-of-date check for it; the panel label is
  `command · <program>`; the picker leaves the lane as it is.
- Adapter: the spawn is exactly `command` with the prompt (role text,
  schema instruction) on stdin and no shell; lines become `Text`; exit 0
  is `Done` with stdout; a schema takes the JSON object and fails without
  one; a non-zero exit is `Quota` or `Auth` by the signs, else `Unknown`;
  the probe with and without `probe`; signs match without case; the
  `Done` text is cut to its last 256 KiB with the note; `command[0]` named
  `git` resolves to the real program, not the guard; the lane's
  `idle_timeout` is used for its jobs; on Windows an argument that cannot
  be quoted for `cmd.exe` is a clear failure.
- Run (with a real tiny script as the command, under `target/` or a
  temporary folder, on Unix and Windows): a worker lane writes a file and
  the run ends `done` with the fake reviewer.
- No test reaches a network.

## 7. Done when

The tests pass and the owner runs one task on a `command` lane with a tool
of their choice, with the go-ahead for that live run.
