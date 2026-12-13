//! Registered projects: `projects.toml` beside the global configuration
//! (design docs/designs/projects/design_draft.md section 2).
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The comment every saved file starts with.
const HEADER: &str = "# Registered projects: name = \"folder\". onerig writes this file; it can be\n# edited by hand.\n";

/// `<dir of the global config>/projects.toml`, found as `remote.toml` is.
pub fn path(global_config: &Path) -> PathBuf {
    global_config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("projects.toml")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Projects(BTreeMap<String, PathBuf>);

impl Projects {
    pub fn load(path: &Path) -> Result<Projects, ProjectsError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Projects::default()),
            Err(err) => {
                return Err(ProjectsError::Unreadable {
                    path: path.to_path_buf(),
                    message: err.to_string(),
                });
            }
        };
        let file: File = toml::from_str(&text).map_err(|err| ProjectsError::Unreadable {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
        Ok(Projects(file.projects))
    }

    pub fn save(&self, path: &Path) -> Result<(), ProjectsError> {
        let unwritable = |message: String| ProjectsError::Unwritable {
            path: path.to_path_buf(),
            message,
        };
        let body = toml::to_string_pretty(&File {
            projects: self.0.clone(),
        })
        .map_err(|err| unwritable(err.to_string()))?;
        let text = format!("{HEADER}{body}");
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|err| unwritable(err.to_string()))?;
        }
        crate::store::write_text_atomically(path, &text).map_err(|err| unwritable(err.to_string()))
    }

    pub fn find(&self, name: &str) -> Option<(&str, &Path)> {
        let wanted = name.to_lowercase();
        self.0
            .iter()
            .find(|(stored, _)| stored.to_lowercase() == wanted)
            .map(|(stored, folder)| (stored.as_str(), folder.as_path()))
    }

    pub fn name_of(&self, folder: &Path) -> Option<&str> {
        self.0
            .iter()
            .find(|(_, stored)| stored.as_path() == folder)
            .map(|(name, _)| name.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.0
            .iter()
            .map(|(name, folder)| (name.as_str(), folder.as_path()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn add(&mut self, name: &str, resolved: PathBuf) -> Result<(), ProjectsError> {
        check_name(name)?;
        if let Some((stored, _)) = self.find(name) {
            return Err(ProjectsError::NameTaken(stored.to_string()));
        }
        if let Some((stored, _)) = self
            .0
            .iter()
            .find(|(_, folder)| folder.as_path() == resolved)
        {
            return Err(ProjectsError::FolderTaken {
                folder: resolved,
                name: stored.clone(),
            });
        }
        self.0.insert(name.to_string(), resolved);
        Ok(())
    }

    pub fn rename(&mut self, old: &str, new: &str) -> Result<String, ProjectsError> {
        let Some((stored, _)) = self.find(old) else {
            return Err(ProjectsError::NotFound(old.to_string()));
        };
        let stored = stored.to_string();
        check_name(new)?;
        if let Some((taken, _)) = self.find(new)
            && taken != stored
        {
            return Err(ProjectsError::NameTaken(taken.to_string()));
        }
        let folder = self
            .0
            .remove(&stored)
            .expect("find returned an entry of this map");
        self.0.insert(new.to_string(), folder);
        Ok(stored)
    }

    pub fn remove(&mut self, name: &str) -> Result<(String, PathBuf), ProjectsError> {
        let Some((stored, folder)) = self.find(name) else {
            return Err(ProjectsError::NotFound(name.to_string()));
        };
        let stored = stored.to_string();
        let folder = folder.to_path_buf();
        self.0.remove(&stored);
        Ok((stored, folder))
    }
}

/// A name is 1 to 32 characters with no whitespace, control character or
/// `/project` subcommand word.
fn check_name(name: &str) -> Result<(), ProjectsError> {
    let length = name.chars().count();
    if !(1..=32).contains(&length) || name.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(ProjectsError::BadName(name.to_string()));
    }
    match name.to_lowercase().as_str() {
        "add" | "rename" | "remove" => Err(ProjectsError::CommandWord(name.to_string())),
        _ => Ok(()),
    }
}

pub fn expand_folder(raw: &str, home: Option<&Path>) -> Result<PathBuf, ProjectsError> {
    let path = expand_tilde(raw.trim(), home)?;
    if !path.is_absolute() {
        return Err(ProjectsError::NotAbsolute(path));
    }
    let metadata =
        std::fs::metadata(&path).map_err(|_| ProjectsError::Missing(path.to_path_buf()))?;
    if !metadata.is_dir() {
        return Err(ProjectsError::NotFolder(path));
    }
    Ok(path)
}

/// Replaces a leading `~` with the home folder; anything else is the raw path.
fn expand_tilde(raw: &str, home: Option<&Path>) -> Result<PathBuf, ProjectsError> {
    match tilde_rest(raw) {
        Some(rest) => {
            let home = home.ok_or(ProjectsError::NoHome)?;
            Ok(if rest.is_empty() {
                home.to_path_buf()
            } else {
                home.join(rest)
            })
        }
        None => Ok(PathBuf::from(raw)),
    }
}

/// The part of `raw` after a leading `~`, when it is `~`, `~/…` or (Windows)
/// `~\…`.
fn tilde_rest(raw: &str) -> Option<&str> {
    if raw == "~" {
        return Some("");
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return Some(rest);
    }
    if cfg!(windows) && raw.starts_with("~\\") {
        return Some(&raw[2..]);
    }
    None
}

pub fn refuse_home_or_root(resolved: &Path, home: Option<&Path>) -> Result<(), ProjectsError> {
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(home) = home
        && canonical(resolved) == canonical(home)
    {
        return Err(ProjectsError::IsHome(resolved.to_path_buf()));
    }
    if resolved.parent().is_none() {
        return Err(ProjectsError::IsRoot(resolved.to_path_buf()));
    }
    Ok(())
}

pub fn env_home() -> Option<PathBuf> {
    home_from(|key| std::env::var_os(key))
}

/// The first of HOME and USERPROFILE that is set and not empty.
fn home_from(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    ["HOME", "USERPROFILE"].iter().find_map(|key| {
        var(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    })
}

/// The file as `save` writes it and `load` reads it.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    projects: BTreeMap<String, PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectsError {
    #[error("cannot read {path}: {message}")]
    Unreadable { path: PathBuf, message: String },
    #[error("cannot write {path}: {message}")]
    Unwritable { path: PathBuf, message: String },
    #[error("a project name is 1-32 characters with no spaces")]
    BadName(String),
    #[error("{0} is a /project command and cannot be a project name")]
    CommandWord(String),
    #[error("{0} is already a project")]
    NameTaken(String),
    #[error("{folder} is already registered as {name}")]
    FolderTaken { folder: PathBuf, name: String },
    #[error("no project named {0}; /project lists them")]
    NotFound(String),
    #[error("~ needs HOME to be set")]
    NoHome,
    #[error("{0} is not an absolute path")]
    NotAbsolute(PathBuf),
    #[error("{0} does not exist")]
    Missing(PathBuf),
    #[error("{0} is not a folder")]
    NotFolder(PathBuf),
    #[error("{0} is the home folder")]
    IsHome(PathBuf),
    #[error("{0} is a filesystem root")]
    IsRoot(PathBuf),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    const HEADER: &str = "# Registered projects: name = \"folder\". onerig writes this file; it can be\n# edited by hand.\n";

    fn parse_error(text: &str) -> String {
        toml::from_str::<File>(text).unwrap_err().to_string()
    }

    fn map(entries: &[(&str, &str)]) -> Projects {
        Projects(
            entries
                .iter()
                .map(|(name, folder)| (name.to_string(), PathBuf::from(folder)))
                .collect(),
        )
    }

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn the_file_sits_beside_the_global_config() {
        assert_eq!(
            path(Path::new("/home/x/.config/onerig/config.toml")),
            PathBuf::from("/home/x/.config/onerig/projects.toml")
        );
        assert_eq!(
            path(Path::new("config.toml")),
            PathBuf::from("projects.toml")
        );
    }

    #[test]
    fn a_missing_file_is_an_empty_registry() {
        let dir = temp();
        let path = dir.path().join("projects.toml");
        assert_eq!(Projects::load(&path).unwrap(), Projects::default());
    }

    #[test]
    fn an_empty_file_is_an_empty_registry() {
        let dir = temp();
        let path = dir.path().join("projects.toml");
        std::fs::write(&path, "").unwrap();
        assert_eq!(Projects::load(&path).unwrap(), Projects::default());
    }

    #[test]
    fn a_file_with_only_the_header_is_an_empty_registry() {
        let dir = temp();
        let path = dir.path().join("projects.toml");
        std::fs::write(&path, format!("{HEADER}[projects]\n")).unwrap();
        assert_eq!(Projects::load(&path).unwrap(), Projects::default());
    }

    #[test]
    fn a_valid_file_keeps_its_names_and_folders() {
        let dir = temp();
        let path = dir.path().join("projects.toml");
        std::fs::write(
            &path,
            format!("{HEADER}[projects]\npms_backend = \"/x/pms_backend\"\nsite = \"/x/site\"\n"),
        )
        .unwrap();

        let projects = Projects::load(&path).unwrap();

        assert_eq!(
            projects.find("pms_backend"),
            Some(("pms_backend", Path::new("/x/pms_backend")))
        );
        assert_eq!(projects.find("site"), Some(("site", Path::new("/x/site"))));
        assert!(!projects.is_empty());
    }

    #[test]
    fn a_broken_file_is_unreadable_with_the_path_and_the_parse_error() {
        let dir = temp();
        let path = dir.path().join("projects.toml");
        let text = "[projects";
        std::fs::write(&path, text).unwrap();

        let err = Projects::load(&path).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("cannot read {}: {}", path.display(), parse_error(text))
        );
    }

    #[test]
    fn an_unknown_top_level_key_is_unreadable() {
        let dir = temp();
        let path = dir.path().join("projects.toml");
        let text = "[other]\nx = 1\n";
        std::fs::write(&path, text).unwrap();

        let err = Projects::load(&path).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("cannot read {}: {}", path.display(), parse_error(text))
        );
    }

    #[test]
    fn save_then_load_round_trips_and_writes_sorted_toml_strings() {
        let dir = temp();
        let path = dir.path().join("projects.toml");
        let mut projects = Projects::default();
        projects.add("zeta", PathBuf::from("/work/zeta")).unwrap();
        projects.add("alpha", PathBuf::from("/work/alpha")).unwrap();

        projects.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!("{HEADER}[projects]\nalpha = \"/work/alpha\"\nzeta = \"/work/zeta\"\n")
        );
        assert_eq!(Projects::load(&path).unwrap(), projects);
    }

    #[test]
    fn an_empty_registry_saves_the_header_and_an_empty_table() {
        let dir = temp();
        let path = dir.path().join("projects.toml");

        Projects::default().save(&path).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{HEADER}[projects]\n")
        );
    }

    #[test]
    fn save_creates_the_parent_directory() {
        let dir = temp();
        let path = dir.path().join("missing").join("projects.toml");

        Projects::default().save(&path).unwrap();

        assert!(path.exists());
    }

    #[test]
    fn a_name_is_one_to_thirty_two_characters_without_spaces() {
        let mut projects = Projects::default();

        assert_eq!(
            projects
                .add("", PathBuf::from("/a"))
                .unwrap_err()
                .to_string(),
            "a project name is 1-32 characters with no spaces"
        );
        assert_eq!(
            projects
                .add(&"a".repeat(33), PathBuf::from("/a"))
                .unwrap_err()
                .to_string(),
            "a project name is 1-32 characters with no spaces"
        );
        assert_eq!(
            projects
                .add("a b", PathBuf::from("/a"))
                .unwrap_err()
                .to_string(),
            "a project name is 1-32 characters with no spaces"
        );
        assert_eq!(
            projects
                .add("a\tb", PathBuf::from("/a"))
                .unwrap_err()
                .to_string(),
            "a project name is 1-32 characters with no spaces"
        );
        projects.add(&"a".repeat(32), PathBuf::from("/a")).unwrap();
    }

    #[test]
    fn the_command_words_cannot_be_names() {
        let mut projects = Projects::default();

        for word in ["add", "Rename", "REMOVE"] {
            assert_eq!(
                projects
                    .add(word, PathBuf::from("/a"))
                    .unwrap_err()
                    .to_string(),
                format!("{word} is a /project command and cannot be a project name")
            );
        }
    }

    #[test]
    fn a_case_only_duplicate_is_taken() {
        let mut projects = Projects::default();
        projects.add("pms", PathBuf::from("/x/pms")).unwrap();

        let err = projects.add("PMS", PathBuf::from("/x/other")).unwrap_err();

        assert_eq!(err.to_string(), "pms is already a project");
    }

    #[test]
    fn find_ignores_case_and_returns_the_stored_name() {
        let projects = map(&[("pms_backend", "/w/pms_backend")]);

        assert_eq!(
            projects.find("PMS_Backend"),
            Some(("pms_backend", Path::new("/w/pms_backend")))
        );
        assert_eq!(projects.find("nope"), None);
    }

    #[test]
    fn a_folder_registered_twice_is_refused_with_the_other_name() {
        let mut projects = map(&[("pms", "/w/same")]);

        let err = projects.add("other", PathBuf::from("/w/same")).unwrap_err();

        assert_eq!(err.to_string(), "/w/same is already registered as pms");
    }

    #[test]
    fn rename_to_an_existing_name_is_taken() {
        let mut projects = map(&[("a", "/w/a"), ("b", "/w/b")]);

        let err = projects.rename("a", "b").unwrap_err();

        assert_eq!(err.to_string(), "b is already a project");
    }

    #[test]
    fn rename_ignores_case_when_it_checks_the_target() {
        let mut projects = map(&[("a", "/w/a"), ("B", "/w/b")]);

        let err = projects.rename("a", "b").unwrap_err();

        assert_eq!(err.to_string(), "B is already a project");
    }

    #[test]
    fn rename_from_a_missing_name_says_so() {
        let mut projects = Projects::default();

        let err = projects.rename("nope", "x").unwrap_err();

        assert_eq!(
            err.to_string(),
            "no project named nope; /project lists them"
        );
    }

    #[test]
    fn rename_to_a_different_case_of_itself_is_allowed() {
        let mut projects = map(&[("Pms", "/w/p")]);

        let stored = projects.rename("Pms", "pms").unwrap();

        assert_eq!(stored, "Pms");
        assert_eq!(projects.find("PMS"), Some(("pms", Path::new("/w/p"))));
    }

    #[test]
    fn remove_returns_the_stored_name_and_the_folder() {
        let mut projects = map(&[("Pms", "/w/p")]);

        let removed = projects.remove("pms").unwrap();

        assert_eq!(removed, ("Pms".to_string(), PathBuf::from("/w/p")));
        assert!(projects.is_empty());
    }

    #[test]
    fn remove_of_a_missing_name_says_so() {
        let mut projects = Projects::default();

        let err = projects.remove("nope").unwrap_err();

        assert_eq!(
            err.to_string(),
            "no project named nope; /project lists them"
        );
    }

    #[test]
    fn name_of_matches_the_folder_exactly() {
        let projects = map(&[("pms", "/w/p")]);

        assert_eq!(projects.name_of(Path::new("/w/p")), Some("pms"));
        assert_eq!(projects.name_of(Path::new("/w/other")), None);
    }

    #[test]
    fn expand_folder_replaces_a_leading_tilde() {
        let dir = temp();
        std::fs::create_dir(dir.path().join("sub")).unwrap();

        assert_eq!(
            expand_folder("~", Some(dir.path())).unwrap(),
            dir.path().to_path_buf()
        );
        assert_eq!(
            expand_folder("~/sub", Some(dir.path())).unwrap(),
            dir.path().join("sub")
        );
        assert_eq!(
            expand_folder("  ~/sub  ", Some(dir.path())).unwrap(),
            dir.path().join("sub")
        );
    }

    #[test]
    fn expand_folder_needs_home_for_a_tilde() {
        let err = expand_folder("~", None).unwrap_err();

        assert_eq!(err.to_string(), "~ needs HOME to be set");
    }

    #[test]
    fn expand_folder_refuses_a_relative_path() {
        let err = expand_folder("relative/path", None).unwrap_err();

        assert_eq!(err.to_string(), "relative/path is not an absolute path");
    }

    #[test]
    fn expand_folder_refuses_a_missing_path() {
        let dir = temp();
        let missing = dir.path().join("missing");

        let err = expand_folder(missing.to_str().unwrap(), None).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("{} does not exist", missing.display())
        );
    }

    #[test]
    fn expand_folder_refuses_a_file() {
        let dir = temp();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();

        let err = expand_folder(file.to_str().unwrap(), None).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("{} is not a folder", file.display())
        );
    }

    #[test]
    fn the_home_folder_is_refused() {
        let dir = temp();

        let err = refuse_home_or_root(dir.path(), Some(dir.path())).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("{} is the home folder", dir.path().display())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_filesystem_root_is_refused() {
        let err = refuse_home_or_root(Path::new("/"), None).unwrap_err();

        assert_eq!(err.to_string(), "/ is a filesystem root");
    }

    #[test]
    fn a_subfolder_is_allowed() {
        let dir = temp();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();

        refuse_home_or_root(&sub, Some(dir.path())).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn a_backslash_after_a_tilde_is_not_a_home_path_outside_windows() {
        let dir = temp();

        let err = expand_folder("~\\x", Some(dir.path())).unwrap_err();

        match err {
            ProjectsError::NotAbsolute(path) => assert_eq!(path, PathBuf::from("~\\x")),
            other => panic!("{other}"),
        }
    }

    #[test]
    fn home_from_prefers_home_and_skips_empty_values() {
        assert_eq!(
            home_from(vars(Some("/home/x"), Some("/u"))),
            Some(PathBuf::from("/home/x"))
        );
        assert_eq!(
            home_from(vars(Some(""), Some("/u"))),
            Some(PathBuf::from("/u"))
        );
        assert_eq!(home_from(vars(None, Some("/u"))), Some(PathBuf::from("/u")));
        assert_eq!(home_from(vars(Some(""), Some(""))), None);
        assert_eq!(home_from(vars(None, None)), None);
    }

    /// The HOME and USERPROFILE values a test wants, as `home_from` reads them.
    fn vars(home: Option<&str>, userprofile: Option<&str>) -> impl Fn(&str) -> Option<OsString> {
        let home = home.map(OsString::from);
        let userprofile = userprofile.map(OsString::from);
        move |key: &str| match key {
            "HOME" => home.clone(),
            "USERPROFILE" => userprofile.clone(),
            _ => None,
        }
    }
}
