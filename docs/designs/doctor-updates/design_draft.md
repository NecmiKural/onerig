# `doctor` says when a harness CLI is out of date (build step 30)

Draft 1, 2026-12-02. Idea from magpie (`docs/designs/inspirations/magpie.md`,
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
  connection of its own and reads no credentials.
- **Only in `doctor`.** Chat, `run` and `resume` do not check, so no run
  waits on a registry. `ONERIG_NO_UPDATE_CHECK` (already used by onerig's
  own update check) turns this check off too.
- **Never fails `doctor`.** An outdated or unknown harness does not change
  the exit code, which still means "every probed lane is ready".

## 2. What `doctor` prints

After the lane lines, a blank line, then one line per distinct program
(lanes are grouped by their resolved binary path) whose probe succeeded:

```text
claude 2.1.330: 2.1.342 is out; update with `claude update`
codex 0.171.0: up to date
opencode 1.14.2: 1.15.0 is out; update with `npm install -g opencode-ai@latest`
pi 0.9.1: could not check (npm not found)
agy 1.5.14: updates itself
```

A lane that is off, manual or failed its probe gets no update line. The
installed version is the first `x.y.z` in the probe's version text; with
none, the line says `could not read the installed version`.

## 3. How it was installed

The binary is resolved as a lane runs it (an absolute `bin`, else the first
match on `PATH`, with Windows' `PATHEXT`), then made canonical, so a
symlink such as `~/.local/bin/claude` leads to the real file. The canonical
path decides, in this order (`/` or `\` alike):

| Path contains | Method | Update command | Latest version from |
|---|---|---|---|
| `/Cellar/<formula>/` | Homebrew formula | `brew upgrade <formula>` | `brew info --json=v2 <formula>`, `formulae[0].versions.stable` |
| `/Caskroom/<cask>/` | Homebrew cask | `brew upgrade --cask <cask>` | `brew info --json=v2 --cask <cask>`, `casks[0].version` |
| `/pnpm/` and `/node_modules/` | pnpm global | `pnpm add -g <package>@latest` | `npm view <package> version` |
| `/.bun/` and `/node_modules/` | bun global | `bun add -g <package>@latest` | `npm view <package> version` |
| `/node_modules/` | npm global | `npm install -g <package>@latest` | `npm view <package> version` |
| `/.local/share/claude/` (claude) | Claude Code's installer | `claude update` | `npm view <package> version` |
| `/.opencode/bin/` (opencode) | OpenCode's installer | `opencode upgrade` | `npm view <package> version` |
| anything else | unknown | none: "update it the way you installed it" | `npm view <package> version` |

The formula and cask names are read from the path, so no Homebrew names are
kept in onerig. The npm packages are fixed per harness:

| Harness | npm package |
|---|---|
| `claude` | `@anthropic-ai/claude-code` |
| `codex` | `@openai/codex` |
| `opencode` | `opencode-ai` |
| `pi` | `@mariozechner/pi-coding-agent` |
| `agy` | none: Antigravity updates itself; the line says so and nothing runs |

A lane with a custom `bin` whose harness has a package is checked like any
other; if its path says nothing, the method is unknown.

Homebrew answers from its local tap, which can lag until `brew update`; the
line then says up to date when it is not. That is accepted: running
`brew update` would change the owner's machine.

## 4. Running the checks

- Each check is a `Spawn` run through `onerig_core::process` with a 10 s
  limit and the doctor's `Halt`, like the update check's `cargo search`.
  On Windows `npm`, `pnpm` and `bun` are `.cmd` files and are run as such.
- Programs sharing one package (two lanes on one binary) are checked once.
  The checks run one after another; with four harnesses that is a few
  seconds, which `doctor` can afford.
- A check that fails, times out or prints no version gives
  `could not check (<reason>)`: `npm not found`, `npm view failed`,
  `timed out`, `no version in the answer`.
- Versions compare as three numbers (`update::parse_version`, `is_newer`);
  a pre-release or an unparsable answer gives `could not check`.

## 5. Code

- `crates/onerig/src/harness_update.rs` (new): `InstallMethod` and
  `install_method(harness, canonical_path)`, `npm_package(harness)`,
  `update_command(method, package)`, `latest_spawn(method, package)`,
  `latest_from(method, output)` (npm prints the bare version; brew is read
  as JSON), `installed_version(probe_text)` and `update_line(...)`. All
  pure except the resolving of the binary and the running of the spawn.
- `doctor::report` takes a checker beside the runner (a small trait, so
  tests use a fake), and `main.rs` passes the real one unless
  `ONERIG_NO_UPDATE_CHECK` is set.
- `Lanes` exposes the path it resolves for a lane's `bin`, so doctor and
  the runner agree on which program runs.

## 6. Tests

- `install_method` for each row of the table, on Unix and Windows paths,
  including a `~/.local/bin/claude` symlink resolved to
  `~/.local/share/claude/versions/2.1.330` and an unknown path.
- `update_command` and `latest_spawn` give the exact program and arguments
  of each row.
- `latest_from`: npm's `2.1.342\n`; brew formula and cask JSON (captured
  shapes as fixtures); empty output, a pre-release and bad JSON give
  `could not check`.
- `installed_version`: `2.1.330 (Claude Code)`, `codex-cli 0.171.0`,
  `opencode v1.14.2`, and text without a version.
- `doctor::report` with a fake checker: an outdated, an up-to-date, an
  unknown-method and a failed-check lane; `agy` says it updates itself; a
  failed probe and an off lane get no update line; two lanes on one binary
  give one line; the exit code is unchanged by update lines; with the
  check off no line is printed.
- No test reaches a network.

## 7. Done when

The tests pass and `onerig doctor` on the owner's computer prints a correct
line for each installed harness (the owner runs it; it makes no model call).
