# `doctor` says when a harness CLI is out of date (build step 30)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 8
lists what changed). Idea from magpie (`docs/designs/inspirations/magpie.md`,
section 5): agents kept current, each CLI's version, and how to update it the
way it was installed.

## 1. Goal and decisions

`onerig doctor` already prints one line per lane with the version its probe
read. After those lines it now also says, once per harness program, whether
a newer version is out and the command that updates it the way it was
installed. It only says; it never updates a harness itself.

Decisions (taken here, for the owner to confirm):

- **The package manager asks, not onerig.** The latest version comes from
  the package manager that installed the program (`npm view`, `brew info`),
  run as a child process like every harness. onerig opens no network
  connection of its own and reads no credential itself; the package manager
  uses its own configuration (the owner's `~/.npmrc` registry and token, for
  instance), as it does when the owner runs it. The checks run from the
  home directory, so a project's own `.npmrc` cannot send them to another
  registry.
- **Only in `doctor`.** Chat, `run` and `resume` do not check, so no run
  waits on a registry. `ONERIG_NO_UPDATE_CHECK` set to a non-empty value
  (as for onerig's own update check) turns this check off too.
- **Never fails `doctor`.** An outdated or unknown harness does not change
  the exit code, which still means "every probed lane is ready".

## 2. What `doctor` prints

After the lane lines, a blank line, then one line per distinct program
(lanes grouped by their resolved binary path) whose probe succeeded:

```text
claude 2.1.330 (~/.local/bin/claude): 2.1.342 is out; it updates itself, or run `claude update`
codex 0.171.0 (/opt/homebrew/bin/codex): up to date
opencode 2.4.1 (~/.npm-global/bin/opencode): 2.5.0 is out; it updates itself, or run `npm install -g opencode-ai@latest`
pi 0.9.1 (~/.npm-global/bin/pi): could not check (npm not found)
agy 1.5.14: updates itself
```

- The path is shown with the home directory as `~`, so two programs of one
  harness can be told apart.
- A program newer than the one onerig was tried with ends its line with
  `; newer than the 0.179.0 onerig was checked with` (step 69). It points at a
  cause when a harness acts up after an update, and never makes a lane unready.
- `claude` and `opencode` update themselves; their "is out" line says so,
  since a newer version can show for a few hours before they take it, and
  Claude Code's stable channel can trail npm's `latest`.
- A lane that is off, manual or failed its probe gets no update line.
- The installed version is the first `x.y.z` in the probe's version text
  (`2.1.330 (Claude Code)`, `codex-cli 0.171.0`, `opencode 2.4.1`); with
  none, the line says `could not read the installed version`.

## 3. How it was installed

### 3.1 Finding the program

`process::resolve_program` today only searches `PATH` on Windows. A new
public `process::which(program)` searches `PATH` on every platform (with
`PATHEXT` on Windows, no extensions on Unix); `resolve_program` uses it on
Windows as today, and doctor uses it for each lane's `bin` (an absolute
`bin` is taken as it is). The result is made canonical, so a symlink such
as `~/.local/bin/claude` leads to the real file.

### 3.2 Reading the method

Package managers often install a small shim instead of a symlink (pnpm on
every platform, npm on Windows: `%APPDATA%\npm\claude.cmd`). So the method
is read from two texts: the canonical path, and, when that file is a small
text file (under 16 KiB, no NUL byte in its first KiB), its content. The
first `node_modules/<package>` (or `node_modules/@<scope>/<package>`, `/` or
`\` alike) found in either gives the npm package, read from the install
itself rather than a table. Then, in this order:

| Found | Method | Update command | Latest version from |
|---|---|---|---|
| path has `/Cellar/<formula>/` | Homebrew formula | `brew upgrade <tap>/<formula>` | `brew info --json=v2 <tap>/<formula>`, `formulae[0].versions.stable` |
| path has `/Caskroom/<cask>/` | Homebrew cask | `brew upgrade --cask <cask>` | `brew info --json=v2 --cask <cask>`, `casks[0].version` |
| `node_modules` package, `/pnpm/` in the same text | pnpm global | `pnpm add -g <package>@latest` | `npm view <package> version` |
| `node_modules` package, `/.bun/` in the same text | bun global | `bun add -g <package>@latest` | `npm view <package> version` |
| `node_modules` package | npm global | `npm install -g <package>@latest` | `npm view <package> version` |
| harness `claude`, none of the above | Claude Code's installer | `claude update` | `npm view @anthropic-ai/claude-code version` |
| harness `opencode`, path has `/.opencode/bin/` | OpenCode's installer | `opencode upgrade` | `npm view opencode-ai version` |
| anything else | unknown | none: "update it the way you installed it" | `npm view <fallback package> version` |

- A formula's tap is read from `INSTALL_RECEIPT.json` in its Cellar
  directory (`source.tap`), so a tap formula such as `sst/tap/opencode` is
  asked of its own tap; without the file, `homebrew/core` is assumed.
- The fallback packages, used only when the install names none: `claude`
  `@anthropic-ai/claude-code`, `codex` `@openai/codex`, `opencode`
  `opencode-ai`, `pi` `@mariozechner/pi-coding-agent`. `agy` has none and
  is never checked: the line says it updates itself.
- Not recognised, and said so by the "unknown" row: bun on Windows (a
  native `.exe` shim) and any other installer.
- Homebrew answers from its local tap, which can lag until `brew update`;
  the line can then say up to date when it is not. Accepted: running
  `brew update` would change the owner's machine.

## 4. Running the checks

- Each check is a `Spawn` run through `onerig_core::process` with a 10 s
  limit and the doctor's `Halt`, in the home directory. On Windows `npm`,
  `pnpm`, `bun` and `brew` are found through `process::which`, so `.cmd`
  shims run.
- Programs that share a resolved path are checked once. The checks run on
  threads, one per program, so doctor waits at most about 10 s for them.
- A check that fails, times out or prints no version gives
  `could not check (<reason>)`: `npm not found`, `npm view failed`,
  `timed out`, `no version in the answer`.
- Versions compare as three numbers (`update::parse_version`, `is_newer`);
  a pre-release or an unparsable answer gives `could not check`.

## 5. Code

- `crates/onerig-core/src/process.rs`: public `which`, used by
  `resolve_program`.
- `crates/onerig/src/harness_update.rs` (new): `InstallMethod`,
  `install_method(harness, canonical_path, shim_text)`,
  `npm_package_in(text)`, `brew_tap(receipt_json)`,
  `update_command(method)`, `latest_spawn(method)`,
  `latest_from(method, output)` (npm prints the bare version; brew is read
  as JSON), `installed_version(probe_text)` and `update_line(...)`; all
  pure. Only `inspect(bin)` (resolve, canonicalise, read a shim or receipt)
  and `check(spawn)` touch the machine.
- `doctor::report` takes a checker beside the runner (a small trait, so
  tests use a fake); `main.rs` passes the real one unless the check is off.

## 6. Tests

- `npm_package_in`: a Unix path, a scoped package, a Windows `.cmd` shim's
  `%dp0%\node_modules\@anthropic-ai\claude-code\cli.js`, a pnpm shell shim,
  and text without one.
- `install_method` for each row, on Unix and Windows paths, including
  `~/.local/bin/claude` resolved to `~/.local/share/claude/versions/2.1.330`,
  a Windows `~\.local\bin\claude.exe`, a tap formula with its receipt, and
  an unknown path.
- `update_command` and `latest_spawn` give the exact program and arguments
  of each row, with the home directory as the working directory.
- `latest_from`: npm's `2.1.342\n`; brew formula and cask JSON; empty
  output, a pre-release and bad JSON give `could not check`.
- `installed_version` on the three probe texts above and text without a
  version.
- `doctor::report` with a fake checker: an outdated, an up-to-date, an
  unknown-method and a failed-check program; claude's and opencode's "is
  out" lines say they update themselves; `agy` says it updates itself; a
  failed probe and an off lane get no update line; two lanes on one binary
  give one line; the exit code is unchanged by update lines; with the check
  off no line is printed.
- `process::which` finds a program in a temporary `PATH` and not one that
  is missing.
- No test reaches a network.

## 7. Done when

The tests pass and `onerig doctor` on the owner's computer prints a correct
line for each installed harness (the owner runs it; it makes no model call).

## 8. Changes from draft 1

- Shims: the method and the npm package are read from the shim's content as
  well as the path, so pnpm and Windows npm installs are recognised; the
  package comes from the install, the table is only a fallback.
- `process::which` added; `Lanes` resolved no path on Unix.
- The checks run from the home directory and the "no credentials" wording
  now says the package manager uses its own configuration.
- Claude Code's installer is any claude path that is not a package
  manager's, which covers Windows' `~\.local\bin\claude.exe`.
- Self-updating `claude` and `opencode` say so on an "is out" line.
- A Homebrew formula's tap is read from its install receipt.
- The checks run on threads; the off switch needs a non-empty value; the
  line shows the program's path; the probe text examples match the code.
