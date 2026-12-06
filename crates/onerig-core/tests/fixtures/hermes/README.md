# Hermes Agent: captured output

Captured on 2026-12-06 on the owner's Windows computer with
`docs/designs/hermes/capture.md`, on a toy git repository (`calc.py` with
`add`, `notes.txt` holding a secret word). These replace the hand-written
`pong.jsonl` and `task.jsonl`; `error.jsonl` is still the hand-written one
(no capture stands for an HTTP 429).

Hermes Agent v0.22.5+3233.gd1a82ff (2026.9.24), a git install, run by its
bundled Python 3.14.9 as `python -m hermes_cli.main` with `HERMES_HOME` set
to the configured home, `PYTHONPATH` set to the checkout and
`PYTHONIOENCODING=utf-8`: the environment of the owner's own
`hermes-live.cmd` wrapper, but started in the toy repository (the wrapper
changes into the home folder).

Why not plain `hermes`: the `hermes.exe` on PATH (v0.22.6+589.gb200f5b, a
second checkout) is a 115 KB launcher (a `#!<python> -I` line plus a zipped
main module) that uses `%LOCALAPPDATA%\hermes` as its home,
where nothing is configured. There every query ends with an `init` line and
a `result` line with `exit_code: 1` and
`error: "credentials or agent init failed"`, and stderr says
`It looks like Hermes isn't configured yet`. onerig spawns `hermes` from PATH, so on
this computer it would get that answer.

Provider OpenCode Go (`opencode-go`), the home default model; no `-m` except
in `bad-model`. The `init` line `model` is empty, so the model name is not
in the captures.

Windows 11 Pro 10.0.26300, PowerShell 7.6.10. Each run went through
`cmd /d /s /c` with the prompt on stdin from `NAME.prompt.txt`, stdout to
`NAME.jsonl`, stderr to `NAME.err`, a time limit, and the exit code appended
to `exit-codes.txt`.

Redactions: the path of the toy repository became `/work` and every other
profile path `/home/user`, in all four spellings found: plain, JSON-escaped,
escaped twice (JSON inside a `tool_result` output string) and with forward
slashes. In `no-yolo.jsonl` the final reply streams the toy path across five
text deltas; those five deltas were rewritten by hand to `"/"`, `"w"`, `"o"`,
`"r"`, `"k &&"`, so they still join to the redacted `result.text`. No emails,
keys or machine names were found; the only at-sign characters are diff hunk
headers.

Line endings: Hermes wrote CRLF on stdout and stderr, kept byte for byte
(`core.autocrlf` false in the clone, no `.gitattributes`). The `.prompt.txt`
files are LF with no final newline; `task.git.txt` and `no-yolo.git.txt` are
LF. Empty files: `no-query.jsonl`, `no-query.prompt.txt`, `no-home.jsonl`,
`usage.err`.

The letter `S` in the table stands for
`chat --oneshot --query-file - --format stream-json`.

| File | Command | Exit |
|------|---------|------|
| `help.txt` | `hermes --help` | 0 |
| `help-chat.txt` | `hermes chat --help` | 0 |
| `help-usage.txt` | `hermes usage --help` | 0 |
| `help-model.txt` | `hermes model --help` | 0 |
| `no-query.jsonl` and `.err` | `hermes chat --oneshot --format stream-json`, no query, stderr `Error: --format stream-json requires -q/--query.` | 2 |
| `pong.jsonl` and `.err` | `hermes S`, "Reply with exactly the word pong." | 0 |
| `read.jsonl` and `.err` | `hermes S`, read `notes.txt` and reply with the secret word, one `read_file` call | 0 |
| `task.jsonl`, `.err` and `task.git.txt` | `hermes S --yolo --max-turns 20`, add `subtract` and a unittest and run it, `read_file` twice, `patch`, `write_file`, `terminal`, 22 s | 0 |
| `no-yolo.jsonl`, `.err` and `no-yolo.git.txt` | `hermes S`, add `multiply`, 120 s limit, finished in 18 s and edited `calc.py`, its `terminal` (`python3 -c`) and `execute_code` calls came back blocked | 0 |
| `resume.jsonl` and `.err` | `hermes S --resume` with the `session_id` of the pong run, "What word did you reply with last time?", answered pong | 0 |
| `bad-model.jsonl` and `.err` | `hermes S -m no-such-model-xyz`, `result.error` is the provider HTTP 400 | 1 |
| `json.jsonl` and `.err` | `hermes S`, answer with only a JSON object listing the files, used two tools, then answered | 0 |
| `no-home.jsonl` and `.err` | `hermes S` with `HERMES_HOME` set to an empty folder, stdout empty, stderr a Python traceback ending in `ModuleNotFoundError: No module named 'ruamel'` (this install finds its dependencies through its home) | 1 |
| `usage.json` and `.err` | `hermes usage --json`, provider, `windows[]` with `used_percent` and `resets_at` | 0 |
| `exit-codes.txt` | the exit code of every run above, in run order | - |

No model listing: the help texts show no non-interactive one, so capture step
11 was skipped.

Notes for the adapters:

- Every line has a timestamp (unix milliseconds). The event fields match
  `docs/designs/hermes/concepts_brief.md` section 2; no `replay_gap` appeared.
- `init` has an empty `model` and an empty `session_id` on every run; only
  `bad-model` `init` names the model given with `-m`.
- The session id arrives in `result.session_id` and on stderr. Session ids
  look like `local-` plus 64 hex digits.
- stderr of a successful run is `Session: <id>`, a blank line and
  `session_id: <id>`, CRLF.
- The text deltas do not always join to `result.text`: the joined deltas
  start with two newlines, which `result.text` drops, and in `task.jsonl`
  one newline inside the answer is missing from the deltas. `result.text`
  is the answer to keep.
- Without `--yolo` a one-shot run does not wait for approval: file tools
  run, and a command Hermes flags as dangerous (a `python -c` script,
  `execute_code`) returns a `tool_result` with status "blocked" and a
  message naming the config key `approvals.single_query_mode: approve`.
  The run still exits 0.
- A wrong model fails fast (about 1 s) with `exit_code: 1`, zero tokens and
  the provider message in both `result.text` and `result.error`.
- Missing flags give exit code 2 with one line on stderr and nothing on
  stdout.
- A broken install gives exit code 1, nothing on stdout and a Python
  traceback on stderr, so stdout can be empty on a failure.
- Non-ASCII text (an em dash in `task.jsonl` and `no-yolo.jsonl`) is
  written as raw UTF-8, not `\u` escapes, and arrived intact with
  `PYTHONIOENCODING=utf-8`.
- A one-shot call sends roughly 14 000 input tokens before the prompt
  (system prompt, skills and memory of the home); pong used 13 852 input and
  4 output tokens.
