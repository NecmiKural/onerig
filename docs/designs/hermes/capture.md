# Capturing Hermes Agent's output on Windows

A prompt for a coding agent on the owner's Windows computer, where Hermes
Agent is installed. Paste everything below the line into the agent, or tell
it: "pull onerig's main and follow `docs/designs/hermes/capture.md`".

---

You are on the owner's Windows computer. Goal: record what Hermes Agent
(`hermes`) prints when it is driven the way onerig will drive it, so onerig's
new `hermes` harness can be built and tested on real output instead of
guesses. Context: `docs/designs/hermes/concepts_brief.md` in
https://github.com/NecmiKural/onerig. You do not build or run onerig here.
Work in PowerShell.

## Rules

- Ask the owner once before the first model call (section 3), saying how
  many calls will go out (about fifteen, all small, with section 3b) and
  to which provider and model. Ask again before pushing.
- Never print, store or paste API keys, tokens, passwords, the owner's email
  or account ids. Do not open Hermes's secrets files (for example
  `~\.hermes\.env` or any `auth` file) and do not print `hermes config`.
- Change no global configuration (not `~\.hermes`, not the global git
  config). Everything you create goes under one new folder,
  `$env:TEMP\hermes-capture`.
- Keep the bytes Hermes writes. PowerShell's own `>` re-encodes output, so
  every capture goes through `cmd /c` as shown below.
- If a step fails, record the command, output and exit code and carry on
  with the next one; a failure is useful output too. Stop only if `hermes`
  itself is missing.
- Commit messages carry no attribution lines (no `Co-Authored-By`, no
  "Generated with").

## 1. Install facts (no model call)

```powershell
$R = "$env:TEMP\hermes-capture"; $O = "$R\out"; $T = "$R\toy"
New-Item -ItemType Directory -Force $O, $T | Out-Null
hermes --version
where.exe hermes
Get-Command hermes | Format-List Source, CommandType
python --version
pip show hermes-agent 2>$null | Select-String '^(Name|Version|Location):'
uv tool list 2>$null | Select-String hermes
```

Report every line, and say what the executable is: an `.exe`, a `.cmd` or
`.bat` shim, or a Python launcher. Look at the folder it lives in to say how
it was installed (pip, uv, pipx or Hermes's own installer).

Then save the help texts; they become fixtures too:

```powershell
cmd /c "hermes --help > ""$O\help.txt"" 2>&1"
cmd /c "hermes chat --help > ""$O\help-chat.txt"" 2>&1"
cmd /c "hermes usage --help > ""$O\help-usage.txt"" 2>&1"
cmd /c "hermes model --help > ""$O\help-model.txt"" 2>&1"
```

From the help texts, answer: is there a non-interactive way to list models
(for example a `--json` listing)? Is there an approval mode narrower than
`--yolo`? Does Hermes honour a home-folder variable such as `HERMES_HOME`?
Does `hermes` with no arguments open an interactive screen?

## 2. A toy repository

```powershell
Set-Location $T
git init -q
[IO.File]::WriteAllText("$T\calc.py", "def add(a, b):`n    return a + b`n")
[IO.File]::WriteAllText("$T\notes.txt", "The secret word is heron.`n")
git add .
git -c user.name=toy -c user.email=toy@example.invalid commit -q -m first
```

`WriteAllText` writes UTF-8 without a byte-order mark; use it for every file
you create, including the prompts below.

## 3. The runs

Ask the owner first (see Rules). Use the provider and model Hermes already
has as its default unless the owner names a cheaper one; if they do, add
`-m <model>` (and `--provider <p>` if needed) to every run except 3.7.

A helper that runs one capture with raw bytes, an exit code and a time
limit:

```powershell
function Capture([string]$Name, [string]$HermesArgs, [string]$Prompt, [int]$Seconds = 600) {
  $p = "$O\$Name.prompt.txt"
  [IO.File]::WriteAllText($p, $Prompt)
  $line = "hermes $HermesArgs < ""$p"" > ""$O\$Name.jsonl"" 2> ""$O\$Name.err"""
  $proc = Start-Process cmd.exe -ArgumentList "/d /s /c ""$line""" -WorkingDirectory $T -NoNewWindow -PassThru
  $null = $proc.Handle
  if (-not $proc.WaitForExit($Seconds * 1000)) {
    taskkill /T /F /PID $proc.Id | Out-Null
    Add-Content "$O\exit-codes.txt" "$Name timed out after $Seconds s"
  } else {
    Add-Content "$O\exit-codes.txt" "$Name exit $($proc.ExitCode)"
  }
}
$S = "chat --oneshot --query-file - --format stream-json"
```

If the quoting fails on this machine, adapt it; what matters is the raw
stdout bytes, stderr apart, the exit code, and the time limit.

1. Wrong flags, no model call:
   `Capture "no-query" "chat --oneshot --format stream-json" "" 60`
   (expected: exit code 2 and a message on stderr).
2. Plain answer:
   `Capture "pong" $S "Reply with exactly the word pong."`
3. A tool read:
   `Capture "read" $S "Read notes.txt and reply with only the secret word in it."`
4. An edit with approvals off:
   `Capture "task" "$S --yolo --max-turns 20" "Add a function subtract(a, b) to calc.py that returns a - b, and a unittest for it in test_calc.py. Run the test."`
   Then record `git -C $T status --short` and `git -C $T diff --stat` into
   `$O\task.git.txt`, and reset the toy: `git -C $T checkout -- .` and
   remove only the new files you see in `git -C $T status --short`.
5. An edit with approvals on, two-minute limit:
   `Capture "no-yolo" $S "Add a function multiply(a, b) to calc.py that returns a * b." 120`
   Record whether it finished, hung (timed out) or refused, and
   `git -C $T status --short` into `$O\no-yolo.git.txt`; reset the toy as
   above.
6. Resume: take `session_id` from the last line of `$O\pong.jsonl` (or the
   `init` line, or `session_id:` in `pong.err`) and run
   `Capture "resume" "$S --resume <id>" "What word did you reply with last time? Answer with that word only."`
7. A model that does not exist:
   `Capture "bad-model" "$S -m no-such-model-xyz" "Reply with exactly the word pong." 120`
8. JSON only:
   `Capture "json" $S "Answer with only a JSON object, no prose and no code fence: {""files"": [the names of the files in this folder], ""count"": the number of files}."`
9. No configuration: only if section 1 found a home-folder variable. Set it
   to an empty folder for one run, then remove it:
   `$env:HERMES_HOME = "$R\empty-home"; New-Item -ItemType Directory -Force $env:HERMES_HOME | Out-Null; Capture "no-home" $S "Reply with exactly the word pong." 120; Remove-Item Env:HERMES_HOME`
   (use the variable's real name if it differs).
10. Usage windows, no model call:
    `cmd /c "hermes usage --json > ""$O\usage.json"" 2> ""$O\usage.err"""`, and
    the exit code.
11. A model listing, only if section 1 found a non-interactive one: save its
    output as `$O\models.txt` (or `.json`). Do not open interactive pickers.

## 3b. Extra checks from the design review

`docs/designs/hermes/design_draft.md` sections 3.10 and 8 need these too.
Same helper, same rules; reset the toy after each run as in run 4.

12. Is a gateway running? Before run 2 and again after the last run:
    `cmd /c "hermes gateway status > ""$O\gateway-before.txt"" 2>&1"` (and
    `gateway-after.txt`). Look at the files before keeping them and redact
    any address or id as in section 4.
13. Does killing the CLI stop the turn? The helper kills the process tree
    after 20 seconds:
    `Capture "kill" $S "Use your terminal tool to run this command and wait for it: python -c ""import time; [print(i, flush=True) or time.sleep(1) for i in range(90)]"" > ticks.txt" 20`
    Then read the size of `$T\ticks.txt` (or that it is missing) three
    times, ten seconds apart, into `$O\kill.sizes.txt`. A size that still
    grows means the turn outlived the process onerig would have killed.
    Then stop it with `hermes pause` only if it is still running, note
    that, run `hermes resume`, and reset the toy.
14. Does a variable set on the CLI reach the terminal tool?
    `$env:ONERIG_PROBE = "reached"; Capture "env" $S "Use your terminal tool to print the value of the environment variable ONERIG_PROBE, then reply with only that value."; Remove-Item Env:ONERIG_PROBE`
15. The terminal backend (one non-secret key, not the whole config):
    `cmd /c "hermes config get terminal.backend > ""$O\terminal-backend.txt"" 2>&1"`
16. Non-ASCII, without and with UTF-8 mode:
    `Capture "utf8-off" $S "Reply with exactly: héron ✓ 鷺"`, then
    `$env:PYTHONUTF8 = "1"; Capture "utf8-on" $S "Reply with exactly: héron ✓ 鷺"; Remove-Item Env:PYTHONUTF8`
17. The exact slice 1 command line:
    `$env:PYTHONUTF8 = "1"; Capture "slice1" "$S --ignore-rules --source tool -t terminal,file" "Read notes.txt and reply with only the secret word in it."; Remove-Item Env:PYTHONUTF8`
    Say whether stderr shows any MCP server or plugin starting.
18. Safe mode (needs the model named explicitly; use the same model):
    `Capture "safe" "$S --safe-mode -m <model>" "Reply with exactly the word pong." 120`

## 4. Look before you keep anything

For each file in `$O`, report: the exit code, the number of lines, whether
lines end with CRLF or LF, the `type` (and `subtype`) of every JSON line in
order, and anything on stderr. Show the first and last line of each
`.jsonl` whole.

Then redact, keeping everything else byte for byte:

- The toy folder's path (both the plain form and the JSON-escaped form with
  doubled backslashes) becomes `/work`; any other `C:\Users\<name>` path
  becomes `/home/user`.
- Emails, account or organisation ids, machine names and anything that looks
  like a key (`sk-…` and similar) become `<redacted>`.

```powershell
foreach ($f in Get-ChildItem $O -File) {
  $t = [IO.File]::ReadAllText($f.FullName)
  $t = $t.Replace($T.Replace('\', '\\'), '/work').Replace($T, '/work')
  $t = $t.Replace($env:USERPROFILE.Replace('\', '\\'), '/home/user').Replace($env:USERPROFILE, '/home/user')
  [IO.File]::WriteAllText($f.FullName, $t)
}
Get-ChildItem $O -File | Select-String -Pattern $env:USERNAME, $env:COMPUTERNAME, '@', 'sk-' -SimpleMatch
```

Show the owner every hit of the last command and fix each one by hand. Every
`.jsonl` line must still parse:
`Get-Content "$O\pong.jsonl" | ForEach-Object { $_ | ConvertFrom-Json | Out-Null }`
(for each file).

## 5. Commit on a branch

```powershell
Set-Location $R
git clone -q https://github.com/NecmiKural/onerig.git
Set-Location onerig
git config core.autocrlf false
git switch -c fixtures/hermes
New-Item -ItemType Directory -Force crates\onerig-core\tests\fixtures\hermes | Out-Null
Copy-Item "$O\*" crates\onerig-core\tests\fixtures\hermes\
```

`core.autocrlf false` (set only in this clone) keeps CRLF if Hermes wrote
it. Leave out the `.prompt.txt` files only if they contain something
private; otherwise keep them, they show what was asked.

Add `crates/onerig-core/tests/fixtures/hermes/README.md` in the style of
`crates/onerig-core/tests/fixtures/README.md`: the date, the Hermes version,
how it was installed, the provider and model, Windows and PowerShell
versions, the redactions you made, the line endings, and a table
`| File | Command |` with one row per file and its exit code.

Ask the owner, then:

```powershell
git add crates/onerig-core/tests/fixtures/hermes
git commit -q -m "test: record Hermes Agent's stream-json output as fixtures"
git push -u origin fixtures/hermes
```

Do not push to `main`. If the push is refused for lack of rights, stop and
tell the owner.

## 6. Clean up and report

Show the owner what will be deleted, then
`Remove-Item -Recurse -Force $env:TEMP\hermes-capture`.

One message back with: the install facts of section 1 and the answers to
its four questions, `exit-codes.txt`, what the no-yolo run did, the line
endings, anything surprising on stderr or in the JSON (fields the brief's
table does not list, missing fields, a mangled non-ASCII character), and the
pushed commit.
