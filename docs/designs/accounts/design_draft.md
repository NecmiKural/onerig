# Several accounts of one harness (build step 13)

Draft 1, 2026-12-02. Step 13 in `docs/STATUS.md`: multi-account isolation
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
- Lanes with the same harness and account share the login; lanes with
  different accounts are different quota pools (step 28's shared pools are
  only for gateway lanes and do not change).
- `config::save` writes `account`; the `/model` picker keeps a lane's
  `account` when it changes the model of a lane of the same harness (as
  `keep_gateway` keeps a gateway); the project approval summary shows it.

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
leak into a lane that names an account. A lane without an account keeps
today's environment.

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
needs a terminal. `onerig doctor` probes each account lane with its
variable, so a lane that is not signed in says "not logged in; run
`onerig login <lane>`".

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
go-ahead for that live run.
