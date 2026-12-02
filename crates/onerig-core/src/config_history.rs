//! Revisions of a configuration file (design section 1 of the profiles
//! design): the file as it was on disk before a save, one pair of files per
//! revision under the data home.
//!
//! The list is built from the folder itself, so two processes saving at once
//! need no shared index and no lock: the time and the process id keep the
//! names apart, and the newest 20 pairs are kept.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// How many revisions of one file are kept.
pub const KEEP: usize = 20;

/// One kept revision of a configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    /// Unix milliseconds, from the revision's file name.
    pub time: u64,
    /// The summary of the change that replaced it.
    pub summary: String,
    /// The revision's `.toml` file.
    pub path: PathBuf,
}

/// Keeps the file as it is on disk, if it exists, and trims to the newest
/// [`KEEP`] revisions. A missing file leaves no revision.
pub fn keep(
    data_home: &Path,
    config_path: &Path,
    summary: &str,
) -> std::io::Result<Option<PathBuf>> {
    keep_at(
        data_home,
        config_path,
        summary,
        now_ms(),
        std::process::id(),
    )
}

/// `keep` with the clock and process id given, so a test can place two saves
/// in the same millisecond and trim a known order.
fn keep_at(
    data_home: &Path,
    config_path: &Path,
    summary: &str,
    time: u64,
    pid: u32,
) -> std::io::Result<Option<PathBuf>> {
    let content = match std::fs::read(config_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let dir = revision_dir(data_home, config_path);
    std::fs::create_dir_all(&dir)?;
    let stem = format!("{time:013}-{pid}");
    let path = dir.join(format!("{stem}.toml"));
    std::fs::write(&path, content)?;
    let sidecar = dir.join(format!("{stem}.txt"));
    std::fs::write(
        &sidecar,
        format!("{}\n{}\n", config_path.display(), summary),
    )?;
    trim(&dir, KEEP)?;
    Ok(Some(path))
}

/// The kept revisions of `config_path`, newest first. A missing folder is an
/// empty list.
pub fn list(data_home: &Path, config_path: &Path) -> std::io::Result<Vec<Revision>> {
    let dir = revision_dir(data_home, config_path);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "toml"))
        .filter_map(|entry| entry.path().file_stem()?.to_str().map(str::to_string))
        .collect();
    names.sort();
    names.reverse();
    Ok(names
        .into_iter()
        .filter_map(|stem| revision_of(&dir, &stem))
        .collect())
}

/// The newest revision, or `None` when there is none.
pub fn newest(data_home: &Path, config_path: &Path) -> std::io::Result<Option<Revision>> {
    Ok(list(data_home, config_path)?.into_iter().next())
}

fn revision_of(dir: &Path, stem: &str) -> Option<Revision> {
    let time: u64 = stem.split('-').next()?.parse().ok()?;
    let summary = std::fs::read_to_string(dir.join(format!("{stem}.txt")))
        .ok()
        .map(|text| match text.split_once('\n') {
            Some((_, summary)) => summary.trim_end_matches('\n').to_string(),
            None => String::new(),
        })
        .unwrap_or_default();
    Some(Revision {
        time,
        summary,
        path: dir.join(format!("{stem}.toml")),
    })
}

/// Deletes the oldest pairs beyond `keep`, by file name order.
fn trim(dir: &Path, keep: usize) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut stems: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "toml"))
        .filter_map(|entry| entry.path().file_stem()?.to_str().map(str::to_string))
        .collect();
    stems.sort();
    let remove = stems.len().saturating_sub(keep);
    for stem in &stems[..remove] {
        for ext in ["toml", "txt"] {
            match std::fs::remove_file(dir.join(format!("{stem}.{ext}"))) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

/// `<data home>/onerig/config-history/<key>`; the key is a short hash of the
/// configuration's canonical path.
fn revision_dir(data_home: &Path, config_path: &Path) -> PathBuf {
    data_home
        .join("onerig")
        .join("config-history")
        .join(key(config_path))
}

/// The first 16 hex digits of the SHA-256 of the canonical path, or of the
/// given path when it cannot be canonicalized.
fn key(config_path: &Path) -> String {
    let path = config_path
        .canonicalize()
        .unwrap_or_else(|_| config_path.to_path_buf());
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    let mut out = String::new();
    for byte in &digest[..8] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn a_save_keeps_the_file_as_it_was_hand_edits_included() {
        let dir = folder();
        let data = dir.path().join("data");
        let config = dir.path().join("config.toml");
        std::fs::write(&config, "first").unwrap();
        let first = keep_at(&data, &config, "profile cheap", 1_000, 7)
            .unwrap()
            .unwrap();
        std::fs::write(&config, "hand edited").unwrap();
        let second = keep_at(&data, &config, "worker changed", 2_000, 7)
            .unwrap()
            .unwrap();

        assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "hand edited");
        assert!(first.ends_with("0000000001000-7.toml"));
        assert!(first.with_extension("txt").exists());
    }

    #[test]
    fn the_list_is_newest_first_with_its_summaries() {
        let dir = folder();
        let data = dir.path().join("data");
        let config = dir.path().join("config.toml");
        std::fs::write(&config, "one").unwrap();
        keep_at(&data, &config, "first summary", 1_000, 7).unwrap();
        keep_at(&data, &config, "second summary", 2_000, 7).unwrap();

        let revisions = list(&data, &config).unwrap();

        assert_eq!(
            revisions
                .iter()
                .map(|revision| (revision.time, revision.summary.as_str()))
                .collect::<Vec<_>>(),
            [(2_000, "second summary"), (1_000, "first summary")]
        );
        assert_eq!(std::fs::read_to_string(&revisions[0].path).unwrap(), "one");
        assert_eq!(newest(&data, &config).unwrap().unwrap().time, 2_000);
    }

    #[test]
    fn only_the_newest_twenty_are_kept_with_their_sidecars() {
        let dir = folder();
        let data = dir.path().join("data");
        let config = dir.path().join("config.toml");
        for time in 1..=21 {
            std::fs::write(&config, format!("content {time}")).unwrap();
            keep_at(&data, &config, &format!("summary {time}"), time, 7).unwrap();
        }

        let revisions = list(&data, &config).unwrap();

        assert_eq!(revisions.len(), KEEP);
        assert_eq!(revisions[0].time, 21);
        assert_eq!(revisions[KEEP - 1].time, 2);
        let dir = revision_dir(&data, &config);
        assert_eq!(
            std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .count(),
            KEEP * 2
        );
        assert!(!dir.join("0000000000001-7.toml").exists());
        assert!(!dir.join("0000000000001-7.txt").exists());
        assert_eq!(
            std::fs::read_to_string(&revisions[0].path).unwrap(),
            "content 21"
        );
    }

    #[test]
    fn two_configuration_files_have_two_keys() {
        let dir = folder();
        let data = dir.path().join("data");
        let first = dir.path().join("first.toml");
        let second = dir.path().join("second.toml");
        std::fs::write(&first, "a").unwrap();
        std::fs::write(&second, "b").unwrap();

        keep_at(&data, &first, "one", 1_000, 7).unwrap();
        keep_at(&data, &second, "two", 1_000, 7).unwrap();

        assert_ne!(key(&first), key(&second));
        assert_eq!(list(&data, &first).unwrap().len(), 1);
        assert_eq!(list(&data, &second).unwrap().len(), 1);
        assert_eq!(
            list(&data, &first).unwrap()[0].summary,
            "one",
            "the other file's revision must not show"
        );
    }

    #[test]
    fn a_missing_file_leaves_no_revision() {
        let dir = folder();
        let data = dir.path().join("data");
        let config = dir.path().join("missing.toml");

        assert!(keep(&data, &config, "summary").unwrap().is_none());
        assert!(list(&data, &config).unwrap().is_empty());
        assert!(!revision_dir(&data, &config).exists());
    }

    #[test]
    fn two_saves_in_the_same_millisecond_from_different_processes_keep_both() {
        let dir = folder();
        let data = dir.path().join("data");
        let config = dir.path().join("config.toml");
        std::fs::write(&config, "same").unwrap();

        keep_at(&data, &config, "first", 5_000, 1).unwrap();
        keep_at(&data, &config, "second", 5_000, 2).unwrap();

        let revisions = list(&data, &config).unwrap();
        assert_eq!(revisions.len(), 2);
        let summaries: Vec<&str> = revisions
            .iter()
            .map(|revision| revision.summary.as_str())
            .collect();
        assert!(summaries.contains(&"first") && summaries.contains(&"second"));
    }

    #[test]
    fn the_key_falls_back_to_the_given_path_when_it_cannot_be_canonicalized() {
        let path = Path::new("/nonexistent/onerig/config.toml");

        assert_eq!(key(path).len(), 16);
        assert!(key(path).bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(key(path), key(path));
    }
}
