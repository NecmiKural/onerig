//! `onerig search`: literal substring search across past sessions and runs, or
//! read a bounded 1-based record range from one session or run.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{anyhow, bail};
use onerig_core::history::{
    self, HistoryKind, HistoryRecord, ReadRequest, ReadResult, SearchRequest, SearchResult,
    SearchScope,
};
use onerig_core::mcp::Clamp;
use serde::Serialize;

#[derive(Debug, Clone, clap::Args)]
pub struct SearchArgs {
    /// Literal substring to search for; omit with `--read`.
    pub query: Option<String>,
    /// Where to search: all, sessions, or runs.
    #[arg(long, default_value = "all", value_name = "SCOPE")]
    pub scope: String,
    /// Restrict the search to one session or run id.
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,
    /// Match the exact case.
    #[arg(long)]
    pub case_sensitive: bool,
    /// Maximum hits to return.
    #[arg(
        long,
        default_value_t = onerig_core::history::DEFAULT_SEARCH_LIMIT,
        value_name = "N"
    )]
    pub limit: usize,
    /// Read one record range from a session or run.
    #[arg(long, value_name = "KIND")]
    pub read: Option<String>,
    /// First record to read (1-based).
    #[arg(long, default_value_t = 1, value_name = "N")]
    pub start: usize,
    /// Last record to read, inclusive.
    #[arg(long, value_name = "N")]
    pub end: Option<usize>,
    /// Maximum bytes of record text to read.
    #[arg(long, value_name = "BYTES")]
    pub max_bytes: Option<usize>,
    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
}

pub fn command(repo: &Path, args: &SearchArgs) -> anyhow::Result<ExitCode> {
    let text = run_to_string(repo, args)?;
    print!("{text}");
    Ok(ExitCode::SUCCESS)
}

pub fn run_to_string(repo: &Path, args: &SearchArgs) -> anyhow::Result<String> {
    if args.read.is_some() {
        run_read(repo, args)
    } else {
        run_search(repo, args)
    }
}

fn run_search(repo: &Path, args: &SearchArgs) -> anyhow::Result<String> {
    let query = args.query.as_deref().ok_or_else(|| {
        anyhow!("give a literal query to search for, or pass --read <session|run> --id <id>")
    })?;
    let scope = parse_scope(&args.scope)?;
    let req = SearchRequest {
        query: query.to_string(),
        scope,
        id: args.id.clone(),
        case_sensitive: args.case_sensitive,
        limit: Some(args.limit),
    };
    let result = history::search(repo, &req).map_err(anyhow::Error::msg)?;
    if args.json {
        json_output(&result)
    } else {
        Ok(search_text(&result))
    }
}

fn run_read(repo: &Path, args: &SearchArgs) -> anyhow::Result<String> {
    let kind_raw = args.read.as_deref().unwrap_or_default();
    if args.query.is_some() {
        bail!("--read cannot be combined with a search query");
    }
    let id = args
        .id
        .as_deref()
        .ok_or_else(|| anyhow!("--read requires --id"))?;
    let kind = HistoryKind::parse(kind_raw.trim())
        .ok_or_else(|| anyhow!("--read must be session or run"))?;
    parse_scope(&args.scope)?;
    let req = ReadRequest {
        kind,
        id: id.to_string(),
        start: Some(args.start),
        end: args.end,
        max_bytes: args.max_bytes,
    };
    let result = history::read(repo, &req).map_err(anyhow::Error::msg)?;
    if args.json {
        json_output(&result)
    } else {
        Ok(read_text(&result))
    }
}

fn parse_scope(raw: &str) -> anyhow::Result<SearchScope> {
    SearchScope::parse(raw.trim()).ok_or_else(|| anyhow!("--scope must be all, sessions, or runs"))
}

fn search_text(result: &SearchResult) -> String {
    let mut lines = Vec::new();
    if result.hits.is_empty() {
        lines.push("no matches".to_string());
    } else {
        lines.extend(result.hits.iter().map(|hit| hit.oneline.clone()));
    }
    if let Some(footer) = search_footer(result) {
        lines.push(footer);
    }
    format!("{}\n", lines.join("\n"))
}

fn search_footer(result: &SearchResult) -> Option<String> {
    let mut parts = Vec::new();
    if result.truncated {
        parts.push(format!(
            "showing {} of {} matches",
            result.hits.len(),
            result.total_matches
        ));
    }
    if result.skipped_files > 0 {
        parts.push(format!("{} files skipped", result.skipped_files));
    }
    push_clamped(&mut parts, &result.clamped);
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn read_text(result: &ReadResult) -> String {
    let mut sections = vec![read_header(result)];
    sections.extend(result.records.iter().map(format_record));
    if let Some(footer) = read_footer(result) {
        sections.push(footer);
    }
    format!("{}\n", sections.join("\n\n"))
}

fn read_header(result: &ReadResult) -> String {
    let mut header = format!("{} {}", result.kind.as_str(), result.id);
    if let Some(title) = &result.title {
        header.push_str(&format!(" - {title}"));
    }
    match result.end {
        Some(end) => header.push_str(&format!(
            " (records {}..{end} of {})",
            result.start, result.total_records
        )),
        None => header.push_str(&format!(
            " (no records in range; total {})",
            result.total_records
        )),
    }
    header
}

fn format_record(record: &HistoryRecord) -> String {
    format!("[#{}] {}\n{}", record.seq, record.label, record.text)
}

fn read_footer(result: &ReadResult) -> Option<String> {
    let mut parts = Vec::new();
    if result.has_more {
        parts.push("has more".to_string());
    }
    if result.truncated {
        parts.push("truncated".to_string());
    }
    push_clamped(&mut parts, &result.clamped);
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn push_clamped(parts: &mut Vec<String>, clamped: &[Clamp]) {
    if !clamped.is_empty() {
        parts.push(format!("clamped: {}", format_clamps(clamped)));
    }
}

fn format_clamps(clamps: &[Clamp]) -> String {
    clamps
        .iter()
        .map(format_clamp)
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_clamp(clamp: &Clamp) -> String {
    format!(
        "{} {}->{} {}",
        clamp.field, clamp.requested, clamp.applied, clamp.unit
    )
}

fn json_output<T: Serialize>(value: &T) -> anyhow::Result<String> {
    let mut json = serde_json::to_value(value)?;
    drop_empty_clamped(&mut json);
    let mut text = serde_json::to_string_pretty(&json)?;
    text.push('\n');
    Ok(text)
}

fn drop_empty_clamped(json: &mut serde_json::Value) {
    let Some(object) = json.as_object_mut() else {
        return;
    };
    if matches!(
        object.get("clamped"),
        Some(serde_json::Value::Array(items)) if items.is_empty()
    ) {
        object.remove("clamped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::history::DEFAULT_SEARCH_LIMIT;
    use onerig_core::session::sessions_root;
    use onerig_core::store::runs_root;
    use serde_json::{Value, json};
    use std::fs;

    fn search_args(query: &str) -> SearchArgs {
        SearchArgs {
            query: Some(query.to_string()),
            scope: "all".to_string(),
            id: None,
            case_sensitive: false,
            limit: DEFAULT_SEARCH_LIMIT,
            read: None,
            start: 1,
            end: None,
            max_bytes: None,
            json: false,
        }
    }

    fn read_args(kind: &str, id: &str) -> SearchArgs {
        SearchArgs {
            query: None,
            scope: "all".to_string(),
            id: Some(id.to_string()),
            case_sensitive: false,
            limit: DEFAULT_SEARCH_LIMIT,
            read: Some(kind.to_string()),
            start: 1,
            end: None,
            max_bytes: None,
            json: false,
        }
    }

    fn owner_line(ts: u64, text: &str) -> String {
        json!({"ts": ts, "kind": "owner", "text": text}).to_string()
    }

    fn write_lines(path: &std::path::Path, lines: &[String]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut body = lines.join("\n");
        if !lines.is_empty() {
            body.push('\n');
        }
        fs::write(path, body).unwrap();
    }

    fn write_session(repo: &Path, id: &str, lines: &[String]) {
        let path = sessions_root(repo).join(id).join("transcript.jsonl");
        write_lines(&path, lines);
    }

    fn write_run(repo: &Path, id: &str, lines: &[String]) {
        let path = runs_root(repo).join(id).join("log.jsonl");
        write_lines(&path, lines);
    }

    fn json_value(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn search_text_prints_onelines_and_a_trailing_newline() {
        let repo = tempfile::tempdir().unwrap();
        write_session(
            repo.path(),
            "s1",
            &[
                owner_line(1, "alpha needle one"),
                owner_line(2, "alpha needle two"),
            ],
        );

        let text = run_to_string(repo.path(), &search_args("needle")).unwrap();

        assert_eq!(
            text,
            "session s1#1 [owner] alpha needle one\n\
             session s1#2 [owner] alpha needle two\n"
        );
    }

    #[test]
    fn search_text_reports_no_matches() {
        let repo = tempfile::tempdir().unwrap();
        write_session(repo.path(), "s1", &[owner_line(1, "something else")]);

        let text = run_to_string(repo.path(), &search_args("missing")).unwrap();

        assert_eq!(text, "no matches\n");
    }

    #[test]
    fn search_json_omits_empty_clamped_and_reports_clamped_limit() {
        let repo = tempfile::tempdir().unwrap();
        write_session(repo.path(), "s1", &[owner_line(1, "a needle here")]);

        let mut args = search_args("needle");
        args.json = true;
        let text = run_to_string(repo.path(), &args).unwrap();
        assert!(text.ends_with('\n'));
        let value = json_value(&text);
        assert!(value.get("clamped").is_none(), "{value}");
        assert_eq!(value["hits"].as_array().unwrap().len(), 1);

        args.limit = 500;
        let value = json_value(&run_to_string(repo.path(), &args).unwrap());
        assert_eq!(
            value["clamped"],
            json!([{"field": "limit", "requested": 500, "applied": 100, "unit": "hits"}])
        );
    }

    #[test]
    fn search_text_reports_truncation_and_clamps_in_its_footer() {
        let repo = tempfile::tempdir().unwrap();
        write_session(
            repo.path(),
            "s1",
            &[
                owner_line(1, "needle one"),
                owner_line(2, "needle two"),
                owner_line(3, "needle three"),
            ],
        );

        let mut args = search_args("needle");
        args.limit = 2;
        let text = run_to_string(repo.path(), &args).unwrap();
        assert!(text.ends_with("showing 2 of 3 matches\n"), "{text}");

        args.limit = 0;
        let text = run_to_string(repo.path(), &args).unwrap();
        assert!(
            text.ends_with("showing 1 of 3 matches, clamped: limit 0->1 hits\n"),
            "{text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn search_text_reports_skipped_files() {
        use std::os::unix::fs::symlink;

        let repo = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("outside.jsonl");
        fs::write(&target, format!("{}\n", owner_line(1, "needle outside"))).unwrap();
        let dir = sessions_root(repo.path()).join("linked");
        fs::create_dir_all(&dir).unwrap();
        symlink(&target, dir.join("transcript.jsonl")).unwrap();

        let text = run_to_string(repo.path(), &search_args("needle")).unwrap();

        assert_eq!(text, "no matches\n1 files skipped\n");
    }

    #[test]
    fn read_text_prints_header_records_and_title() {
        let repo = tempfile::tempdir().unwrap();
        write_session(
            repo.path(),
            "s1",
            &[owner_line(1, "first line"), owner_line(2, "second line")],
        );
        let dir = sessions_root(repo.path()).join("s1");
        fs::write(dir.join("title.txt"), "My Session").unwrap();

        let text = run_to_string(repo.path(), &read_args("session", "s1")).unwrap();

        assert_eq!(
            text,
            "session s1 - My Session (records 1..2 of 2)\n\n\
             [#1] owner\nfirst line\n\n\
             [#2] owner\nsecond line\n"
        );
    }

    #[test]
    fn read_text_without_a_title_and_with_an_empty_range() {
        let repo = tempfile::tempdir().unwrap();
        write_session(repo.path(), "s1", &[owner_line(1, "only line")]);

        let text = run_to_string(repo.path(), &read_args("session", "s1")).unwrap();
        assert!(
            text.starts_with("session s1 (records 1..1 of 1)\n\n[#1] owner\nonly line\n"),
            "{text}"
        );

        let mut args = read_args("session", "s1");
        args.start = 10;
        let text = run_to_string(repo.path(), &args).unwrap();
        assert_eq!(text, "session s1 (no records in range; total 1)\n");
    }

    #[test]
    fn read_text_reports_has_more_and_byte_truncation() {
        let repo = tempfile::tempdir().unwrap();
        let lines: Vec<String> = (1..=25)
            .map(|index| owner_line(index, &format!("record {index}")))
            .collect();
        write_session(repo.path(), "many", &lines);
        write_session(repo.path(), "big", &[owner_line(1, &"x".repeat(500))]);

        let text = run_to_string(repo.path(), &read_args("session", "many")).unwrap();
        assert!(text.ends_with("\n\nhas more\n"), "{text}");

        let mut args = read_args("session", "big");
        args.max_bytes = Some(256);
        let text = run_to_string(repo.path(), &args).unwrap();
        assert!(
            text.ends_with("has more, truncated, clamped: content 500->256 bytes\n"),
            "{text}"
        );
    }

    #[test]
    fn read_text_reports_clamped_bounds_and_bytes() {
        let repo = tempfile::tempdir().unwrap();
        write_session(repo.path(), "s1", &[owner_line(1, "text")]);

        let mut args = read_args("session", "s1");
        args.start = 0;
        args.end = Some(500);
        let text = run_to_string(repo.path(), &args).unwrap();
        assert!(
            text.ends_with("clamped: start 0->1 records, end 500->100 records\n"),
            "{text}"
        );

        let mut args = read_args("session", "s1");
        args.max_bytes = Some(10);
        let text = run_to_string(repo.path(), &args).unwrap();
        assert!(
            text.ends_with("clamped: max_bytes 10->256 bytes\n"),
            "{text}"
        );
    }

    #[test]
    fn read_json_omits_empty_clamped_and_reports_clamps() {
        let repo = tempfile::tempdir().unwrap();
        write_session(repo.path(), "s1", &[owner_line(1, "hello")]);
        let dir = sessions_root(repo.path()).join("s1");
        fs::write(dir.join("title.txt"), "Greeting").unwrap();

        let mut args = read_args("session", "s1");
        args.json = true;
        let text = run_to_string(repo.path(), &args).unwrap();
        assert!(text.ends_with('\n'));
        let value = json_value(&text);
        assert!(value.get("clamped").is_none(), "{value}");
        assert_eq!(value["title"], "Greeting");

        args.max_bytes = Some(10);
        let value = json_value(&run_to_string(repo.path(), &args).unwrap());
        assert_eq!(
            value["clamped"],
            json!([{"field": "max_bytes", "requested": 10, "applied": 256, "unit": "bytes"}])
        );
    }

    #[test]
    fn invalid_flag_combinations_are_refused() {
        let repo = tempfile::tempdir().unwrap();

        let mut args = read_args("session", "s1");
        args.query = Some("needle".to_string());
        assert_eq!(
            run_to_string(repo.path(), &args).unwrap_err().to_string(),
            "--read cannot be combined with a search query"
        );

        let mut args = read_args("session", "s1");
        args.id = None;
        assert_eq!(
            run_to_string(repo.path(), &args).unwrap_err().to_string(),
            "--read requires --id"
        );

        let args = read_args("bogus", "s1");
        assert_eq!(
            run_to_string(repo.path(), &args).unwrap_err().to_string(),
            "--read must be session or run"
        );

        let mut args = search_args("needle");
        args.query = None;
        assert_eq!(
            run_to_string(repo.path(), &args).unwrap_err().to_string(),
            "give a literal query to search for, or pass --read <session|run> --id <id>"
        );

        let mut args = search_args("needle");
        args.scope = "bogus".to_string();
        assert_eq!(
            run_to_string(repo.path(), &args).unwrap_err().to_string(),
            "--scope must be all, sessions, or runs"
        );

        let mut args = read_args("session", "s1");
        args.scope = "bogus".to_string();
        assert_eq!(
            run_to_string(repo.path(), &args).unwrap_err().to_string(),
            "--scope must be all, sessions, or runs"
        );
    }

    #[test]
    fn command_returns_success() {
        let repo = tempfile::tempdir().unwrap();
        write_run(
            repo.path(),
            "r1",
            &[json!({
                "ts": 1,
                "kind": "state",
                "data": {"type": "failed", "message": "needle run"}
            })
            .to_string()],
        );

        let code = command(repo.path(), &search_args("needle")).unwrap();

        assert_eq!(code, ExitCode::SUCCESS);
    }
}
