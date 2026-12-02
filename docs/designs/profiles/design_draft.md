# Configuration revisions and profiles (build step 22)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 6
lists what changed). Step 22 in `docs/STATUS.md`: configuration revisions
with a one-step revert, and profiles, named sets of every role's chain
switched in one move (from magpie).

## 1. Revisions

- Every time onerig writes a configuration file (the `/model` picker,
  `/profile`, and the commands below), it first keeps the file as it is
  on disk, so a hand edit made since the last save is kept too:
  `<data home>/onerig/config-history/<key>/<time>-<pid>.toml`, where
  `<key>` is a short hash of the file's canonical path, with a sidecar
  `<time>-<pid>.txt` holding the file's path and the summary of the change
  that replaced it (`worker: deepseek → opencode`, `profile cheap`). The
  list is built from the folder's files, so two onerig processes saving at
  once need no shared index and no lock; the time and process id keep
  names apart. A file that did not exist yet leaves no revision.
- The newest 20 revisions per file are kept; older ones are deleted when a
  revision is added.
- `remote.toml` (step 26) is never kept as a revision: it is not written
  through this path.
- `/config history` lists them, newest first: time, summary.
- `/config undo` restores the newest revision: its text is parsed and
  checked, then written back byte for byte (not through `to_toml`, so the
  owner's comments and layout come back), the lanes are rebuilt and every
  tab reloads. The file it replaces is kept as a revision first, so
  `/config undo` twice puts the change back: a one-step revert that can be
  reverted. With no revision it says there is nothing to undo.
- A project's own `.onerig/config.toml`: a revision is restored without a
  question only when its bytes equal the copy the owner approved (or one
  onerig wrote); otherwise the screen shows the approval summary of that
  revision and restores it only on the owner's yes, as for a new project
  file. A revision cannot slip an unapproved edit (from a `git pull`, say)
  past the approval.
- A revision that no longer loads (a lane was removed by hand, a key that
  this version refuses) is not restored; `/config undo` says why and
  leaves the file as it is.
- Busy rules are the `/model` picker's: no change while a tab works.
- Every tab reloads after a save, an undo or a profile switch, and an open
  `/model` picker in another tab is closed (it holds a copy of the old
  configuration and would write it back); that tab says why.
- The history holds configuration only, no secret: onerig's configuration
  never holds keys (tokens live in the environment, step 26; account
  logins in their own folders, step 13).

## 2. Profiles

```toml
[profiles.cheap]
planner = ["sonnet"]
reviewer = ["sonnet"]
worker = ["deepseek", "opencode"]

[profiles.best]
planner = ["opus"]
reviewer = ["opus"]
worker = ["claude-work", "claude-home"]
```

- A profile is the three chains of `[roles]`, naming lanes of `[lanes]`.
  It is checked like `[roles]` at load (every lane exists; the role rules,
  such as `pi` being worker-only, hold). `[roles]` stays the chains in use.
- `/profile` lists the profiles and marks the one equal to `[roles]`, if
  any.
- `/profile <name>` copies that profile's chains into `[roles]` and saves
  (a revision is kept, summary `profile <name>`), then every tab uses them.
- Profiles are checked before every save, not only at load: a picker change
  that would leave a profile unusable (all its workers off, a lane it names
  removed) is refused with the profile's name, so the file always loads.
- `/profile save <name>` stores the current `[roles]` as a profile
  (replacing one of that name) and saves.
- `onerig run --profile <name> "<goal>"` uses that profile's chains for
  that run only and leaves the file as it is. The run state (in
  onerig-core, `#[serde(default)]`) keeps the chains themselves and the
  profile name for display; `run::resume`, from `onerig resume` and from
  the chat's own resume alike, puts them over the configuration's
  `[roles]` after checking that each lane still exists, and refuses with
  the missing lane's name otherwise. So editing or deleting the profile
  after the run started changes nothing for that run.
- `config::save` writes `[profiles]`; the project approval summary lists
  the profile names and their chains.
- From the phone (step 26) `/profile` and `/config` are refused, as every
  configuration change is.

## 3. Code

- `onerig-core/src/config.rs`: `Config.profiles: BTreeMap<String, Roles>`,
  checked like `roles`; `to_toml` writes them; `apply_profile`.
- `onerig-core/src/config_history.rs` (new): keep a revision (copy, write
  `history.json` atomically, trim to 20), list, newest.
- `crates/onerig/src/chat/`: the save path keeps a revision before writing
  (`apply_new_config` and the screen's `save_config_on`); `/config
  history`, `/config undo`, `/profile`, `/profile <name>`, `/profile save
  <name>` in the command parser and the `/` menu.
- `crates/onerig/src/main.rs`: `--profile` for `run`.
- `onerig-core/src/store.rs` and `run.rs`: the run's own chains in the
  state; `start` and `resume` use them.

## 4. Tests

- History: a save keeps the file as it was, hand edits included; the
  newest 20 are kept; `history.json` lists them with their summaries; the
  key differs for two files.
- `/config undo` restores the newest revision through the save path and
  keeps the replaced file as a revision, so undo twice is back where it
  started; an unloadable revision is refused with its reason; busy tabs
  refuse it.
- Profiles: load and check (unknown lane, `pi` as planner refused); save
  and load keep them; `/profile <name>` switches every tab and keeps a
  revision; `/profile save <name>`; the list marks the active one; the
  approval summary lists them.
- `run --profile`: the run uses the profile's chains, the file is
  unchanged, and `resume` (from the command line and from the chat) uses
  the same chains even after the profile was edited or deleted; a lane of
  them removed since makes `resume` refuse with its name; an unknown
  profile is a usage error.
- Undo writes the revision's bytes back (comments kept); undo with no
  revision, and after a first save of a file that did not exist; a project
  revision that differs from the approved copy asks for approval; two
  processes saving at once keep both revisions; an open picker in another
  tab is closed on a reload; a save that would break a profile is refused;
  `/profile` and `/config` are refused from the phone; revisions work for a
  `--config` path; `remote.toml` gets no revision.
- No test reaches a network.

## 5. Done when

The tests pass and the owner switches profiles and undoes a `/model`
change in the chat screen.

## 6. Changes from draft 1

- A `--profile` run keeps its chains in the run state in onerig-core, so
  every resume path uses them and later edits to the profile do not.
- Undo writes the revision's bytes back, keeping comments, and asks for
  approval when a project revision differs from the approved copy.
- Revisions are files named by time and process id with sidecar summaries,
  listed from the folder: no shared index, no lock.
- Open pickers in other tabs close on reload; profiles are checked before
  every save.
