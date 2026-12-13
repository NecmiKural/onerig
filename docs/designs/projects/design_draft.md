# Design draft 2: registered projects (step 54)

The owner's decisions are in `concepts_brief.md` beside this file. Draft 1
was reviewed through three independent lenses (architecture, implementation
readiness, scope); section 12 lists their findings and what changed. This
draft cuts the work into five slices that each keep `cargo test --workspace`
green.

## 1. What changes, in one paragraph

Today `TabBase.main_repo` is the one folder every tab works in, and `Tab`
copies it (and `plain_folder`) at creation. After this change a tab gets
its folder when it is opened: the launch folder as today, or a registered
project's folder. Everything that already reads `tab.main_repo` (lanes,
run directories, worktrees, memory, `/raw`, the lead link, session runs)
then follows the tab's folder with no further change. The few places that
read `self.base.main_repo` for a tab's purpose move to the tab's folder.
`TabBase.main_repo` and `TabBase.plain_folder` keep their names and stay
the launch folder's. The configuration (one per screen) keeps keying its
project approval on the launch folder. A small registry file maps names to
folders, and a `/project` command family on the screen and the phone edits
it and opens tabs in it.

## 2. The registry: `projects.toml`

### 2.1 Where and what

`projects.toml` sits beside the global configuration file, found exactly as
`remote.toml` is: `main.rs` already computes
`remote::remote_path(&default_config_path()?)` (main.rs:378); the projects
path is the same parent joined with `projects.toml`
(`onerig_core::projects::path`). So `--config` or an approved project
configuration does not move it, and like `remote.toml` it needs `HOME` (the
chat screen already fails to start without it). It is never read from a
project folder and never written by `config::save`, `/config undo` or a
profile switch.

```toml
# Registered projects: name = "folder". onerig writes this file; it can be
# edited by hand.
[projects]
pms_backend = "/Users/necmikural/work/pms_backend"
site = "C:/Users/necmi/src/site"
```

A flat map, because a project is a name and a folder and nothing else
(brief item 1). A missing file, or one without `[projects]`, is an empty
registry. Any other top-level key is refused when reading (a struct with
`#[serde(deny_unknown_fields)]` and one `projects: BTreeMap<String,
PathBuf>` field, `#[serde(default)]`), so a typo in a hand edit is
reported, not ignored. A hand-written folder should be the repository's top
folder, as `/project add` stores it (2.3 step 4).

### 2.2 Names

1 to 32 characters, none of them whitespace or a control character, and
not `add`, `rename` or `remove` (those words are `/project`'s subcommands).
Lookup ignores case (both sides compared after `to_lowercase()`), and so
does the duplicate check (`PMS` and `pms` cannot both exist): a phone keyboard
capitalises the first letter of a typed word, and the owner should not get
"no project named Pms_backend". The name is kept as typed.

### 2.3 Folders

What `/project add` accepts, checked in this order:

1. A leading `~` alone or `~/` (or `~\` on Windows) is replaced by the home
   folder (`HOME`, else `USERPROFILE`). No other expansion: no variables,
   no shell.
2. The result must be absolute (`Path::is_absolute`).
3. It must exist and be a directory (`std::fs::metadata(..)?.is_dir()`,
   which follows a link to its target).
4. `Git::workspace` resolves it, exactly as the launch folder is resolved
   (`chat::ensure_session_repo` calls it): a folder inside a git
   repository becomes that repository's main checkout, a plain folder
   becomes its canonical path. The resolved folder is what is stored, so a
   tab opened from it gets the same path a launch in that folder would.
5. The resolved folder must not be the home folder or a filesystem root (a
   path with no parent); both sides are canonicalised for this comparison
   (`std::fs::canonicalize`, falling back to the path itself when that
   fails).
6. No other project may have the same resolved folder (one name per
   folder; the message names the existing project).

`add` does not run `git preflight` (a repository with no commit yet may be
registered); opening a tab in it runs `ensure_session_repo`, which does.

### 2.4 Reading and writing

Every `/project` command and every project tab opening reads the file
afresh, so a hand edit is seen without a restart; there is no cache. A
change is a fresh read, the change in memory, and one atomic write
(`onerig_core::store::write_text_atomically`, which the configuration uses
too). The file is written by `Projects::save`, sorted by name (a
`BTreeMap`), with the header comment above; hand comments are not kept
(the same rule as `config.toml`).

A file that does not parse is never overwritten: every command that would
write answers with the parse error and the file's path, listing shows the
same error, and opening a project tab fails with it. Tabs already open are
unaffected.

Two onerig screens writing at the same moment can lose one change (read,
change, write). That is accepted: one screen is the normal case, and the
loser's next `/project` shows the state.

### 2.5 The module

`crates/onerig-core/src/projects.rs`, `pub mod projects;` in `lib.rs`.
Pure data and file IO, no git. `serde`, `toml` and `thiserror` are already
dependencies of `onerig-core`.

```rust
/// `<dir of the global config>/projects.toml`, as `remote::remote_path`.
pub fn path(global_config: &Path) -> PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Projects(BTreeMap<String, PathBuf>);

impl Projects {
    pub fn load(path: &Path) -> Result<Projects, ProjectsError>; // missing file = empty
    pub fn save(&self, path: &Path) -> Result<(), ProjectsError>;
    pub fn find(&self, name: &str) -> Option<(&str, &Path)>;     // ignoring case
    pub fn name_of(&self, folder: &Path) -> Option<&str>;         // exact path equality
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Path)>;
    pub fn is_empty(&self) -> bool;
    /// 2.2 and 2.3 step 6; `resolved` has passed steps 1-5.
    pub fn add(&mut self, name: &str, resolved: PathBuf) -> Result<(), ProjectsError>;
    pub fn rename(&mut self, old: &str, new: &str) -> Result<String, ProjectsError>; // the old name as stored
    pub fn remove(&mut self, name: &str) -> Result<(String, PathBuf), ProjectsError>;
}

/// 2.3 steps 1-3.
pub fn expand_folder(raw: &str, home: Option<&Path>) -> Result<PathBuf, ProjectsError>;
/// 2.3 step 5.
pub fn refuse_home_or_root(resolved: &Path, home: Option<&Path>) -> Result<(), ProjectsError>;
/// `HOME`, else `USERPROFILE`.
pub fn env_home() -> Option<PathBuf>;
```

`ProjectsError` is a `thiserror` enum whose `Display` texts are the
owner-facing lines of section 3.3. The git step (2.3 step 4) stays in
`crates/onerig`, which calls `Git::new().workspace(..)` between
`expand_folder` and `refuse_home_or_root`.

## 3. Screen commands

### 3.1 The family

| Command | What it does |
|---|---|
| `/project` | lists the registered projects and marks the active tab's |
| `/project <name> [<title>]` | opens a new tab and session in the project and switches to it; with a title, as `/new <title>` |
| `/project add <name> [<folder>]` | registers a folder; without one, the active tab's folder (`tab.main_repo`) |
| `/project rename <old> <new>` | renames; open tabs of that folder show the new name at once |
| `/project remove <name>` | unregisters; files and open tabs are left alone |

`/new [<title>]`, `Ctrl-T` and the tab bar's `+ New` open the new session
in the active tab's folder (the launch folder or a project). A screen whose
launch-folder tabs were all closed reaches the launch folder again only if
it is registered too; the README says so.

Parsing lives in one new module, `crates/onerig/src/chat/project_cmd.rs`:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectCmd {
    List,
    Open { name: String, title: Option<String> },
    Add { name: String, folder: Option<String> },
    Rename { old: String, new: String },
    Remove { name: String },
}
/// `rest` is what follows `/project`, trimmed. Err is the usage line.
pub(crate) fn parse_project(rest: &str) -> Result<ProjectCmd, String>;
```

The first word is a subcommand when it is `add`, `rename` or `remove`
(exactly, lowercase); anything else is a project name, so a typo such as
`/project ad` answers "no project named ad". `add`'s folder is the rest of
the line after the name, trimmed, so a folder with spaces needs no quotes.
`rename` takes exactly two words, `remove` exactly one; otherwise the usage
line `usage: /project [<name> [<title>]|add <name> [<folder>]|rename <old> <new>|remove <name>]`.
Names are not checked by the parser (2.2 is checked by `Projects`).

Screen wiring (chat/state.rs, chat/mod.rs, chat/tabs.rs):

- `CommandAction::Project(ProjectCmd)`; a parse error pushes the usage line
  as a system message and yields `CommandAction::None`.
- In `dispatch_idle` (state.rs:852 area) add
  `_ if raw == "/project" || raw.starts_with("/project ") => ...`, and add
  the same to `tab_command` (state.rs:1053 area) beside `/new`, because
  registry edits and opening a tab are allowed while tabs work.
- The exhaustive matches over `CommandAction` in chat/mod.rs (around 549
  and 574) get the new arm (handled by the screen, not the tab).
- `SLASH_COMMANDS` grows from 18 to 19 with, after `/profile`:
  `name: "/project"`, `usage: "/project [<name>|add|rename|remove]"`,
  `description: "list projects, open a session in one, or edit the list"`,
  `takes_arg: false`. Slash-menu tests that count or index entries are
  updated.
- `Screen` handles `CommandAction::Project` in a new
  `chat/project_cmd.rs` `impl Screen` block (or functions taking `&mut
  Screen`), so tabs.rs does not grow.

### 3.2 Listing

```text
projects (/Users/necmikural/.config/onerig/projects.toml):
  pms_backend  /Users/necmikural/work/pms_backend   (this tab)
  site         /Users/necmikural/src/site
/project <name> opens a session there; /project add <name> [<folder>] registers one
```

The active tab's project is marked `(this tab)`; the launch folder's
project, when the launch folder is registered and is not the active tab's,
is marked `(launch folder)`. With no projects:
`no projects yet; /project add <name> [<folder>] registers one`.

### 3.3 Answers and refusals

- `added pms_backend: /Users/.../pms_backend`, plus ` (the repository of
  <typed>)` when the resolved folder differs from the expanded one.
- `renamed pms_backend to pms`;
  `removed pms (its sessions stay in <folder>/.onerig/sessions)`.
- `no project named <x>; /project lists them`.
- `<x> is already a project` / `<folder> is already registered as <name>`.
- `a project name is 1-32 characters with no spaces` /
  `<word> is a /project command and cannot be a project name`.
- `<folder> does not exist` / `<folder> is not a folder` /
  `<folder> is not an absolute path` / `<folder> is the home folder` /
  `<folder> is a filesystem root`.
- `cannot read <path>: <error>` (no write happens).
- Opening: `cannot open a tab in pms_backend: <error>` (for example the
  folder was moved, or git preflight refused it).

## 4. A tab's folder

### 4.1 `Folder` and `Tab::open_in`

```rust
/// Where a tab works (crates/onerig/src/chat/mod.rs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub repo: PathBuf,           // as ensure_session_repo resolved it
    pub plain_folder: bool,
    pub project: Option<String>, // the registered name it was opened under
}
```

- `TabBase` keeps `main_repo` and `plain_folder` (the launch folder) and
  gains `launch_project: Option<String>` (the launch folder's registered
  name, looked up once when the screen opens) and `projects_path: PathBuf`.
  `TabBase::launch_folder() -> Folder` builds the launch folder's `Folder`.
- `Tab::new(base, session, resume)` keeps its signature and calls
  `Tab::open_in(base, base.launch_folder(), session, resume)`, so the
  roughly 17 test call sites do not change. Production code that opens a
  tab in a project calls `open_in`.
- `Tab` gains `project: Option<String>` and `launch_repo: PathBuf` (=
  `base.main_repo`); its existing `main_repo` and `plain_folder` come from
  the `Folder`. `Lanes::build` in `Tab::new` (mod.rs:287, 299, 308) uses
  the folder's repo, and mod.rs:321 and 326 take the folder's values.
- A project tab's `Folder` comes from `ensure_session_repo(<registered
  folder>)` and the name it was found under.
- `/project rename` and `/project remove` update `project` on every open
  tab whose `main_repo` equals the renamed or removed folder (remove sets
  `None`, so the label falls back to the folder name). Hand edits show on
  tabs opened afterwards.
- `Tab::project_label() -> String`: `project`, else the file name of
  `main_repo` (the existing `folder_name` helper in chat/remote.rs:259
  moves to chat/mod.rs for this).

### 4.2 Production lines that change

After slice 2, `rg -n 'base\.main_repo|base\.plain_folder' crates/onerig/src`
outside `#[cfg(test)]` modules returns only the launch-folder uses listed
in 4.3. The changes:

| Code | Today | After |
|---|---|---|
| mod.rs:287, 299, 308 (`Tab::new` lanes) | `base.main_repo` | `folder.repo` |
| mod.rs:321, 326 (`Tab` fields) | `base.main_repo`, `base.plain_folder` | the `Folder`'s values |
| tabs.rs:602 `new_tab_with_title` | `SessionDir::create(base.main_repo)` | takes a `Folder` (the active tab's for `/new`, the project's for `/project <name>`) |
| tabs.rs:637 `open_session` | `SessionDir::open(base.main_repo)`, tab found by id | takes a `Folder`; a tab matches by `Tab::is(repo, id)` |
| tabs.rs:739 `/sessions` picker | `list_sessions(base.main_repo)` | the active tab's folder; the picker's title names the project |
| tabs.rs:824 `folder_in_use` | `base.plain_folder`, any other run | the tab's `plain_folder`; another tab with the same `main_repo` whose run is active |
| tabs.rs:970, 996 `/memory edit` | `base.main_repo` | the active tab's `main_repo` |

`other_run_tab` (tabs.rs:839) is used only by `folder_in_use`; it gains the
folder comparison. The other "another tab works" gates (`/raw`, `/memory
edit`, the model picker, configuration saves; tabs.rs:767, 801, 853, 966)
stay screen-wide in this version: the configuration is one file, and
relaxing `/raw` and `/memory edit` per folder is a later choice.

The phone's lines in chat/remote.rs change in slice 4 (section 5).

Already correct, because they read the tab's own fields: `RunDir` (mod.rs:381,
1014), `session_runs`, `memory::for_prompt` (mod.rs:846), `/raw`'s
`prepare_run` and its `plain_folder` (mod.rs:1160-1173), the lead link and
its `Lanes::build` (lead_mode.rs:103, 137, 155), memory_cmd.rs, the lanes
rebuilt after a `/model` save (mod.rs:669, 693, 760, 856).

### 4.3 What stays on the launch folder

The configuration is one per screen, so its project approval stays keyed on
the folder the screen was started in. These read `tab.main_repo` today and
switch to the new `tab.launch_repo`:

- config_cmd.rs:79 (`is_approved` on an unapproved local file),
  config_cmd.rs:253 (`approve`), config_cmd.rs:267 (`is_project`'s
  `local_path`);
- chat/mod.rs:661 (`project_config::approve` after a save) and
  chat/mod.rs:754 (the `local_path` comparison).

Check: `rg -n 'project_config|local_path' crates/onerig/src/chat` shows no
`main_repo` left in those calls. Without this a project tab would treat the
launch folder's `.onerig/config.toml` as a global file (no approval after a
save), or approve its bytes under the wrong folder.

Also on the launch folder: `--continue`, the screen's first tabs, and a
Telegram topic the owner creates.

### 4.4 Session identity

Session ids are unique by construction (time, pid, random suffix), but two
folders' sessions are two directories, so every lookup of an open tab by
session id also compares the folder: `Tab::is(&self, repo: &Path, id: &str)
-> bool`. Both sides come from `ensure_session_repo` (a tab's `main_repo`,
a topic entry's `repo` written from a tab's `main_repo`), so plain path
equality is enough.

### 4.5 The tab bar

A tab whose `main_repo` differs from `base.main_repo` shows
`<project_label>·<title>` in the tab bar. Launch-folder tabs look as they
do today, so nothing changes for the owner until a project tab is opened.

### 4.6 Worktrees

`worktree::worktree_path` keys runs by the repository's folder name
(`<data home>/onerig/worktrees/<name>/<run id>`). Two projects with the
same folder name share that parent, but each run's directory is its unique
run id, so paths do not collide; two onerig screens in two same-named
folders share it today already. No change.

## 5. The phone (Telegram and the web page)

### 5.1 The command

- `PHONE_COMMANDS` (remote/mod.rs:605) gets a row after `profile`:
  `name: "project"`, `usage: "/project [<name>|add|rename|remove]"`,
  `description: "list projects or open a session in one"`. The tests that
  pin positions (remote/mod.rs around 1941: `profile + 1` is now
  `/project` and `/mode` is `profile + 2`; around 1966: the length becomes
  14 and `update` is index 13) are updated.
- `RemoteCommand::Project(ProjectCmd)`. In `parse_change`
  (remote/mod.rs:762) add `"/project" => Some(parse_project_remote(rest))`,
  which calls `chat::project_cmd::parse_project` and maps an error to
  `refused()`. `parse_change` runs before the bare-command branch, so a
  bare `/project` reaches it.
- The exhaustive matches over `RemoteCommand` in chat/remote.rs (around 220
  `is_unmapped_global`, the dispatcher around 1342-1367, and the lists
  around 2224-2230) get the new variant. `List`, `Add`, `Rename` and
  `Remove` are global (answered even from a topic no tab holds, like
  `/profile`); `Open` behaves like `New`.

Behaviour:

- Bare `/project` answers with the list (3.2) and one button per project:
  an `Offer` whose lines are `/project <name>` (as `/profile`'s buttons
  carry `/profile <name>`); a tap runs that line exactly as typed.
- `/project <name> [<title>]` runs the phone's `/new [<title>]` path
  (`handle_remote_new`, remote.rs around 1345) with the project's `Folder`:
  the new tab becomes the phone's target, and in topic mode the bot makes
  the tab's topic (named after the title, else `session N`) and answers
  with its link, using the same `remote_opened` / `remote_opened_in_topics`
  answers as `/new`.
- `/project add|rename|remove` answer as on the screen, allowed while tabs
  work. Without a folder, `add` registers the folder of the tab the message
  is for (in a topic, the topic's tab; outside topics, the target tab).

### 5.2 `/new` and `/resume` on the phone

`/new [<title>]` opens the session in the folder of the tab the message is
for (in a topic, the topic's tab; outside topics, the target tab). So in a
`pms_backend` topic `/new` makes another `pms_backend` session with its own
topic.

`/resume` lists and resolves sessions of that same tab's folder
(remote.rs:1027, 1447 `resolve_session_target`, 1564
`list_recent_sessions`), and its answer's first line names the project. To
resume an older `pms_backend` session from a launch-folder tab, the owner
opens a `pms_backend` tab first (`/project pms_backend`), then `/resume`
there. Sessions without a transcript record are not listed, so that extra
empty session does not clutter later lists.

### 5.3 Topic routing

`TopicEntry { repo, session }` already stores the folder.

- `topic_route` (remote.rs:1082): an entry with an open tab
  (`Tab::is(entry.repo, entry.session)`) routes to it. Otherwise, when
  `entry.repo` is the launch folder or the folder of a project in the
  registry loaded for this message, it is `Closed`, which reopens the
  session through `ensure_session_repo(entry.repo)` with that project's
  name. Otherwise it stays `OtherFolder` with today's answer. So a topic of
  a closed session whose project was removed is answered "another folder";
  topics of open tabs keep working after a remove.
- `mapped_tab` (585), `tab_thread` (1109), `on_thread_gone`,
  `on_topic_rename_failed` and `name_made_topic` find tabs with `Tab::is`.
  `tab_thread` asks `map.thread_of(&tab.main_repo, &tab.session_id())`.
- `PendingTopic` (remote.rs:56) gains `repo: PathBuf`, set from the tab's
  `main_repo` where the pending topic is recorded (remote.rs:1553);
  `on_topic_made` (640) builds the `TopicEntry` from it and finds the tab
  with `Tab::is`, so a project session is never mapped under the launch
  folder.
- `map_topic` (around 1270) builds the entry from the tab's `main_repo`.
- `topics_in_use` (1114), when the mode was never set, counts a topic whose
  repo is the launch folder or an open tab's `main_repo`.
- `open_topic_session` (1150) opens the session in the entry's folder and
  unmaps the topic only when the session cannot be opened there.
- The topic rename for an untitled session (`folder_name`, remote.rs:1312)
  uses the tab's folder.

### 5.4 `/status`

Each tab line of the phone's `/status` names the project before the session
id (`  2. pms·<id>  idle`) when the tab's `main_repo` is not the launch
folder, as the tab bar puts it before the title; the indent and the number
stay, so the lines keep their columns.

## 6. The web village

`web::VillageTab` (remote/web.rs:352) gains `project: String`, set in
`village_tab` (chat/remote_web.rs:239) to `tab.project_label()` for every
tab, the launch folder's included. The page's text is built in
`remote/app.js` (the hamlet sign and its `aria-label` around lines
145-176, the session inspector's header, and the list view): each shows
`project` before the title. `village.js` (canvas and layout) is not
touched. A Rust test on `village_tab` pins the field; `tests/village.test.cjs`
changes only if it loads code this touches.

## 7. `/update` keeps project tabs

`ChatExit::Update.sessions` stays `Vec<String>` and `update::restart_command`
is unchanged. `request_update` (tabs.rs:1089) writes a launch-folder tab as
`<id>` (as today) and any other tab as `<id>@<main_repo>`, keeping the
target tab last. A session id never contains `@` (`new_session_id` makes
digits, `-` and hex), so the first `@` splits.

In main.rs, `opened_sessions` (437) parses each `--session` value: a plain
id opens in the launch folder as today; `<id>@<folder>` opens through
`chat::ensure_session_repo(folder)`, with the project name from
`projects.toml` (or none). A value that cannot be opened is skipped and
described in a line; if every value fails, a new launch-folder session is
opened so the screen still starts. `ChatContext.sessions` becomes
`Vec<(Folder, SessionDir)>` and `open_tabs` (mod.rs:159) calls
`Tab::open_in`; `ChatContext` gains `start_notes: Vec<String>`, pushed as
system messages on the active tab. An older onerig restarting into this one
passes plain ids, which still work.

## 8. Security

- The phone could already run work in the launch folder. Registering a
  folder from the phone (owner's choice, brief item 6) lets it run work in
  that folder too, and a repository's own agent settings (for example a
  `.claude/settings.json`, hooks or MCP servers a harness reads from its
  working folder) then run with onerig's permissions there, as they do in
  the launch folder today. The checks of 2.3 keep the phone from
  registering the home folder or a root; plain-folder runs keep their own
  refusals (`Git::shadow`: home, size, nested repository).
- A project folder's `.onerig/config.toml` is not read (brief item 3); a
  session's `models.toml` is still checked against the screen's
  configuration (`validate_session_models_with_fake`); opening runs git
  preflight and `ensure_excluded`.
- A folder is passed to git and the filesystem as a `Path`, never through a
  shell. The phone sees the registered folders in `/project`'s list, which
  is new; it already sees the launch folder's name.

## 9. Tests (each slice adds its own; test first)

- `projects.rs`: load missing, empty, valid, broken, unknown top-level key;
  save round trip and sort order; names (empty, 33 characters, a space,
  `add`, a case-only duplicate); `find` ignoring case; add a folder already
  registered; rename to an existing name and from a missing one; remove
  returns the stored name and folder; `expand_folder` with `~`, `~/x`, a
  relative path, a missing path, a file; `refuse_home_or_root` with the
  home folder, `/` and a subfolder.
- `project_cmd.rs`: one test per parse table row and per usage error.
- Screen: list with and without projects and with the launch folder
  registered; add without a folder (the tab's) and with a subfolder of a
  repository (stores the repository's top); a broken file refuses writes
  and is left unchanged; `/project <name>` opens a tab whose session
  directory is under the project's folder and whose `main_repo`, lanes and
  `/memory` use it; `/new` from that tab stays in the project; rename and
  remove update the label of open tabs; two plain-folder tabs in different
  folders can both run, two in the same folder cannot; a `/model` save on
  a project tab approves the launch folder's project configuration, not the
  project's; the tab bar label.
- Restart: `<id>@<folder>` round trip through `request_update` and
  `opened_sessions`; a missing folder is skipped with a note; all failing
  opens a new launch-folder session.
- Phone: parse rows; bare `/project` offers buttons and a tap opens the
  session; `/project <name>` in topic mode makes a topic mapped with the
  project's folder (`PendingTopic.repo`); a topic of a closed project
  session reopens it there; a topic of an unregistered folder still answers
  "another folder"; `/new` in a project topic stays in the project;
  `/resume` lists the topic tab's folder; `/status` names the project.
- Village: `project` in `village_tab` for a launch and a project tab.

## 10. Slices

Each slice: tests first, then the code; the gates in `docs/STATUS.md` (fmt,
clippy, workspace tests, crapper, dryer, mutation on the changed production
lines in a copy under `target/mut`); STATUS updated in the same commit.
Test bases (`TabBase` in mod.rs:1360 and tabs.rs:1230 fixtures) get
`projects_path: root.join("projects.toml")`, never the real file.

1. **Registry and its commands.** `projects.rs`; `project_cmd.rs` with
   `ProjectCmd` and `parse_project`; `projects_path` in `ChatContext` and
   `TabBase` (main.rs:383 and 506 build `ChatContext`, mod.rs:125 builds
   `TabBase`); `CommandAction::Project`; the screen's `/project` list, add,
   rename, remove (no tab opening yet: `Open` answers
   `opening a session in a project is not built yet` until slice 2); the
   slash-menu row. README: a "Projects" section. STATUS: step 54 row.
2. **Tabs in a project.** `Folder`, `TabBase::launch_folder`,
   `launch_project`, `Tab::open_in`, `Tab::is`, `Tab::project_label`,
   `launch_repo` and 4.3, `/project <name>`, `/new`, `Ctrl-T` and `+ New`
   in the active tab's folder, every row of 4.2, label updates on rename
   and remove, the tab bar label.
3. **Restart.** Section 7.
4. **The phone.** Section 5.
5. **The village.** Section 6.

## 11. Out of scope

- A project's own `.onerig/config.toml` for its tabs.
- `/resume` and `/sessions` across all folders at once (5.2).
- Per-folder relaxing of the screen-wide "another tab works" gates (4.2).
- A different worktree layout (4.6).

## 12. Review of draft 1 and what changed

| # | Lens | Finding | Change |
|---|---|---|---|
| 1 | scope | `/project here` was not asked for | cut; register the launch folder to reach it (3.1) |
| 2 | scope, readiness | `Place` replacing `TabBase.main_repo` would touch ~95 test lines | base fields kept; `Folder` only for opening; `Tab::new` delegates to `Tab::open_in` (4.1) |
| 3 | scope, architecture | `Screen.projects` cache could go stale | cut; the tab keeps the name it was opened under, updated on rename/remove (4.1) |
| 4 | scope | table format with future keys | flat `name = "folder"` map (2.1) |
| 5 | scope | case-insensitive names and a strict charset were extra | charset cut to "no spaces, 1-32"; case-insensitive lookup kept for phone keyboards (2.2) |
| 6 | scope | `SessionRef` type for `/update` | values stay strings; only `opened_sessions` parses `id@folder` (7) |
| 7 | scope | slice 2 overloaded; security restated other sections | five slices (10); security trimmed and made specific (8) |
| 8 | architecture | worktree parent keyed by folder name | checked: run ids keep paths apart; pre-existing; no change (4.6) |
| 9 | architecture | pending topic carried no folder | `PendingTopic.repo` (5.3) |
| 10 | architecture | topic routing tied to a cached registry | routed by the entry's folder against the registry loaded per message; remove leaves open tabs' topics working (5.3) |
| 11 | architecture | `topics_in_use` change undefined | launch folder or an open tab's folder (5.3) |
| 12 | architecture, readiness | config approval sites incomplete | exact lines and `tab.launch_repo` (4.3) |
| 13 | architecture | other "another tab works" gates | stay screen-wide, stated (4.2) |
| 14 | architecture, readiness | `folder_in_use` folder comparison unspecified | `other_run_tab` compares `main_repo` (4.2) |
| 15 | architecture | `HOME` unset | same as `remote.toml`: the screen needs it already (2.1) |
| 16 | architecture | "nothing trusted more" overstated | repository agent settings named plainly (8) |
| 17 | architecture | path equality | both sides from `ensure_session_repo`; hand edits must use the top folder (2.1, 4.4) |
| 18 | architecture | `/resume` could not reach other projects | per folder, stated with the workaround; across folders out of scope (5.2, 11) |
| 19 | readiness | phone parser location wrong | `parse_change` in remote/mod.rs calling `project_cmd::parse_project` (5.1) |
| 20 | readiness | screen wiring unspecified | `dispatch_idle`, `tab_command`, `CommandAction`, matches, `SLASH_COMMANDS` (3.1) |
| 21 | readiness | `PHONE_COMMANDS` position tests | named (5.1) |
| 22 | readiness | phone handler unspecified | global vs `New`-like, `handle_remote_new`, offers (5.1) |
| 23 | readiness | restart type changes and failures | `ChatContext.sessions`, `start_notes`, all-fail fallback (7) |
| 24 | readiness | village text lives in app.js | app.js, Rust test on `village_tab` (6) |
| 25 | readiness | test bases would write the real `projects.toml` | fixtures use a temp path (10) |
