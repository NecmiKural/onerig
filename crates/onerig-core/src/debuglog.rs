//! The usage debug log (owner's ask, 2026-12-15): what onerig did while it was
//! used, one JSON object per line in `<data home>/onerig/debug.log`. It is
//! there for the owner to read back — which lanes ran, how a turn ended, what
//! the lead asked or delegated, what failed and why — and it never fails a
//! caller: a log that cannot be written is dropped, and the file is rotated to
//! `debug.log.1` past `MAX_BYTES`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// One file's size; past it the file becomes `debug.log.1` and a new one starts.
pub const MAX_BYTES: u64 = 1_000_000;

/// `<data home>/onerig/debug.log`.
pub fn path(data_home: &Path) -> PathBuf {
    data_home.join("onerig").join("debug.log")
}

/// Appends one record: the fields of the JSON object `fields` beside `ts`,
/// `v` (the format, 1), `area` and `event`. Anything that is not an object is
/// ignored, and a write failure is swallowed.
pub fn record(data_home: &Path, area: &str, event: &str, fields: Value) {
    let Value::Object(mut map) = fields else {
        return;
    };
    map.insert("ts".to_string(), json!(crate::quota::now_ms()));
    map.insert("v".to_string(), json!(1));
    map.insert("area".to_string(), json!(area));
    map.insert("event".to_string(), json!(event));
    let line = Value::Object(map).to_string();
    let file = path(data_home);
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    rotate_if_big(&file);
    if let Ok(mut handle) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
    {
        let _ = writeln!(handle, "{line}");
    }
}

/// The `limit` newest raw lines of the log, oldest first; fewer when the file
/// has fewer, and none when there is no file.
pub fn tail(data_home: &Path, limit: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path(data_home)) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(limit);
    lines[start..]
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

/// `text` on one line and cut to `max` characters with an ellipsis.
pub fn clip(text: &str, max: usize) -> String {
    let first = text.lines().next().unwrap_or_default().trim();
    if first.chars().count() <= max {
        return first.to_string();
    }
    let cut: String = first.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

fn rotate_if_big(file: &Path) {
    let Ok(meta) = std::fs::metadata(file) else {
        return;
    };
    if meta.len() <= MAX_BYTES {
        return;
    }
    let old = file.with_extension("log.1");
    let _ = std::fs::remove_file(&old);
    let _ = std::fs::rename(file, &old);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_one_json_line_with_its_fields() {
        let tmp = tempfile::tempdir().unwrap();

        record(
            tmp.path(),
            "chat",
            "reply",
            json!({ "text": "done", "plan": 2 }),
        );

        let text = std::fs::read_to_string(path(tmp.path())).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        let value: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(value["v"], 1);
        assert_eq!(value["area"], "chat");
        assert_eq!(value["event"], "reply");
        assert_eq!(value["text"], "done");
        assert_eq!(value["plan"], 2);
        assert!(value["ts"].as_u64().unwrap() > 0);
    }

    #[test]
    fn records_append_and_tail_keeps_the_newest_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        for index in 0..5 {
            record(tmp.path(), "test", "line", json!({ "n": index }));
        }

        let tail = tail(tmp.path(), 3);

        assert_eq!(tail.len(), 3);
        let numbers: Vec<u64> = tail
            .iter()
            .map(|line| {
                let value: Value = serde_json::from_str(line).unwrap();
                value["n"].as_u64().unwrap()
            })
            .collect();
        assert_eq!(numbers, [2, 3, 4], "oldest first, newest last");
    }

    #[test]
    fn a_big_log_is_rotated_to_the_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = path(tmp.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "x".repeat(MAX_BYTES as usize + 1)).unwrap();

        record(tmp.path(), "test", "after", json!({}));

        let old = file.with_extension("log.1");
        assert!(old.exists(), "the big file moved aside");
        assert_eq!(std::fs::metadata(&old).unwrap().len(), MAX_BYTES + 1);
        let fresh = std::fs::read_to_string(&file).unwrap();
        assert_eq!(fresh.lines().count(), 1);
        assert!(fresh.contains("\"event\":\"after\""), "{fresh}");
    }

    #[test]
    fn a_missing_log_and_a_non_object_field_set_are_harmless() {
        let tmp = tempfile::tempdir().unwrap();

        assert!(tail(tmp.path(), 10).is_empty());
        record(tmp.path(), "test", "bad", json!([1, 2, 3]));
        assert!(tail(tmp.path(), 10).is_empty(), "a non-object is dropped");
    }

    #[test]
    fn clip_takes_one_line_and_cuts_long_text() {
        assert_eq!(clip("  first\nsecond", 20), "first");
        assert_eq!(clip("abcdef", 4), "abcd…");
        assert_eq!(clip("abcd", 4), "abcd");
    }
}
