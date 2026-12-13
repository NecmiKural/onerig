//! `/project` on the screen (design docs/designs/projects/design_draft.md section 3).
use std::path::{Path, PathBuf};

use onerig_core::projects::{self, Projects};
use onerig_core::worktree::Git;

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
    let (first, after) = split_first(rest);
    match first {
        "add" => parse_add(after),
        "rename" => parse_rename(after),
        "remove" => parse_remove(after),
        name => Ok(parse_open(name, after)),
    }
}

/// The first word and the trimmed rest of the line.
fn split_first(text: &str) -> (&str, &str) {
    match text.split_once(char::is_whitespace) {
        Some((first, rest)) => (first, rest.trim()),
        None => (text, ""),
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
            ProjectCmd::Open { .. } => {
                self.say_to(index, "opening a session in a project is not built yet")
            }
        }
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
        if projects.is_empty() {
            self.say_to(
                index,
                "no projects yet; /project add <name> [<folder>] registers one",
            );
            return;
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
        self.say_to(index, &lines.join("\n"));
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
        match projects.rename(old, new) {
            Ok(stored) => self.save_and_say(index, &projects, format!("renamed {stored} to {new}")),
            Err(err) => self.say_to(index, &err.to_string()),
        }
    }

    fn remove_project(&mut self, index: usize, mut projects: Projects, name: &str) {
        match projects.remove(name) {
            Ok((stored, folder)) => self.save_and_say(
                index,
                &projects,
                format!(
                    "removed {stored} (its sessions stay in {}/.onerig/sessions)",
                    folder.display()
                ),
            ),
            Err(err) => self.say_to(index, &err.to_string()),
        }
    }

    fn save_and_say(&mut self, index: usize, projects: &Projects, line: String) {
        match projects.save(&self.base.projects_path) {
            Ok(()) => self.say_to(index, &line),
            Err(err) => self.say_to(index, &err.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Tab;
    use crate::chat::tabs::Screen;
    use crate::chat::test_support::fixture;
    use onerig_core::session::SessionDir;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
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

    fn type_line(screen: &mut Screen, terminal: &mut Terminal<TestBackend>, line: &str) {
        for ch in line.chars() {
            screen
                .apply_frame(terminal, Some(Event::Key(key(KeyCode::Char(ch)))))
                .unwrap();
        }
        screen
            .apply_frame(terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();
    }

    fn last(screen: &Screen) -> &str {
        screen.tabs[0].chat.lines.last().unwrap()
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
                "onerig  removed other (its sessions stay in {}/.onerig/sessions)",
                case.base.main_repo.display()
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
    fn open_says_it_is_not_built_yet() {
        let case = fixture(vec![]);
        let mut screen = screen_with(&case, &["s1"]);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        type_line(&mut screen, &mut terminal, "/project pms");

        assert_eq!(
            last(&screen),
            "onerig  opening a session in a project is not built yet"
        );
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
}
