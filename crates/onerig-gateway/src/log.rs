//! The upstream attempt log (design section 6): one line per attempt,
//! written when the attempt's outcome is known, kept under one lock and
//! rotated to `log.1.jsonl` when it reaches [`ROTATE_AT`].

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;
use sha2::{Digest, Sha256};

/// The size at which `log.jsonl` is renamed to `log.1.jsonl`.
pub const ROTATE_AT: u64 = 10 * 1024 * 1024;

/// One line of the log: one upstream attempt. `status` and `ms` are `null`
/// when the member could not be reached.
#[derive(Debug, Serialize)]
pub struct Line<'a> {
    pub at: u64,
    pub group: &'a str,
    pub member: &'a str,
    pub conversation: String,
    pub status: Option<u16>,
    pub ms: Option<u64>,
    pub outcome: &'a str,
}

/// The first 8 lowercase hex digits of the SHA-256 of the conversation key
/// text, so no `metadata.user_id`, `prompt_cache_key` or `session_id` is in
/// the file (design sections 4.2 and 6).
pub fn conversation_tag(conversation: &str) -> String {
    let digest = Sha256::digest(conversation.as_bytes());
    let mut out = String::with_capacity(8);
    for byte in &digest[..4] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The attempt log file, the file it rotates into, and the lock that keeps
/// the lines from interleaving.
pub struct Log {
    path: PathBuf,
    older: PathBuf,
    rotate_at: u64,
    lock: Mutex<()>,
}

impl Log {
    /// The log of this data home, rotating at `rotate_at` bytes.
    pub fn new(data_home: &Path, rotate_at: u64) -> Self {
        Self {
            path: onerig_core::gateway::log_path(data_home),
            older: onerig_core::gateway::dir(data_home).join("log.1.jsonl"),
            rotate_at,
            lock: Mutex::new(()),
        }
    }

    /// Writes one line, rotating the file first when it has reached the
    /// size. A failure is returned for the caller to print; the request
    /// goes on.
    pub fn write(&self, line: &Line<'_>) -> std::io::Result<()> {
        let _guard = match self.lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.rotate_if_full();
        self.append(line)
    }

    /// Renames the current file to the older one when it has reached the
    /// size; a failed rename is printed and the line goes to the current
    /// file.
    fn rotate_if_full(&self) {
        let Ok(metadata) = std::fs::metadata(&self.path) else {
            return;
        };
        if metadata.len() < self.rotate_at {
            return;
        }
        if let Err(error) = std::fs::rename(&self.path, &self.older) {
            eprintln!("onerig-gateway: cannot rotate the log: {error}");
        }
    }

    /// Appends the JSON of the line and a newline in one write.
    fn append(&self, line: &Line<'_>) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = serde_json::to_string(line).map_err(std::io::Error::other)?;
        text.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_for(conversation: &str) -> Line<'_> {
        Line {
            at: 1,
            group: "g",
            member: "a",
            conversation: conversation.to_string(),
            status: Some(429),
            ms: Some(12),
            outcome: "next member",
        }
    }

    fn text(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join("onerig").join("gateway").join(name)).unwrap()
    }

    fn len_of_one_line(rotate_at: u64) -> (tempfile::TempDir, u64) {
        let home = tempfile::tempdir().unwrap();
        let log = Log::new(home.path(), rotate_at);
        log.write(&line_for("one")).unwrap();
        let length = std::fs::metadata(onerig_core::gateway::log_path(home.path()))
            .unwrap()
            .len();
        (home, length)
    }

    #[test]
    fn the_tag_is_the_first_8_hex_digits_of_the_sha_256() {
        assert_eq!(conversation_tag("abc"), "ba7816bf");
    }

    #[test]
    fn one_write_gives_one_line_of_json() {
        let home = tempfile::tempdir().unwrap();
        let log = Log::new(home.path(), ROTATE_AT);

        log.write(&line_for("ba7816bf")).unwrap();

        assert_eq!(
            text(home.path(), "log.jsonl"),
            "{\"at\":1,\"group\":\"g\",\"member\":\"a\",\"conversation\":\"ba7816bf\",\"status\":429,\"ms\":12,\"outcome\":\"next member\"}\n"
        );
    }

    #[test]
    fn a_line_with_no_status_or_time_has_nulls() {
        let home = tempfile::tempdir().unwrap();
        let log = Log::new(home.path(), ROTATE_AT);
        let line = Line {
            at: 2,
            group: "g",
            member: "a",
            conversation: "ba7816bf".to_string(),
            status: None,
            ms: None,
            outcome: "next member",
        };

        log.write(&line).unwrap();

        let text = text(home.path(), "log.jsonl");
        assert!(text.contains("\"status\":null,\"ms\":null"), "{text}");
    }

    #[test]
    fn a_second_write_at_one_line_rotates_the_first() {
        let (home, length) = len_of_one_line(ROTATE_AT);
        let log = Log::new(home.path(), length);

        log.write(&line_for("two")).unwrap();

        assert_eq!(text(home.path(), "log.1.jsonl").lines().count(), 1);
        assert!(text(home.path(), "log.1.jsonl").contains("\"conversation\":\"one\""));
        let current = text(home.path(), "log.jsonl");
        assert_eq!(current.lines().count(), 1);
        assert!(current.contains("\"conversation\":\"two\""));
    }

    #[test]
    fn a_second_write_below_the_size_does_not_rotate() {
        let (home, length) = len_of_one_line(ROTATE_AT);
        let log = Log::new(home.path(), length + 1);

        log.write(&line_for("two")).unwrap();

        assert_eq!(text(home.path(), "log.jsonl").lines().count(), 2);
        assert!(
            !home
                .path()
                .join("onerig")
                .join("gateway")
                .join("log.1.jsonl")
                .exists()
        );
    }

    #[test]
    fn a_third_write_replaces_the_older_line() {
        let (home, length) = len_of_one_line(ROTATE_AT);
        let log = Log::new(home.path(), length);
        log.write(&line_for("two")).unwrap();

        log.write(&line_for("three")).unwrap();

        let older = text(home.path(), "log.1.jsonl");
        assert_eq!(older.lines().count(), 1);
        assert!(older.contains("\"conversation\":\"two\""));
        assert!(!older.contains("\"conversation\":\"one\""));
        let current = text(home.path(), "log.jsonl");
        assert_eq!(current.lines().count(), 1);
        assert!(current.contains("\"conversation\":\"three\""));
    }

    #[test]
    fn a_data_home_that_is_a_file_is_an_error() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("home");
        std::fs::write(&file, b"not a folder").unwrap();
        let log = Log::new(&file, ROTATE_AT);

        assert!(log.write(&line_for("one")).is_err());
    }
}
