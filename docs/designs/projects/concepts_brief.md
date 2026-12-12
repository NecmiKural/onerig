# Concepts brief: registered projects

Owner's ask, 2026-12-13: "I want to register my own repositories (for
example `pms_backend`) in onerig once, then start several sessions inside a
registered project, from the screen and from Telegram. Today every new
session needs to be told 'look at this folder' again."

Today one onerig screen serves one folder: the folder it was started in
(`main_repo`, shared by every tab through `TabBase`). Every tab's session
lives in `<main_repo>/.onerig/sessions/<id>/`, and its planner, lead and
workers run against that repository and its worktrees. To work in another
repository the owner quits and restarts onerig there, or opens a second
onerig, which cannot share the Telegram bot.

The owner's standing rule (step 52) applies: every setting can be changed
from the screen and from Telegram, the file is written automatically, and
hand editing stays possible.

## Agreed direction

1. **A project is a name and a folder.** `pms_backend -> /Users/.../pms_backend`.
   Nothing else in the first version (YAGNI): no per-project lanes, no
   default title, no per-project remote settings.
2. **Kept in `projects.toml` beside the global `config.toml`** (owner's
   choice, 2026-12-13), the way `remote.toml` is: global, written by onerig,
   editable by hand, never read from inside a project, never written by a
   configuration save. Reason: the screen's configuration file can be a
   project's own `.onerig/config.toml`, and `config::save` rewrites the
   whole file from the struct; the list must be the same whichever file the
   screen uses.
3. **A project tab runs with the screen's configuration** (owner's choice):
   the configuration onerig was started with, plus that session's own
   `/model` overrides (`models.toml`), as every tab does today. A project's
   own `.onerig/config.toml` is not read for its tabs in this version.
4. **A tab belongs to one folder for its life.** Its session directory, run
   directories, worktrees, memory (`.onerig/memory.md`), `/raw`, lead link,
   lanes and plain-folder lock all follow the tab's folder instead of the
   launch folder. The launch folder stays the default: tabs opened at start,
   `/new` from a launch-folder tab, a Telegram topic the owner creates, and
   `--continue` keep using it.
5. **Commands, the same on the screen and the phone** (owner's choice of
   `/project <name>`):
   - `/project` lists the projects (on the phone with one button per
     project that opens a new session there);
   - `/project <name> [<title>]` opens a new tab and session in that project;
   - `/project add <name> [<folder>]` registers a folder (default: the
     current tab's folder);
   - `/project rename <old> <new>` and `/project remove <name>`.
   `/new` opens the new session in the current tab's project, so a
   `pms_backend` tab's `/new` is another `pms_backend` session.
6. **The phone can register folders too, with checks** (owner's choice):
   the folder must be absolute (after `~` is expanded), exist and be a
   directory; the home folder and a filesystem root are refused; one name
   per folder. Removing a project never deletes a file; its open tabs keep
   working.
7. **Telegram topics keep working per session.** A topic already maps a
   session together with its folder (`TopicEntry { repo, session }`), so a
   project session's topic routes to its tab, and a topic of a closed
   session in a registered project reopens it there instead of answering
   "another folder".
8. **Every session shows its project.** The tab bar, `/sessions`,
   `/resume`, the phone's `/status`, and each house in the web village name
   the project. The launch folder shows its registered name when it is
   registered, else its folder name.
9. **An update keeps project tabs.** `/update` reopens every open tab,
   project tabs in their own folders included.

## Out of scope for this version

- A project's own `.onerig/config.toml` for its tabs (item 3).
- Per-project lanes, roles, profiles or remote settings.
- Opening an owner-created Telegram topic in a project other than the
  launch folder (it opens in the launch folder, as today).
- `onerig run` and `onerig --continue` naming a project (`onerig` started
  in the folder does that already).
