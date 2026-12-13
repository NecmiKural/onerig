# Several accounts of one harness (build step 13)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 9
lists what changed). Step 13 in `docs/STATUS.md`: multi-account isolation
per provider, so several accounts of the same harness can sit in one
failover chain without signing out. The owner chose it as the next step on
2026-12-02.

## 1. Goal

Two Claude subscriptions, two OpenAI Codex sign-ins or two OpenCode logins
can be two lanes of one chain. When the first account's quota runs out,
the next lane, on the other account, takes over; nobody signs out and in.

Each lane names an account; onerig keeps that account's login in a folder
of its own and points the harness at it. onerig never reads, copies or
moves a login itself: the harness's own `login` command writes it there.

## 2. Configuration

```toml
[lanes.claude-work]
harness = "claude"
model = "opus"
account = "work"

[lanes.claude-home]
harness = "claude"
model = "opus"
account = "home"
```

- `account` is a short name: lowercase letters, digits and `-`, 1 to 32
  characters. A lane without `account` uses the harness's usual login, as
  today, so nothing changes for existing configurations.
- It applies to `claude`, `codex` with `provider = "openai"`, and
  `opencode`. Elsewhere it is refused at load: a `deepseek` Codex lane uses
  a key from the environment, a gateway lane uses the gateway, `agy` keeps
  its own Google sign-in, and `pi` already has a home per lane.
- `account` cannot go with `base_url`: a gateway lane uses the gateway's
  accounts. A separate check refuses the pair (today's per-key rule cannot
  express it).
- Lanes with the same harness and account share the login and its quota:
  when one is marked exhausted, every lane of that harness and account is
  marked with the same time, as step 28 does for lanes on one gateway.
  Lanes with different accounts are different pools.
- `config::save` writes `account`; the `/model` picker keeps a lane's
  `account` when the new lane can take one (same harness, and for Codex the
  OpenAI provider) and drops it otherwise; the project approval summary
  shows it.

## 3. Where a login lives

`<data home>/onerig/accounts/<harness>/<account>/`, created with mode 0700
on Unix. The lane's jobs, probes and login run with one variable pointing
there:

| Harness | Variable | What the harness keeps there |
|---|---|---|
| `claude` | `CLAUDE_CONFIG_DIR=<dir>` | its whole configuration and login (Claude Code's own setting for a second configuration folder) |
| `codex` (OpenAI) | `CODEX_HOME=<dir>` | `auth.json`, `config.toml`, sessions |
| `opencode` | `XDG_DATA_HOME=<dir>` | `opencode/auth.json` and its sessions; the owner's OpenCode configuration (`XDG_CONFIG_HOME`) is still read |

The variable is set with `env_set`, after the adapter's `env_remove`, so a
`CLAUDE_CONFIG_DIR` or `CODEX_HOME` in onerig's own environment does not
leak into a lane that names an account. Variables are added to `env_set`,
never replacing it (Claude's gateway variables and Codex's own
`CODEX_HOME` for DeepSeek stay as they are; Codex gets a separate
`account_home`).

Credentials in onerig's environment would override the account's login, so
an account lane also removes them:

| Harness | Removed on an account lane |
|---|---|
| `claude` | `CLAUDE_CODE_OAUTH_TOKEN` (and `ANTHROPIC_*`, as today) |
| `codex` | `CODEX_API_KEY`, `OPENAI_API_KEY` |
| `opencode` | `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` |

A lane without an account keeps today's environment.

What else moves with the variable:

- `CLAUDE_CONFIG_DIR` moves all of Claude Code's user configuration: the
  owner's settings, hooks, user `CLAUDE.md` and MCP servers are not read on
  an account lane. The account folder starts empty; the owner can add
  settings there.
- `XDG_DATA_HOME` reaches everything an OpenCode worker runs, so their data
  lands in the account folder too.
- On macOS, Claude Code keeps its login in the Keychain. Versions that name
  the Keychain entry after the configuration folder keep two accounts
  apart; older ones share one entry, so a second login would replace the
  first. The live check of section 8 confirms this on the owner's Mac
  (`security find-generic-password` shows one entry per folder); if they
  share, `claude` accounts are refused on macOS until a version that keeps
  them apart.

Step 18's worker sessions follow the account: they are saved in that
account's folder, so a resume finds them.

## 4. Logging in

`onerig login <lane>` runs the harness's own login for that lane's account,
attached to the terminal, with the variable of section 3:

| Harness | Command |
|---|---|
| `claude` | `claude auth login` |
| `codex` | `codex login` |
| `opencode` | `opencode auth login` |

It refuses a lane without `account` ("this lane uses <harness>'s usual
login; sign in with <harness> itself") and a harness that has none. It
needs a terminal. It runs the lane's `bin`, so it reads the same
configuration a run would, and a project's own configuration only after
the owner approved it, as for a run. `onerig doctor` probes each account lane with its
variable, so a lane that is not signed in says "not logged in; run
`onerig login <lane>`". OpenCode's probe passes `--standalone`, so the
variable reaches a private server instead of the background service. For
OpenCode this is weak: `opencode models` can
list free or key-based models without a login; the doctor line says the
models it found, and a missing login shows at the first job.

## 5. Safety

- The login folders are the owner's credentials. They live under onerig's
  data home with mode 0700 and are never printed, copied or sent anywhere.
- A worker runs as the owner and could read them, as it could read
  `~/.claude` or `~/.codex` today; the guard's deny rules do not change in
  this step. Section 7 lists this as known.
- A project's own `.onerig/config.toml` may name an account (it can only
  pick among the owner's own logins on this computer); the approval
  summary shows `account <name>` so the owner sees which login a project
  would use.

## 5a. Code the draft left out

- `Claude::new` and `OpenCode::new` get the data home (as `Codex::new` and
  `Pi::new` do), from `lanes.rs` and the chat path (`turn.rs`).
- Step 18's `TaskSession` also records the lane's account; a resume whose
  lane's account differs now starts cold.
- Quota marks shared by harness and account (section 2) in
  `mark_exhausted`.

## 6. Tests

- Config: `account` parses for the three harnesses; a bad name and
  `account` on `deepseek` Codex, gateway Codex, `agy` and `pi` are refused;
  save and load keep it; the picker keeps it on a model change; the
  approval summary shows it.
- Adapters: an account lane's job, probe and login spawns set exactly the
  variable of section 3 to `<data home>/onerig/accounts/<harness>/<name>`;
  a lane without an account sets none; the folder is created with mode
  0700 on Unix.
- `onerig login`: the exact command per harness; refusals for a lane
  without an account and for `agy` or `pi`; no terminal is an error.
- `doctor`: an account lane that is not signed in names `onerig login
  <lane>`.
- Run: a chain of two Claude lanes on two accounts moves to the second on
  quota (fake runner).
- The variables of the removal table are removed on account lanes and
  kept on others; `account` with `base_url` is refused; the picker drops
  `account` when the new lane cannot take it; a resume after the lane's
  account changed starts cold; two lanes on one account share an
  exhausted mark, two accounts do not.
- No test runs a real login or reaches a network.

## 7. Known and not done here

- Workers can read other accounts' login folders, as they can read the
  harnesses' usual folders today. Hiding them from workers belongs with the
  guard, as a later step.
- `agy` accounts: Antigravity keeps its sign-in in its own place; not in
  this step.

## 8. Done when

The tests pass, and the owner signs in two accounts of one harness with
`onerig login` and sees a run move from one to the other on quota, with the
go-ahead for that live run; on macOS, for Claude Code, the Keychain shows
one entry per account folder.

## 9. Changes from draft 1

- Credentials in the environment are removed on account lanes, since they
  would override the account's login.
- The macOS Keychain question is named, with its check and its fallback.
- `account` with `base_url` is refused; variables are added to `env_set`,
  never replacing it; Codex gets a separate `account_home`.
- What `CLAUDE_CONFIG_DIR` and `XDG_DATA_HOME` move besides the login.
- The picker drops `account` when the new lane cannot take it; `onerig
  login` reads only an approved project configuration.
- Step 18 resumes check the account; quota marks are shared by account.
