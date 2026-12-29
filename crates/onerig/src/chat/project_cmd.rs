//! `/project` on the screen (design docs/designs/projects/design_draft.md section 3).
use std::path::{Path, PathBuf};

use onerig_core::projects::{self, Projects};
use onerig_core::worktree::Git;

use crate::chat::Folder;
use crate::chat::tabs::Screen;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectCmd {
    List,
    Open {
        name: String,
        title: Option<String>,
    },
    Add {
        name: String,
        folder: Option<String>,
    },
    Rename {
        old: String,
        new: String,
    },
    Remove {
        name: String,
    },
}

pub(crate) const PROJECT_USAGE: &str =
    "usage: /project [<name> [<title>]|add <name> [<folder>]|rename <old> <new>|remove <name>]";

/// `rest` is what follows `/project`.
pub(crate) fn parse_project(rest: &str) -> Result<ProjectCmd, &'static str> {
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(ProjectCmd::List);
    }
    let (first, after) = crate::remote::split_head(rest);
    match first {
        "add" => parse_add(after),
        "rename" => parse_rename(after),
        "remove" => parse_remove(after),
        name => Ok(parse_open(name, after)),
    }
}

/// The `add` arm: the next word is the name, the rest of the line the folder.
fn parse_add(text: &str) -> Result<ProjectCmd, &'static str> {
    let (name, folder) = match text.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, rest.trim()),
        None if !text.is_empty() => (text, ""),
        None => return Err(PROJECT_USAGE),
    };
    Ok(ProjectCmd::Add {
        name: name.to_string(),
        folder: (!folder.is_empty()).then(|| folder.to_string()),
    })
}

fn parse_rename(after: &str) -> Result<ProjectCmd, &'static str> {
    let [old, new] = exact_words::<2>(after).ok_or(PROJECT_USAGE)?;
    Ok(ProjectCmd::Rename {
        old: old.to_string(),
        new: new.to_string(),
    })
}

fn parse_remove(after: &str) -> Result<ProjectCmd, &'static str> {
    let [name] = exact_words::<1>(after).ok_or(PROJECT_USAGE)?;
    Ok(ProjectCmd::Remove {
        name: name.to_string(),
    })
}

fn parse_open(name: &str, after: &str) -> ProjectCmd {
    ProjectCmd::Open {
        name: name.to_string(),
        title: (!after.is_empty()).then(|| after.to_string()),
    }
}

/// Exactly `N` whitespace-separated words.
fn exact_words<const N: usize>(text: &str) -> Option<[&str; N]> {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.try_into().ok()
}

impl Screen {
    pub(super) fn project_command_on(&mut self, index: usize, cmd: ProjectCmd) {
        let Some(projects) = self.load_projects(index) else {
            return;
        };
        match cmd {
            ProjectCmd::List => self.list_projects(index, &projects),
            ProjectCmd::Add { name, folder } => self.add_project(index, projects, name, folder),
            ProjectCmd::Rename { old, new } => self.rename_project(index, projects, &old, &new),
            ProjectCmd::Remove { name } => self.remove_project(index, projects, &name),
            ProjectCmd::Open { name, title } => {
                self.open_project(index, &projects, &name, title.as_deref())
            }
        }
    }

    /// `/project <name> [<title>]`: opens a tab in the registered folder.
    fn open_project(&mut self, index: usize, projects: &Projects, name: &str, title: Option<&str>) {
        let folder = match self.project_folder(projects, name) {
            Ok(folder) => folder,
            Err(err) => {
                self.say_to(index, &err);
                return;
            }
        };
        let stored = folder.project.clone().unwrap_or_else(|| name.to_string());
        if let Err(text) = self.new_tab_in(folder, title) {
            self.say_to(index, &format!("cannot open a tab in {stored}: {text}"));
        }
    }

    /// The folder a registered project opens in, with the screen's error texts
    /// (design projects 3.3); the phone's `/project <name>` uses it too.
    pub(super) fn project_folder(&self, projects: &Projects, name: &str) -> Result<Folder, String> {
        let Some((stored, folder)) = projects.find(name) else {
            let err = projects::ProjectsError::NotFound(name.to_string());
            return Err(err.to_string());
        };
        let (repo, is_git) = crate::chat::ensure_session_repo(folder)
            .map_err(|err| format!("cannot open a tab in {stored}: {err}"))?;
        Ok(Folder {
            repo,
            plain_folder: !is_git,
            project: Some(stored.to_string()),
        })
    }

    /// The registry, read afresh; a load error is said and `None`.
    fn load_projects(&mut self, index: usize) -> Option<Projects> {
        match Projects::load(&self.base.projects_path) {
            Ok(projects) => Some(projects),
            Err(err) => {
                self.say_to(index, &err.to_string());
                None
            }
        }
    }

    fn list_projects(&mut self, index: usize, projects: &Projects) {
        let text = self.projects_text(projects, index);
        self.say_to(index, &text);
    }

    /// The list `/project` shows: the screen says it and the phone sends it, so
    /// the two cannot drift (design projects 3.2).
    pub(super) fn projects_text(&self, projects: &Projects, index: usize) -> String {
        if projects.is_empty() {
            return "no projects yet; /project add <name> [<folder>] registers one".to_string();
        }
        let longest = projects
            .iter()
            .map(|(name, _)| name.chars().count())
            .max()
            .unwrap_or_default();
        let mut lines = vec![format!("projects ({}):", self.base.projects_path.display())];
        for (name, folder) in projects.iter() {
            lines.push(format!(
                "  {name:<longest$}  {}{}",
                folder.display(),
                self.mark(index, folder)
            ));
        }
        lines.push(
            "/project <name> opens a session there; /project add <name> [<folder>] registers one"
                .to_string(),
        );
        lines.join("\n")
    }

    /// How the listing marks a project that this tab or the launch folder uses.
    fn mark(&self, index: usize, folder: &Path) -> &'static str {
        if folder == self.tabs[index].main_repo.as_path() {
            " (this tab)"
        } else if folder == self.base.main_repo.as_path() {
            " (launch folder)"
        } else {
            ""
        }
    }

    fn add_project(
        &mut self,
        index: usize,
        mut projects: Projects,
        name: String,
        folder: Option<String>,
    ) {
        let (expanded, resolved) = match self.add_folder(index, folder) {
            Ok(folders) => folders,
            Err(answer) => {
                self.say_to(index, &answer);
                return;
            }
        };
        if let Err(err) = projects.add(&name, resolved.clone()) {
            self.say_to(index, &err.to_string());
            return;
        }
        let mut line = format!("added {name}: {}", resolved.display());
        if resolved != expanded {
            line.push_str(&format!(" (the repository of {})", expanded.display()));
        }
        self.save_and_say(index, &projects, line);
    }

    /// The folder `add` registers: the typed one or the tab's, then the
    /// repository's top folder, checked against home and root.
    fn add_folder(
        &self,
        index: usize,
        folder: Option<String>,
    ) -> Result<(PathBuf, PathBuf), String> {
        let home = projects::env_home();
        let expanded = match folder {
            None => self.tabs[index].main_repo.clone(),
            Some(raw) => {
                projects::expand_folder(&raw, home.as_deref()).map_err(|err| err.to_string())?
            }
        };
        let resolved = Git::new()
            .workspace(&expanded)
            .map(|(resolved, _)| resolved)
            .map_err(|err| format!("cannot read {}: {err}", expanded.display()))?;
        projects::refuse_home_or_root(&resolved, home.as_deref()).map_err(|err| err.to_string())?;
        Ok((expanded, resolved))
    }

    fn rename_project(&mut self, index: usize, mut projects: Projects, old: &str, new: &str) {
        let folder = projects.find(old).map(|(_, folder)| folder.to_path_buf());
        match projects.rename(old, new) {
            Ok(stored) => {
                if self.save_and_say(index, &projects, format!("renamed {stored} to {new}"))
                    && let Some(folder) = folder
                {
                    self.relabel_folder(&folder, Some(new.to_string()));
                }
            }
            Err(err) => self.say_to(index, &err.to_string()),
        }
    }

    fn remove_project(&mut self, index: usize, mut projects: Projects, name: &str) {
        match projects.remove(name) {
            Ok((stored, folder)) => {
                let line = format!(
                    "removed {stored} (its sessions stay in {})",
                    folder.join(".onerig").join("sessions").display()
                );
                if self.save_and_say(index, &projects, line) {
                    self.relabel_folder(&folder, None);
                }
            }
            Err(err) => self.say_to(index, &err.to_string()),
        }
    }

    /// Points the tabs of `folder` at its new project name, or at none after
    /// the project was removed (design projects 4.1).
    fn relabel_folder(&mut self, folder: &Path, project: Option<String>) {
        for tab in self.tabs.iter_mut() {
            if tab.main_repo.as_path() == folder {
                tab.project.clone_from(&project);
            }
        }
        if self.base.main_repo.as_path() == folder {
            self.base.launch_project = project;
        }
    }

    fn save_and_say(&mut self, index: usize, projects: &Projects, line: String) -> bool {
        match projects.save(&self.base.projects_path) {
            Ok(()) => {
                self.say_to(index, &line);
                true
            }
            Err(err) => {
                self.say_to(index, &err.to_string());
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Tab;
    use crate::chat::tabs::Screen;
    use crate::chat::test_support::{fixture, git_repo, type_line};
    use onerig_core::session::{SessionDir, TranscriptEntry, TranscriptRecord};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Registers a second repository as `other` and opens a tab in it.
    fn screen_in_other_project(
        case: &crate::chat::test_support::Fixture,
    ) -> (Screen, Terminal<TestBackend>, PathBuf) {
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );
        type_line(&mut screen, &mut terminal, "/project other");
        (screen, terminal, other)
    }

    fn screen_with(case: &crate::chat::test_support::Fixture, ids: &[&str]) -> Screen {
        let tabs: Vec<Tab> = ids
            .iter()
            .map(|id| {
                let session = SessionDir::create(&case.base.main_repo, id).unwrap();
                Tab::new(&case.base, session, false).unwrap()
            })
            .collect();
        Screen::new(case.base.clone(), tabs)
    }

    fn last(screen: &Screen) -> &str {
        screen.tabs[0].chat.lines.last().unwrap()
    }

    /// The lead's tools of a tab that has no live link: a fresh set a test can
    /// call directly.
    fn lead_tools() -> std::sync::Arc<onerig_core::lead::LeadTools> {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let tools = std::sync::Arc::new(onerig_core::lead::LeadTools::new(
            &dir.keep(),
            onerig_core::lead::LeadLimits {
                delegations: 1,
                token_cap: None,
                ask_seconds: 30,
                yolo: false,
            },
            0,
            tx,
        ));
        tools.begin_message(None);
        tools
    }

    fn reply_step(reply: &str) -> serde_json::Value {
        serde_json::json!({
            "lane": "plan",
            "outcome": {
                "type": "done",
                "text": reply,
                "structured": { "reply": reply, "goal": "", "tasks": [] }
            }
        })
    }

    /// An `ask_project` from the lead's tools, answered by the screen.
    fn ask_and_settle(
        screen: &mut Screen,
        project: &str,
        message: &str,
    ) -> (serde_json::Value, bool) {
        let tools = lead_tools();
        let asking = {
            let tools = std::sync::Arc::clone(&tools);
            let project = project.to_string();
            let message = message.to_string();
            std::thread::spawn(move || {
                tools
                    .call(
                        "ask_project",
                        &serde_json::json!({
                            "project": project,
                            "message": message,
                            "seconds": 30
                        }),
                    )
                    .unwrap()
            })
        };
        let ask = loop {
            if let Some(ask) = tools.take_project_ask() {
                break ask;
            }
            std::thread::yield_now();
        };
        screen.serve_project_ask_with(0, std::sync::Arc::clone(&tools), ask);
        for _ in 0..4000 {
            for tab in &mut screen.tabs {
                tab.drain_bg();
            }
            if asking.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        (asking.join().unwrap(), true)
    }

    /// A planner step proposing one task: Add a.txt.
    fn plan_step() -> serde_json::Value {
        serde_json::json!({
            "lane": "plan",
            "outcome": {
                "type": "done",
                "text": "One task.",
                "structured": {
                    "reply": "One task.",
                    "goal": "Add a file",
                    "tasks": [{ "id": "t1", "title": "Add a.txt", "instructions": "write a", "acceptance": ["exists"] }]
                }
            }
        })
    }

    #[test]
    fn a_plan_the_delegated_project_proposes_runs_without_go() {
        let mut case = fixture(vec![
            plan_step(),
            serde_json::json!({ "lane": "w1", "writes": [["a.txt", "done\n"]],
                "outcome": { "type": "done", "text": "ok", "structured": null } }),
            serde_json::json!({ "lane": "review",
                "outcome": { "type": "done", "text": "", "structured": { "verdict": "approve", "summary": "Good." } } }),
        ]);
        // Yolo is off: the delegation itself is what lets the plan run.
        case.base.config.lead.yolo = false;
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );

        let (answer, _) = ask_and_settle(&mut screen, "other", "Add a.txt to the project.");

        assert_eq!(answer["answered"], true, "{answer}");
        assert_eq!(answer["answer"], "One task.");
        for _ in 0..4000 {
            if !screen.tabs[1].works() {
                break;
            }
            for tab in &mut screen.tabs {
                tab.drain_bg();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(
            lines.contains("approved automatically (delegated by other)"),
            "{lines}"
        );
        assert!(
            lines.contains("runs automatically (delegated by other)"),
            "{lines}"
        );
        assert!(screen.tabs[1].chat.waiting_plan.is_none(), "{lines}");
        assert!(
            screen.tabs[1].transcript.iter().any(|record| matches!(
                record.entry,
                onerig_core::session::TranscriptEntry::Run { .. }
            )),
            "the run started without /go: {lines}"
        );
    }

    #[test]
    fn ask_project_reuses_an_idle_tab_already_in_that_project() {
        let case = fixture(vec![reply_step("Two items are open.")]);
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );
        type_line(&mut screen, &mut terminal, "/project other");
        assert_eq!(screen.tabs.len(), 2, "the owner's tab in the other project");
        screen.drain_all();

        let (answer, _) = ask_and_settle(&mut screen, "other", "Any news?");

        assert_eq!(answer["answered"], true, "{answer}");
        assert_eq!(answer["answer"], "Two items are open.");
        assert_eq!(screen.tabs.len(), 2, "no third tab was opened");
        assert!(
            screen.tabs[1].chat.lines.join("\n").contains("Any news?"),
            "the reused tab keeps the exchange"
        );
    }

    #[test]
    fn ask_project_refuses_when_the_projects_tab_is_busy() {
        let case = fixture(vec![reply_step("never used")]);
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );
        type_line(&mut screen, &mut terminal, "/project other");
        screen.tabs[1].chat.main_busy = Some("planner".into());

        let (answer, _) = ask_and_settle(&mut screen, "other", "Any news?");

        assert_eq!(answer["answered"], false, "{answer}");
        assert!(
            answer["error"]
                .as_str()
                .unwrap_or_default()
                .contains("is busy"),
            "{answer}"
        );
        assert_eq!(
            screen.tabs.len(),
            2,
            "nothing was opened behind the busy tab"
        );
        assert!(screen.tabs[1].reply_to.is_none());
    }

    #[test]
    fn ask_project_names_the_registered_projects_when_the_name_is_wrong() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );

        let (answer, _) = ask_and_settle(&mut screen, "nope", "hi");

        assert_eq!(answer["answered"], false, "{answer}");
        assert!(
            answer["error"]
                .as_str()
                .unwrap_or_default()
                .contains("registered: other"),
            "{answer}"
        );
    }

    #[test]
    fn ask_project_opens_the_named_project_and_returns_its_planners_answer() {
        let reply = "Three items are open in the panel.";
        let case = fixture(vec![serde_json::json!({
            "lane": "plan",
            "outcome": {
                "type": "done",
                "text": reply,
                "structured": { "reply": reply, "goal": "", "tasks": [] }
            }
        })]);
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );
        let tools = lead_tools();
        let asking = {
            let tools = std::sync::Arc::clone(&tools);
            std::thread::spawn(move || {
                tools
                    .call(
                        "ask_project",
                        &serde_json::json!({
                            "project": "other",
                            "message": "What is open in the panel?",
                            "seconds": 30
                        }),
                    )
                    .unwrap()
            })
        };
        let ask = loop {
            if let Some(ask) = tools.take_project_ask() {
                break ask;
            }
            std::thread::yield_now();
        };

        screen.serve_project_ask_with(0, std::sync::Arc::clone(&tools), ask);

        assert_eq!(screen.tabs.len(), 2, "a tab opened in the other project");
        assert!(screen.tabs[1].chat.main_busy.is_some(), "its planner works");
        for _ in 0..4000 {
            for tab in &mut screen.tabs {
                tab.drain_bg();
            }
            if asking.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let answer = asking.join().unwrap();
        assert_eq!(answer["answered"], true, "{answer}");
        assert_eq!(answer["answer"], reply);
        assert_eq!(screen.active, 0, "the owner's tab stays in front");
        let transcript = screen.tabs[1].chat.lines.join("\n");
        assert!(
            transcript.contains("owner → planner: What is open in the panel?"),
            "the other tab keeps the exchange: {transcript}"
        );
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("ask_project other"),
            "the asking tab names the project it asked"
        );
    }

    #[test]
    fn ask_project_for_an_unknown_project_answers_the_tool_with_the_refusal() {
        let case = fixture(vec![]);
        let mut screen = screen_with(&case, &["s1"]);
        let tools = lead_tools();
        let asking = {
            let tools = std::sync::Arc::clone(&tools);
            std::thread::spawn(move || {
                tools
                    .call(
                        "ask_project",
                        &serde_json::json!({ "project": "nope", "message": "hi", "seconds": 30 }),
                    )
                    .unwrap()
            })
        };
        let ask = loop {
            if let Some(ask) = tools.take_project_ask() {
                break ask;
            }
            std::thread::yield_now();
        };

        screen.serve_project_ask_with(0, std::sync::Arc::clone(&tools), ask);

        let answer = asking.join().unwrap();
        assert_eq!(answer["answered"], false, "{answer}");
        assert!(
            answer["error"]
                .as_str()
                .unwrap_or_default()
                .contains("nope"),
            "{answer}"
        );
        assert_eq!(screen.tabs.len(), 1, "no tab was opened");
    }

    #[test]
    fn an_empty_line_lists() {
        assert_eq!(parse_project(""), Ok(ProjectCmd::List));
        assert_eq!(parse_project("   "), Ok(ProjectCmd::List));
    }

    #[test]
    fn a_name_opens_and_the_rest_is_the_title() {
        assert_eq!(
            parse_project("pms"),
            Ok(ProjectCmd::Open {
                name: "pms".into(),
                title: None,
            })
        );
        assert_eq!(
            parse_project("  pms   my title  "),
            Ok(ProjectCmd::Open {
                name: "pms".into(),
                title: Some("my title".into()),
            })
        );
    }

    #[test]
    fn add_takes_a_name_and_an_optional_folder_with_spaces() {
        assert_eq!(
            parse_project("add pms"),
            Ok(ProjectCmd::Add {
                name: "pms".into(),
                folder: None,
            })
        );
        assert_eq!(
            parse_project("add pms /work/my folder  "),
            Ok(ProjectCmd::Add {
                name: "pms".into(),
                folder: Some("/work/my folder".into()),
            })
        );
        assert_eq!(parse_project("add"), Err(PROJECT_USAGE));
        assert_eq!(parse_project("add   "), Err(PROJECT_USAGE));
    }

    #[test]
    fn rename_takes_exactly_two_words() {
        assert_eq!(
            parse_project("rename pms other"),
            Ok(ProjectCmd::Rename {
                old: "pms".into(),
                new: "other".into(),
            })
        );
        assert_eq!(parse_project("rename pms"), Err(PROJECT_USAGE));
        assert_eq!(parse_project("rename a b c"), Err(PROJECT_USAGE));
        assert_eq!(parse_project("rename"), Err(PROJECT_USAGE));
    }

    #[test]
    fn remove_takes_exactly_one_word() {
        assert_eq!(
            parse_project("remove pms"),
            Ok(ProjectCmd::Remove { name: "pms".into() })
        );
        assert_eq!(parse_project("remove"), Err(PROJECT_USAGE));
        assert_eq!(parse_project("remove a b"), Err(PROJECT_USAGE));
    }

    #[test]
    fn a_subcommand_is_only_matched_exactly() {
        assert_eq!(
            parse_project("adds pms"),
            Ok(ProjectCmd::Open {
                name: "adds".into(),
                title: Some("pms".into()),
            })
        );
    }

    #[test]
    fn list_with_no_file_says_there_are_none() {
        let case = fixture(vec![]);
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        type_line(&mut screen, &mut terminal, "/project");

        assert_eq!(
            last(&screen),
            "onerig  no projects yet; /project add <name> [<folder>] registers one"
        );
    }

    #[test]
    fn add_with_no_folder_registers_the_tabs_folder_and_list_marks_it() {
        let case = fixture(vec![]);
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        type_line(&mut screen, &mut terminal, "/project add pms");

        assert_eq!(
            last(&screen),
            format!("onerig  added pms: {}", case.base.main_repo.display())
        );
        // Parsed back: toml writes a path with backslashes (Windows) as a literal string.
        let saved = Projects::load(&case.base.projects_path).unwrap();
        assert_eq!(
            saved.find("pms"),
            Some(("pms", case.base.main_repo.as_path()))
        );

        type_line(&mut screen, &mut terminal, "/project");

        assert!(
            screen.tabs[0]
                .chat
                .lines
                .iter()
                .any(|line| line.contains("pms") && line.contains("(this tab)")),
            "{:?}",
            screen.tabs[0].chat.lines
        );
    }

    #[test]
    fn add_of_a_subfolder_stores_the_repository_top() {
        let case = fixture(vec![]);
        let sub = case.base.main_repo.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add sub {}", sub.display()),
        );

        let answer = last(&screen);
        assert!(
            answer.contains(&format!("added sub: {}", case.base.main_repo.display())),
            "{answer}"
        );
        assert!(answer.contains("(the repository of"), "{answer}");
        // Parsed back: toml writes a path with backslashes (Windows) as a literal string.
        let saved = Projects::load(&case.base.projects_path).unwrap();
        assert_eq!(
            saved.find("sub"),
            Some(("sub", case.base.main_repo.as_path()))
        );
    }

    #[test]
    fn add_of_a_file_is_refused_and_writes_nothing() {
        let case = fixture(vec![]);
        let file = case.base.main_repo.join("file.txt");
        std::fs::write(&file, "x").unwrap();
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add x {}", file.display()),
        );

        assert_eq!(
            last(&screen),
            format!("onerig  {} is not a folder", file.display())
        );
        assert!(!case.base.projects_path.exists());
    }

    #[test]
    fn rename_and_remove_update_the_file_and_answer() {
        let case = fixture(vec![]);
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(&mut screen, &mut terminal, "/project add pms");

        type_line(&mut screen, &mut terminal, "/project rename pms other");

        assert_eq!(last(&screen), "onerig  renamed pms to other");
        let text = std::fs::read_to_string(&case.base.projects_path).unwrap();
        assert!(text.contains("other = "), "{text}");
        assert!(!text.contains("pms = "), "{text}");

        type_line(&mut screen, &mut terminal, "/project remove other");

        assert_eq!(
            last(&screen),
            format!(
                "onerig  removed other (its sessions stay in {})",
                case.base
                    .main_repo
                    .join(".onerig")
                    .join("sessions")
                    .display()
            )
        );
        let text = std::fs::read_to_string(&case.base.projects_path).unwrap();
        assert!(!text.contains("other"), "{text}");
    }

    #[test]
    fn a_broken_file_is_reported_and_left_unchanged() {
        let case = fixture(vec![]);
        std::fs::write(&case.base.projects_path, "[projects").unwrap();
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        type_line(&mut screen, &mut terminal, "/project add y");

        let answer = format!(
            "onerig  cannot read {}: ",
            case.base.projects_path.display()
        );
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .iter()
                .any(|line| line.starts_with(&answer)),
            "{:?}",
            screen.tabs[0].chat.lines
        );
        assert_eq!(
            std::fs::read_to_string(&case.base.projects_path).unwrap(),
            "[projects"
        );
    }

    #[test]
    fn a_project_opens_a_tab_in_its_folder() {
        let case = fixture(vec![]);
        let (screen, _terminal, other) = screen_in_other_project(&case);

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 1);
        let tab = &screen.tabs[1];
        assert_eq!(tab.main_repo, other);
        assert_eq!(tab.project.as_deref(), Some("other"));
        assert!(!tab.plain_folder);
        assert_eq!(
            tab.session.path().parent().unwrap(),
            other.join(".onerig").join("sessions")
        );
    }

    #[test]
    fn a_plain_folder_opens_as_a_plain_folder() {
        let case = fixture(vec![]);
        let plain_tmp = tempfile::tempdir().unwrap();
        let plain = onerig_core::worktree::canonical(plain_tmp.path()).unwrap();
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add plain {}", plain.display()),
        );

        type_line(&mut screen, &mut terminal, "/project plain");

        assert_eq!(screen.tabs.len(), 2);
        let tab = &screen.tabs[1];
        assert_eq!(tab.main_repo, plain);
        assert!(tab.plain_folder);
    }

    #[test]
    fn new_in_a_project_tab_opens_in_the_projects_folder() {
        let case = fixture(vec![]);
        let (mut screen, mut terminal, other) = screen_in_other_project(&case);

        type_line(&mut screen, &mut terminal, "/new");

        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.active, 2);
        assert_eq!(screen.tabs[2].main_repo, other);
    }

    #[test]
    fn opening_with_a_title_titles_the_new_tab() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );

        type_line(&mut screen, &mut terminal, "/project other fix login");

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].title(), "fix login");
    }

    #[test]
    fn an_unknown_project_is_named() {
        let case = fixture(vec![]);
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        type_line(&mut screen, &mut terminal, "/project nope");

        assert_eq!(
            last(&screen),
            "onerig  no project named nope; /project lists them"
        );
    }

    #[test]
    fn a_registered_folder_that_is_gone_cannot_open() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );
        std::fs::remove_dir_all(&other).unwrap();

        type_line(&mut screen, &mut terminal, "/project other");

        assert!(
            last(&screen).starts_with("onerig  cannot open a tab in other: "),
            "{:?}",
            last(&screen)
        );
        assert_eq!(screen.tabs.len(), 1);
    }

    #[test]
    fn renaming_and_removing_the_launch_folders_project_updates_the_base() {
        let case = fixture(vec![]);
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(&mut screen, &mut terminal, "/project add here");

        type_line(&mut screen, &mut terminal, "/project rename here renamed");

        assert_eq!(screen.base.launch_project.as_deref(), Some("renamed"));

        let other = git_repo(case._tmp.path(), "other");
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );
        type_line(
            &mut screen,
            &mut terminal,
            "/project rename other elsewhere",
        );

        assert_eq!(
            screen.base.launch_project.as_deref(),
            Some("renamed"),
            "renaming another project leaves the launch folder's name"
        );

        type_line(&mut screen, &mut terminal, "/project remove renamed");

        assert_eq!(screen.base.launch_project, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_save_leaves_the_open_tabs_project_name() {
        use std::os::unix::fs::PermissionsExt;

        let case = fixture(vec![]);
        let (mut screen, mut terminal, _other) = screen_in_other_project(&case);
        let dir = case.base.projects_path.parent().unwrap().to_path_buf();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        type_line(&mut screen, &mut terminal, "/project rename other renamed");

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        let answer = screen.tabs[1].chat.lines.last().unwrap();
        assert!(
            answer.starts_with("onerig  cannot write "),
            "the save error is said: {answer}"
        );
        assert_eq!(screen.tabs[1].project.as_deref(), Some("other"));
    }

    #[test]
    fn rename_and_remove_follow_open_tabs() {
        let case = fixture(vec![]);
        let (mut screen, mut terminal, other) = screen_in_other_project(&case);

        type_line(&mut screen, &mut terminal, "/project rename other renamed");

        assert_eq!(screen.tabs[1].project.as_deref(), Some("renamed"));
        assert_eq!(screen.tabs[1].project_label(), "renamed");

        type_line(&mut screen, &mut terminal, "/project remove renamed");

        assert_eq!(screen.tabs[1].project, None);
        assert_eq!(screen.tabs[1].project_label(), "other");
        assert_eq!(
            screen.tabs[1].main_repo, other,
            "the tab keeps working in the folder"
        );
    }

    #[test]
    fn sessions_in_a_project_tab_list_and_open_that_folder() {
        let case = fixture(vec![]);
        let (mut screen, mut terminal, other) = screen_in_other_project(&case);
        let older = SessionDir::create(&other, "20260101-000000-aaaa").unwrap();
        older
            .append(&TranscriptRecord {
                ts: 1,
                entry: TranscriptEntry::Owner {
                    text: "older work".into(),
                    btw: false,
                    remote: false,
                },
            })
            .unwrap();
        drop(older);

        type_line(&mut screen, &mut terminal, "/sessions");

        let title = screen.sessions.as_ref().unwrap().view().title;
        assert!(title.contains("other"), "{title}");
        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();

        assert_eq!(screen.tabs.len(), 3);
        let opened = screen.tabs.last().unwrap();
        assert_eq!(opened.main_repo, other);
        assert_eq!(opened.session_id(), "20260101-000000-aaaa");
    }

    #[test]
    fn the_list_marks_only_the_tabs_folder() {
        let case = fixture(vec![]);
        let other = tempfile::tempdir().unwrap();
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(&mut screen, &mut terminal, "/project add pms");
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.path().display()),
        );

        type_line(&mut screen, &mut terminal, "/project");

        let lines = &screen.tabs[0].chat.lines;
        let start = lines
            .iter()
            .rposition(|line| line.contains("projects ("))
            .unwrap();
        let listing = &lines[start..];
        let pms = listing.iter().find(|line| line.contains(" pms ")).unwrap();
        assert!(pms.contains("(this tab)"), "{pms}");
        let other = listing
            .iter()
            .find(|line| line.contains(" other "))
            .unwrap();
        assert!(!other.contains("(this tab)"), "{other}");
        assert!(!other.contains("(launch folder)"), "{other}");
    }

    fn delegate_in_and_settle(
        screen: &mut super::super::Screen,
        project: &str,
        title: &str,
    ) -> serde_json::Value {
        let tools = lead_tools();
        let project_name = project.to_string();
        let title_str = title.to_string();
        let asking = {
            let tools = std::sync::Arc::clone(&tools);
            std::thread::spawn(move || {
                tools
                    .call(
                        "delegate_in",
                        &serde_json::json!({
                            "project": project_name,
                            "title": title_str,
                            "instructions": "Write x.txt",
                            "acceptance": ["x.txt exists"],
                            "seconds": 30
                        }),
                    )
                    .unwrap()
            })
        };
        let req = loop {
            if let Some(req) = tools.take_project_delegation() {
                break req;
            }
            std::thread::yield_now();
        };
        screen.serve_project_delegation_with(0, std::sync::Arc::clone(&tools), req);
        for _ in 0..4000 {
            for tab in &mut screen.tabs {
                tab.drain_bg();
            }
            if asking.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        asking.join().unwrap()
    }

    #[test]
    fn delegate_in_commits_in_new_tab_reuses_idle_and_refuses_invalid_targets() {
        let first_step = serde_json::json!({
            "lane": "w1",
            "writes": [["x.txt", "hello\n"]],
            "outcome": { "type": "done", "text": "wrote x", "structured": null }
        });
        let second_step = serde_json::json!({
            "lane": "w1",
            "writes": [["y.txt", "second\n"]],
            "outcome": { "type": "done", "text": "wrote y", "structured": null }
        });
        let approve_step = serde_json::json!({
            "lane": "review",
            "outcome": { "type": "done", "text": "", "structured": { "verdict": "approve", "summary": "Good." } }
        });
        let case = fixture(vec![
            first_step,
            approve_step.clone(),
            second_step,
            approve_step,
        ]);
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(&mut screen, &mut terminal, "/project add self");
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );

        let same = delegate_in_and_settle(&mut screen, "self", "Self task");
        assert_eq!(same["delegated"], false, "{same}");
        assert!(
            same["error"]
                .as_str()
                .unwrap_or_default()
                .contains("use delegate instead"),
            "{same}"
        );

        let unknown = delegate_in_and_settle(&mut screen, "nope", "Unknown");
        assert_eq!(unknown["delegated"], false, "{unknown}");
        assert!(
            unknown["error"]
                .as_str()
                .unwrap_or_default()
                .contains("registered:"),
            "{unknown}"
        );

        let first = delegate_in_and_settle(&mut screen, "other", "First task");
        assert_eq!(first["delegated"], true, "{first}");
        assert_eq!(first["state"], "committed", "{first}");
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 0);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("delegate_in other \"First task\" in tab 2: running")
        );
        let run_flags: Vec<bool> = screen.tabs[1]
            .transcript
            .iter()
            .filter_map(|record| match record.entry {
                onerig_core::session::TranscriptEntry::Run { from_owner, .. } => Some(from_owner),
                _ => None,
            })
            .collect();
        assert_eq!(
            run_flags,
            vec![false],
            "delegate_in run must be recorded with from_owner: false"
        );

        let second = delegate_in_and_settle(&mut screen, "other", "Second task");
        assert_eq!(second["delegated"], true, "{second}");
        assert_eq!(second["state"], "committed", "{second}");
        assert_eq!(screen.tabs.len(), 2, "reuses idle tab in other project");
        let log = std::process::Command::new("git")
            .current_dir(&other)
            .args(["log", "--all", "--format=%s"])
            .output()
            .unwrap();
        let subjects = String::from_utf8_lossy(&log.stdout);
        assert!(subjects.contains("First task"), "{subjects}");
        assert!(subjects.contains("Second task"), "{subjects}");

        // With two idle tabs in the other project, prefer the active one.
        let _ = screen.new_tab_in(
            super::super::Folder::new(&other, false, Some("other")),
            None,
        );
        screen.active = 1;
        let to = screen.resolve_project_tab(0, "other", true).unwrap();
        assert_eq!(to, 1, "active idle tab beats newest idle tab");

        screen.active = 0;
        let from_active = screen.resolve_project_tab(0, "other", true).unwrap();
        assert_eq!(from_active, 2, "newest idle tab when active tab is caller");

        screen.tabs[1].chat.main_busy = Some("run".into());
        screen.tabs[2].chat.main_busy = Some("run".into());
        let busy = delegate_in_and_settle(&mut screen, "other", "Busy task");
        assert_eq!(busy["delegated"], false, "{busy}");
        assert!(
            busy["error"]
                .as_str()
                .unwrap_or_default()
                .contains("is busy"),
            "{busy}"
        );
    }

    #[test]
    fn delegate_in_enforces_review_other_model() {
        let step = serde_json::json!({
            "lane": "w1",
            "writes": [["z.txt", "data\n"]],
            "outcome": { "type": "done", "text": "wrote z", "structured": null }
        });
        let approve = serde_json::json!({
            "lane": "w1",
            "outcome": { "type": "done", "text": "", "structured": { "verdict": "approve", "summary": "self" } }
        });
        let mut case = fixture(vec![step, approve]);
        case.base.config.run.review_other_model = false;
        case.base.config.roles.reviewer = vec!["w1".to_string()];
        let other = git_repo(case._tmp.path(), "other");
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_line(
            &mut screen,
            &mut terminal,
            &format!("/project add other {}", other.display()),
        );

        let out = delegate_in_and_settle(&mut screen, "other", "No self review");
        assert_eq!(out["delegated"], true, "{out}");
        assert_eq!(out["state"], "paused", "{out}");
        assert_eq!(out["paused"]["reason"], "no_lane", "{out}");
    }
}
