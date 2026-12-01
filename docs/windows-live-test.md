# Live test of onerig's M365 lane on Windows

A prompt for a coding agent on the owner's Windows computer. Paste
everything below the line into the agent.

---

You are on the owner's Windows computer. Goal: check that onerig
(https://github.com/NecmiKural/onerig) builds and runs natively on Windows,
and run **one** real task through its `pi` lane, which drives the pi coding
agent against m365-copilot-proxy at `http://127.0.0.1:4141/v1`. Then report
back and delete everything you created. Work in PowerShell.

## Rules

- Ask the owner before installing anything, and again right before the live
  task: it sends work to Microsoft 365 Copilot through the owner's work
  account.
- Never print, store or paste secrets, tokens, passwords, the proxy's or
  pi's credential files, or the owner's email or tenant. Do not open
  `~\.config\opencode-m365\`, `~\.pi\agent\auth.json` or any secrets file.
- Change no global configuration: not `~\.pi\agent`, not
  `%APPDATA%\onerig`, not the global git config. Everything you create goes
  under one new temporary folder.
- If a step fails, stop and report the exact command and error. Do not work
  around a safety check or a refusal.
- Commit messages, if you commit, carry no attribution lines (no
  `Co-Authored-By`, no "Generated with").

## 0. Check what is there (report each line)

```powershell
git --version
rustc --version; cargo --version   # stable 1.89 or newer, MSVC toolchain
node --version
pi --version
curl.exe -s -o NUL -w "%{http_code}`n" http://127.0.0.1:4141/v1/models
curl.exe -s http://127.0.0.1:4141/v1/models
```

- The proxy must answer 200 with a model list. A 401 means the proxy was
  started with `M365_PROXY_KEY`; onerig sends no key yet, so stop and tell
  the owner.
- Pick the model id: `gpt-5.5-think-deeper` if listed (the proxy's
  recommended tool-calling model), otherwise ask the owner.
- onerig also needs a planner and reviewer that is installed and signed in.
  Check, reading only yes/no status, never account details:
  `claude --version` and
  `(claude auth status --json | ConvertFrom-Json).loggedIn`, which prints
  only `True` or `False` (the plain command prints account details), or
  `codex --version` and `codex login status`. If none is ready, stop and
  ask the owner which to use.
- `loggedIn: True` does not prove the session still works: on 2026-12-01 it
  said `True` while Claude Code's sign-in had expired, and the planner then
  failed with "OAuth session expired". The doctor below checks versions
  only. If the planner fails to authenticate, ask the owner to sign in to
  Claude Code again and rerun.
- `pi --help` should list `--no-skills`, `--no-extensions`, `--no-mcp`,
  `--no-prompt-templates`, `--no-context-files` and `--no-approve`, which
  onerig passes; report any that are missing (a newer pi may be needed).
- If Rust is missing, tell the owner the install (`winget install
  Rustlang.Rustup`, plus Visual Studio Build Tools with the C++ workload)
  and wait for a yes.

## 1. Workspace and build

```powershell
$W = Join-Path $env:TEMP ("onerig-live-" + (Get-Date -Format yyyyMMddHHmmss))
New-Item -ItemType Directory $W | Out-Null
$env:XDG_DATA_HOME = "$W\data"     # keeps onerig's worktrees and pi home inside $W
git clone https://github.com/NecmiKural/onerig "$W\onerig"
Set-Location "$W\onerig"
git log --oneline -1
cargo build --release
cargo test --workspace
```

Report the commit and the test counts. All tests should pass.

## 2. A toy repository

```powershell
New-Item -ItemType Directory "$W\toy" | Out-Null
Set-Location "$W\toy"
git init -q
Set-Content calc.py "def add(a, b):`n    return a + b`n"
Set-Content test_calc.py "import unittest`n`nfrom calc import add`n`n`nclass AddTest(unittest.TestCase):`n    def test_adds(self):`n        self.assertEqual(add(2, 3), 5)`n`n`nif __name__ == ""__main__"":`n    unittest.main()`n"
git add .
git -c user.name=toy -c user.email=toy@example.invalid commit -q -m first
```

## 3. Configuration

Write `$W\onerig-live.toml`. With Claude Code as planner and reviewer:

```toml
[run]
max_attempts = 1

[roles]
planner = ["plan"]
reviewer = ["review"]
worker = ["m365"]

[lanes.plan]
harness = "claude"
model = "sonnet"

[lanes.review]
harness = "claude"
model = "sonnet"
effort = "low"

[lanes.m365]
harness = "pi"
model = "gpt-5.5-think-deeper"
base_url = "http://127.0.0.1:4141/v1"
accept_vendor_terms_risk = true
```

With Codex on OpenAI instead, the two lanes are `harness = "codex"`,
`provider = "openai"` and a model the owner's Codex offers. `max_attempts =
1` keeps it to a single worker task.

## 4. Doctor (no model call)

```powershell
Set-Location "$W\toy"
& "$W\onerig\target\release\onerig.exe" doctor --config "$W\onerig-live.toml"
```

Every lane should say `ok`; the pi lane shows pi's version and finds the
model. A line saying the worker guard is not installed is expected on
Windows. Report the output; stop if a lane fails.

## 5. The live task (ask the owner first)

Ask: "This sends one small task (add a subtract function to a toy Python
file) to Microsoft 365 Copilot through your work account. Go ahead?" Only on
a yes:

```powershell
$env:ONERIG_KEEP_RAW_LOGS = "1"
& "$W\onerig\target\release\onerig.exe" run --plain --config "$W\onerig-live.toml" "Add a subtract(a, b) function to calc.py and a unittest for it in test_calc.py."
```

Expected: a plan from the planner, `m365` selected, pi's tool lines, a
review, a commit, `done`. Report the whole output and the exit code.

## 6. Evidence

- The run's files are in `$W\toy\.onerig\runs\<run id>\`. With
  `ONERIG_KEEP_RAW_LOGS=1` every job left a `raw-<n>.log`; the pi job's log
  holds JSON lines with `"type":"message_start"`, `"tool_execution_end"` and
  so on.
- Make a sanitized copy of only those JSON lines, the way the existing
  `crates/onerig-core/tests/fixtures/pi/task.jsonl` is made: keep every
  event and field, but replace the system message's `content` and every
  `sections` value except `tools` and `cwd` with placeholders, the user
  message's `content` with `<the onerig task prompt>`, and thinking text
  with `<thinking>` (also inside `agent_end.messages`). Replace the worktree
  path with `/work` and the user profile path with `/home/user`. Search the
  result for the Windows user name, `@`, `tenant`, `onmicrosoft` and the
  names of the owner's own tools and skills before keeping it.
- Replace `crates/onerig-core/tests/fixtures/pi/task.jsonl` with it only if
  the new capture has at least one `tool_execution_end`; otherwise report
  that the model again answered without tools. Update the `pi/task.jsonl`
  row in `crates/onerig-core/tests/fixtures/README.md`.
- If `gh auth status` works and the owner agrees: create a branch
  `pi-live-fixture`, commit only those two files with the message
  `test: capture a live pi task through m365-copilot-proxy`, push the
  branch, and report its name. Open no pull request. Otherwise print the
  sanitized fixture in the chat for the owner to pass on.
- Compare what pi printed with section 10.2 of
  `docs/designs/chat/design_draft.md` and report every difference (event
  names, fields, stop reasons, how tool arguments look).

## 7. Clean up

Show the owner what will be deleted, then:

```powershell
Set-Location $env:TEMP
Remove-Item -Recurse -Force $W
Remove-Item Env:XDG_DATA_HOME, Env:ONERIG_KEEP_RAW_LOGS
```

Check that `%LOCALAPPDATA%\onerig` and `%APPDATA%\onerig` were not created
by this test; if one was, and it did not exist before, delete it too. Leave
the Rust toolchain, pi, the proxy and their caches alone, and mention how
much space `~\.cargo\registry` now takes.

## 8. Report

One message with: the onerig commit, the Windows build and test results,
the doctor output, the run's output and exit code, where the fixture went
(branch or chat), the differences from the design, and confirmation that
`$W` is gone.
