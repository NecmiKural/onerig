//! Pull-on-demand literal history search and bounded range read across
//! `<repo>/.onerig/sessions/` and `<repo>/.onerig/runs/`.
//!
//! Searches are always literal substrings (never regex), run without any model
//! call, and never follow links or wait on special files. Each hit carries a
//! cheap `oneline` preview; callers then read bounded record ranges on demand.

use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::Routing;
use crate::mcp::Clamp;
use crate::plan::{Issue, VerdictKind};
use crate::runner::{HarnessEvent, Outcome, QuotaEvent, Usage};
use crate::session::{TranscriptEntry, TranscriptRecord, clean_title_text, sessions_root};
use crate::store::{LogEntry, LogRecord, PolicyEvent, StateEvent, runs_root, sorted_entries};
use crate::turn::Proposal;

pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 100;
pub const DEFAULT_READ_RECORDS: usize = 20;
pub const MAX_READ_RECORDS: usize = 100;
pub const MIN_READ_BYTES: usize = 256;
pub const MAX_READ_BYTES: usize = 32 * 1024;
const MAX_HISTORY_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TITLE_FILE_BYTES: u64 = 4 * 1024;
const SNIPPET_CHARS: usize = 160;
const RUN_TITLE_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryKind {
    Session,
    Run,
}

impl HistoryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            HistoryKind::Session => "session",
            HistoryKind::Run => "run",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "session" => Some(HistoryKind::Session),
            "run" => Some(HistoryKind::Run),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    All,
    Sessions,
    Runs,
}

impl SearchScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            SearchScope::All => "all",
            SearchScope::Sessions => "sessions",
            SearchScope::Runs => "runs",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(SearchScope::All),
            "sessions" => Some(SearchScope::Sessions),
            "runs" => Some(SearchScope::Runs),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchRequest {
    pub query: String,
    pub scope: SearchScope,
    pub id: Option<String>,
    pub case_sensitive: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub kind: HistoryKind,
    pub id: String,
    pub seq: usize,
    pub ts: u64,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub snippet: String,
    pub oneline: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchResult {
    pub query: String,
    pub scope: SearchScope,
    pub case_sensitive: bool,
    pub hits: Vec<SearchHit>,
    pub total_matches: usize,
    pub scanned_files: usize,
    pub skipped_files: usize,
    pub truncated: bool,
    pub clamped: Vec<Clamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadRequest {
    pub kind: HistoryKind,
    pub id: String,
    pub start: Option<usize>,
    pub end: Option<usize>,
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryRecord {
    pub seq: usize,
    pub ts: u64,
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadResult {
    pub kind: HistoryKind,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub start: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<usize>,
    pub total_records: usize,
    pub records: Vec<HistoryRecord>,
    pub has_more: bool,
    pub truncated: bool,
    pub clamped: Vec<Clamp>,
}

/// True for a non-empty id that cannot escape its root directory.
pub fn is_safe_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..") && !id.contains(['/', '\\', '\0'])
}

pub fn search(repo: &Path, req: &SearchRequest) -> Result<SearchResult, String> {
    validate_query(&req.query)?;
    validate_optional_id(&req.id)?;
    let (limit, clamped) = search_limit(req.limit);
    let targets = search_targets(repo, req)?;
    let mut acc = SearchAccumulator::default();
    for (kind, id) in &targets {
        scan_target(repo, req, *kind, id, limit, &mut acc);
    }
    let truncated = acc.total_matches > acc.hits.len();
    Ok(SearchResult {
        query: req.query.clone(),
        scope: req.scope,
        case_sensitive: req.case_sensitive,
        hits: acc.hits,
        total_matches: acc.total_matches,
        scanned_files: acc.scanned_files,
        skipped_files: acc.skipped_files,
        truncated,
        clamped,
    })
}

pub fn read(repo: &Path, req: &ReadRequest) -> Result<ReadResult, String> {
    let (start, applied_end, max_bytes, mut clamped) = read_bounds(req)?;
    let text = read_target_text(repo, req.kind, &req.id)?;
    let parsed = parse_file(req.kind, &text);
    let title = load_title(repo, req.kind, &req.id, &parsed);
    let selected = select_range(&parsed.lines, start, applied_end);
    let total_range_bytes: usize = selected.iter().map(|line| line.text.len()).sum();
    let (records, used_bytes, truncated) = fit_budget(&selected, max_bytes);
    if truncated {
        clamped.push(Clamp::bytes("content", total_range_bytes, used_bytes));
    }
    let end = records.last().map(|record| record.seq);
    let has_more = truncated || end.is_some_and(|last| last < parsed.total);
    Ok(ReadResult {
        kind: req.kind,
        id: req.id.clone(),
        title,
        start,
        end,
        total_records: parsed.total,
        records,
        has_more,
        truncated,
        clamped,
    })
}

fn validate_query(query: &str) -> Result<(), String> {
    if query.trim().is_empty() {
        return Err("search_history: give a non-empty query".to_string());
    }
    Ok(())
}

fn validate_optional_id(id: &Option<String>) -> Result<(), String> {
    match id {
        Some(id) if !is_safe_id(id) => {
            Err("search_history: id must be a session or run id".to_string())
        }
        _ => Ok(()),
    }
}

fn validate_read_id(id: &str) -> Result<(), String> {
    if is_safe_id(id) {
        Ok(())
    } else {
        Err("read_history: id must be a session or run id".to_string())
    }
}

fn push_count_clamp(
    clamped: &mut Vec<Clamp>,
    field: &'static str,
    requested: Option<usize>,
    applied: usize,
    unit: &'static str,
) {
    let Some(requested) = requested else {
        return;
    };
    if requested != applied {
        clamped.push(Clamp::count(field, requested, applied, unit));
    }
}

fn search_limit(requested: Option<usize>) -> (usize, Vec<Clamp>) {
    let limit = requested
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let mut clamped = Vec::new();
    push_count_clamp(&mut clamped, "limit", requested, limit, "hits");
    (limit, clamped)
}

fn search_targets(repo: &Path, req: &SearchRequest) -> Result<Vec<(HistoryKind, String)>, String> {
    let mut targets = Vec::new();
    match &req.id {
        Some(id) => explicit_targets(id, req.scope, &mut targets),
        None => discovered_targets(repo, req.scope, &mut targets)?,
    }
    targets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(targets)
}

fn explicit_targets(id: &str, scope: SearchScope, targets: &mut Vec<(HistoryKind, String)>) {
    if scope != SearchScope::Runs {
        targets.push((HistoryKind::Session, id.to_string()));
    }
    if scope != SearchScope::Sessions {
        targets.push((HistoryKind::Run, id.to_string()));
    }
}

fn discovered_targets(
    repo: &Path,
    scope: SearchScope,
    targets: &mut Vec<(HistoryKind, String)>,
) -> Result<(), String> {
    if scope != SearchScope::Runs {
        collect_root(&sessions_root(repo), HistoryKind::Session, targets)?;
    }
    if scope != SearchScope::Sessions {
        collect_root(&runs_root(repo), HistoryKind::Run, targets)?;
    }
    Ok(())
}

fn collect_root(
    root: &Path,
    kind: HistoryKind,
    targets: &mut Vec<(HistoryKind, String)>,
) -> Result<(), String> {
    let entries = sorted_entries(root).map_err(|error| format!("search_history: {error}"))?;
    for id in entries {
        if is_safe_id(&id) {
            targets.push((kind, id));
        }
    }
    Ok(())
}

fn target_path(repo: &Path, kind: HistoryKind, id: &str) -> PathBuf {
    match kind {
        HistoryKind::Session => sessions_root(repo).join(id).join("transcript.jsonl"),
        HistoryKind::Run => runs_root(repo).join(id).join("log.jsonl"),
    }
}

#[derive(Default)]
struct SearchAccumulator {
    hits: Vec<SearchHit>,
    total_matches: usize,
    scanned_files: usize,
    skipped_files: usize,
}

struct ScanCtx<'a> {
    repo: &'a Path,
    req: &'a SearchRequest,
    kind: HistoryKind,
    id: &'a str,
    limit: usize,
}

fn scan_target(
    repo: &Path,
    req: &SearchRequest,
    kind: HistoryKind,
    id: &str,
    limit: usize,
    acc: &mut SearchAccumulator,
) {
    let path = target_path(repo, kind, id);
    let Some(text) = read_searchable(&path, acc) else {
        return;
    };
    let parsed = parse_file(kind, &text);
    let ctx = ScanCtx {
        repo,
        req,
        kind,
        id,
        limit,
    };
    let mut title_cache = None;
    for line in &parsed.lines {
        scan_line(&ctx, line, &parsed, &mut title_cache, acc);
    }
}

fn read_searchable(path: &Path, acc: &mut SearchAccumulator) -> Option<String> {
    let bytes = match crate::nofollow::read_regular(path, MAX_HISTORY_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(_) => return skip_file(acc),
    };
    decode_searchable(bytes, acc)
}

fn decode_searchable(bytes: Vec<u8>, acc: &mut SearchAccumulator) -> Option<String> {
    match String::from_utf8(bytes) {
        Ok(text) => {
            acc.scanned_files += 1;
            Some(text)
        }
        Err(_) => skip_file(acc),
    }
}

fn skip_file(acc: &mut SearchAccumulator) -> Option<String> {
    acc.skipped_files += 1;
    None
}

fn scan_line(
    ctx: &ScanCtx,
    line: &ParsedLine,
    parsed: &ParsedFile,
    title_cache: &mut Option<Option<String>>,
    acc: &mut SearchAccumulator,
) {
    let Some(match_pos) = find_literal(&line.text, &ctx.req.query, ctx.req.case_sensitive) else {
        return;
    };
    acc.total_matches += 1;
    if acc.hits.len() >= ctx.limit {
        return;
    }
    let snippet = build_snippet(
        &line.text,
        &ctx.req.query,
        ctx.req.case_sensitive,
        match_pos,
    );
    let title = target_title_cached(ctx, parsed, title_cache);
    let oneline = format!(
        "{} {}#{} [{}] {}",
        ctx.kind.as_str(),
        ctx.id,
        line.seq,
        line.label,
        snippet
    );
    acc.hits.push(SearchHit {
        kind: ctx.kind,
        id: ctx.id.to_string(),
        seq: line.seq,
        ts: line.ts,
        label: line.label.clone(),
        title,
        snippet,
        oneline,
    });
}

fn target_title_cached(
    ctx: &ScanCtx,
    parsed: &ParsedFile,
    cache: &mut Option<Option<String>>,
) -> Option<String> {
    if cache.is_none() {
        *cache = Some(load_title(ctx.repo, ctx.kind, ctx.id, parsed));
    }
    cache.clone().flatten()
}

fn find_literal(text: &str, query: &str, case_sensitive: bool) -> Option<usize> {
    if case_sensitive {
        return find_sensitive(text, query);
    }
    if text.is_ascii() && query.is_ascii() {
        return find_ascii_insensitive(text, query);
    }
    find_unicode_insensitive(text, query)
}

fn find_sensitive(text: &str, query: &str) -> Option<usize> {
    let byte = text.find(query)?;
    Some(text[..byte].chars().count())
}

fn find_ascii_insensitive(text: &str, query: &str) -> Option<usize> {
    let hay = text.as_bytes();
    let needle = query.as_bytes();
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&start| {
        hay[start..start + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    })
}

fn find_unicode_insensitive(text: &str, query: &str) -> Option<usize> {
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Some(0);
    }
    let hay: Vec<(usize, char)> = text
        .chars()
        .enumerate()
        .flat_map(|(index, ch)| ch.to_lowercase().map(move |lower| (index, lower)))
        .collect();
    let limit = hay.len().checked_sub(needle.len())?;
    for start in 0..=limit {
        let window = &hay[start..start + needle.len()];
        if window.iter().map(|&(_, ch)| ch).eq(needle.iter().copied()) {
            return Some(hay[start].0);
        }
    }
    None
}

fn build_snippet(text: &str, query: &str, case_sensitive: bool, raw_match: usize) -> String {
    let collapsed = collapse_whitespace(text);
    let match_pos = find_literal(&collapsed, query, case_sensitive)
        .unwrap_or_else(|| raw_match.min(collapsed.chars().count()));
    snippet_window(&collapsed, match_pos)
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn snippet_window(collapsed: &str, match_pos: usize) -> String {
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= SNIPPET_CHARS {
        return collapsed.to_string();
    }
    let (start, end) = window_bounds(chars.len(), match_pos, SNIPPET_CHARS - 2);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn window_bounds(total: usize, match_pos: usize, size: usize) -> (usize, usize) {
    let size = size.min(total);
    let half = size / 2;
    let mut start = match_pos.saturating_sub(half);
    if start + size > total {
        start = total - size;
    }
    (start, start + size)
}

struct ParsedLine {
    seq: usize,
    ts: u64,
    label: String,
    text: String,
}

struct ParsedFile {
    lines: Vec<ParsedLine>,
    total: usize,
    run_goal: Option<String>,
}

fn parse_file(kind: HistoryKind, text: &str) -> ParsedFile {
    let mut lines = Vec::new();
    let mut total = 0usize;
    let mut seen_run = false;
    let mut run_goal = None;
    for (index, line) in text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
    {
        let seq = index + 1;
        total = seq;
        match kind {
            HistoryKind::Session => parse_transcript_line(seq, line, &mut lines),
            HistoryKind::Run => parse_run_line(seq, line, &mut lines, &mut seen_run, &mut run_goal),
        }
    }
    ParsedFile {
        lines,
        total,
        run_goal,
    }
}

fn parse_transcript_line(seq: usize, line: &str, lines: &mut Vec<ParsedLine>) {
    let Ok(record) = serde_json::from_str::<TranscriptRecord>(line) else {
        return;
    };
    let (label, text) = render_transcript(&record.entry);
    lines.push(ParsedLine {
        seq,
        ts: record.ts,
        label,
        text,
    });
}

fn parse_run_line(
    seq: usize,
    line: &str,
    lines: &mut Vec<ParsedLine>,
    seen_run: &mut bool,
    run_goal: &mut Option<String>,
) {
    let Ok(record) = serde_json::from_str::<LogRecord>(line) else {
        return;
    };
    note_run_goal(&record, seen_run, run_goal);
    let (label, text) = render_log(&record);
    lines.push(ParsedLine {
        seq,
        ts: record.ts,
        label,
        text,
    });
}

fn note_run_goal(record: &LogRecord, seen_run: &mut bool, run_goal: &mut Option<String>) {
    if *seen_run {
        return;
    }
    let LogEntry::State(StateEvent::Run { goal, .. }) = &record.entry else {
        return;
    };
    *seen_run = true;
    *run_goal = clip_title(goal);
}

fn load_title(repo: &Path, kind: HistoryKind, id: &str, parsed: &ParsedFile) -> Option<String> {
    match kind {
        HistoryKind::Session => read_session_title(repo, id),
        HistoryKind::Run => parsed.run_goal.clone(),
    }
}

fn read_session_title(repo: &Path, id: &str) -> Option<String> {
    let path = sessions_root(repo).join(id).join("title.txt");
    let bytes = crate::nofollow::read_regular(&path, MAX_TITLE_FILE_BYTES).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let cleaned = clean_title_text(&text);
    if cleaned.is_empty() {
        return None;
    }
    Some(
        cleaned
            .chars()
            .take(crate::session::MAX_TITLE_CHARS)
            .collect(),
    )
}

fn clip_title(goal: &str) -> Option<String> {
    let cleaned = clean_title_text(goal);
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.chars().take(RUN_TITLE_CHARS).collect())
}

fn render_transcript(entry: &TranscriptEntry) -> (String, String) {
    match entry {
        TranscriptEntry::Owner { text, btw, .. } => (labelled("owner", *btw), text.clone()),
        TranscriptEntry::Planner { text, plan, btw } => (
            labelled("planner", *btw),
            format_planner_text(text, plan.as_ref()),
        ),
        TranscriptEntry::Run {
            run,
            from_owner,
            lead,
        } => ("run".to_string(), format_run_entry(run, *from_owner, *lead)),
        TranscriptEntry::System { text } => ("system".to_string(), text.clone()),
    }
}

fn labelled(base: &str, btw: bool) -> String {
    if btw {
        format!("{base} (btw)")
    } else {
        base.to_string()
    }
}

fn format_planner_text(text: &str, plan: Option<&Proposal>) -> String {
    let Some(proposal) = plan else {
        return text.to_string();
    };
    let mut out = text.to_string();
    out.push_str(&format!("\n\ngoal: {}", proposal.goal));
    for task in &proposal.plan.tasks {
        out.push_str(&format!(
            "\n\ntask {}: {}\ninstructions: {}\nacceptance: {}",
            task.id,
            task.title,
            task.instructions,
            task.acceptance.join("; ")
        ));
    }
    out
}

fn format_run_entry(run: &str, from_owner: bool, lead: bool) -> String {
    let mut text = format!("run {run}");
    if lead {
        text.push_str(" (lead)");
    }
    if from_owner {
        text.push_str(" (from_owner)");
    }
    text
}

fn render_log(record: &LogRecord) -> (String, String) {
    let (base, text) = match &record.entry {
        LogEntry::State(event) => format_state_event(event),
        LogEntry::Policy(event) => format_policy_event(event),
        LogEntry::Harness(event) => format_harness_event(event),
        LogEntry::Outcome(event) => format_outcome(event),
    };
    (record_label(base, record), text)
}

fn record_label(base: &str, record: &LogRecord) -> String {
    let mut parts = Vec::new();
    if let Some(task) = record.task {
        parts.push(format!("t{task}"));
    }
    if let Some(attempt) = record.attempt {
        parts.push(format!("#{attempt}"));
    }
    if let Some(lane) = &record.lane {
        parts.push(lane.clone());
    }
    if parts.is_empty() {
        return base.to_string();
    }
    format!("{base} [{}]", parts.join(" "))
}

fn format_state_event(event: &StateEvent) -> (&'static str, String) {
    if let Some(formatted) = format_state_run_plan(event) {
        return formatted;
    }
    if let Some(formatted) = format_state_progress(event) {
        return formatted;
    }
    format_state_result(event)
}

fn format_state_run_plan(event: &StateEvent) -> Option<(&'static str, String)> {
    Some(match event {
        StateEvent::Run {
            run_id,
            goal,
            branch,
        } => (
            "state/run",
            format!("run {run_id}: {goal} (branch {branch})"),
        ),
        StateEvent::Plan { tasks, titles } => ("state/plan", format_plan(*tasks, titles)),
        StateEvent::Phase { phase } => ("state/phase", format!("phase: {}", tag_name(phase))),
        _ => return None,
    })
}

fn format_state_progress(event: &StateEvent) -> Option<(&'static str, String)> {
    Some(match event {
        StateEvent::Verdict {
            verdict,
            summary,
            issues,
        } => ("state/verdict", format_verdict(verdict, summary, issues)),
        StateEvent::Check {
            command,
            passed,
            exit_code,
            tail,
        } => (
            "state/check",
            format_command_result("check", command, *passed, *exit_code, tail),
        ),
        StateEvent::Worktree {
            hook,
            command,
            passed,
            exit_code,
            tail,
        } => (
            "state/worktree",
            format_command_result(
                &format!("worktree {}", tag_name(hook)),
                command,
                *passed,
                *exit_code,
                tail,
            ),
        ),
        StateEvent::JobUsage {
            lane,
            role,
            usage,
            cost_micros,
            elapsed_ms,
        } => (
            "state/job_usage",
            format_job_usage(lane, role, usage, *cost_micros, *elapsed_ms),
        ),
        _ => return None,
    })
}

fn format_state_result(event: &StateEvent) -> (&'static str, String) {
    match event {
        StateEvent::Commit { hash, title } => ("state/commit", format!("commit {hash}: {title}")),
        StateEvent::Paused { reason, message } => (
            "state/paused",
            format!("paused {}: {message}", tag_name(reason)),
        ),
        StateEvent::Done { branch } => ("state/done", format!("done on {branch}")),
        StateEvent::Failed { message } => ("state/failed", format!("failed: {message}")),
        _ => ("state/unknown", String::new()),
    }
}

fn format_plan(tasks: usize, titles: &[String]) -> String {
    if titles.is_empty() {
        return format!("plan: {tasks} tasks");
    }
    format!("plan: {tasks} tasks: {}", titles.join("; "))
}

fn format_verdict(verdict: &VerdictKind, summary: &str, issues: &[Issue]) -> String {
    let mut text = format!("verdict {}: {summary}", tag_name(verdict));
    for issue in issues {
        text.push_str(&format!("\n{}: {}", issue.file, issue.note));
    }
    text
}

fn format_command_result(
    label: &str,
    command: &str,
    passed: bool,
    exit_code: Option<i32>,
    tail: &str,
) -> String {
    let outcome = if passed { "passed" } else { "failed" };
    let mut text = format!("{label} {outcome}: {command}");
    if let Some(code) = exit_code {
        text.push_str(&format!(" (exit {code})"));
    }
    let tail = tail.trim();
    if !tail.is_empty() {
        text.push_str(": ");
        text.push_str(tail);
    }
    text
}

fn format_job_usage(
    lane: &str,
    role: &crate::runner::Role,
    usage: &Usage,
    cost_micros: Option<u64>,
    elapsed_ms: Option<u64>,
) -> String {
    let mut text = format!(
        "job usage {lane} {}: {}",
        tag_name(role),
        format_usage(usage, cost_micros)
    );
    if let Some(ms) = elapsed_ms {
        text.push_str(&format!(" ({ms} ms)"));
    }
    text
}

fn format_policy_event(event: &PolicyEvent) -> (&'static str, String) {
    if let Some(formatted) = format_policy_quota(event) {
        return formatted;
    }
    if let Some(formatted) = format_policy_routing(event) {
        return formatted;
    }
    format_policy_rest(event)
}

fn format_policy_quota(event: &PolicyEvent) -> Option<(&'static str, String)> {
    Some(match event {
        PolicyEvent::Quota {
            lane,
            remaining_fraction,
            reset_at,
        } => (
            "policy/quota",
            format_quota(lane, *remaining_fraction, *reset_at),
        ),
        PolicyEvent::Probe { lane, ok, message } => (
            "policy/probe",
            format!(
                "probe {lane} {}: {message}",
                if *ok { "ok" } else { "failed" }
            ),
        ),
        PolicyEvent::LaneSelected {
            lane,
            manual,
            routing,
        } => (
            "policy/lane_selected",
            format_lane_selected(lane, *manual, *routing),
        ),
        PolicyEvent::LaneExhausted { lane, until } => {
            ("policy/lane_exhausted", format_lane_exhausted(lane, *until))
        }
        _ => return None,
    })
}

fn format_policy_routing(event: &PolicyEvent) -> Option<(&'static str, String)> {
    Some(match event {
        PolicyEvent::LaneSkipped { lane } => {
            ("policy/lane_skipped", format!("lane {lane} skipped"))
        }
        PolicyEvent::Handover { path } => {
            ("policy/handover", format!("handover {}", path.display()))
        }
        PolicyEvent::Resumed { lane, session } => (
            "policy/resumed",
            format!("resumed {lane} session {session}"),
        ),
        PolicyEvent::Memory { message } => ("policy/memory", format!("memory: {message}")),
        _ => return None,
    })
}

fn format_policy_rest(event: &PolicyEvent) -> (&'static str, String) {
    match event {
        PolicyEvent::Rewound { to_task, dropped } => {
            ("policy/rewound", format_rewound(*to_task, dropped))
        }
        PolicyEvent::OwnBranch { branch, reason } => (
            "policy/own_branch",
            format!("own branch {branch}: {reason}"),
        ),
        PolicyEvent::Kibitz {
            lane,
            lines,
            skipped,
        } => (
            "policy/kibitz",
            format_kibitz(lane, *lines, skipped.as_deref()),
        ),
        _ => ("policy/unknown", String::new()),
    }
}

fn with_optional_u64(base: String, prefix: &str, suffix: &str, value: Option<u64>) -> String {
    match value {
        Some(value) => format!("{base}{prefix}{value}{suffix}"),
        None => base,
    }
}

fn format_quota(lane: &str, remaining_fraction: f64, reset_at: Option<u64>) -> String {
    with_optional_u64(
        format!("quota {lane}: {remaining_fraction:.2} remaining"),
        " (reset_at ",
        ")",
        reset_at,
    )
}

fn format_lane_selected(lane: &str, manual: bool, routing: Option<Routing>) -> String {
    let mut text = format!("lane {lane} selected");
    if manual {
        text.push_str(" (manual)");
    }
    if let Some(routing) = routing {
        text.push_str(&format!(" routing {}", routing.name()));
    }
    text
}

fn format_lane_exhausted(lane: &str, until: Option<u64>) -> String {
    with_optional_u64(format!("lane {lane} exhausted"), " until ", "", until)
}

fn format_rewound(to_task: usize, dropped: &[String]) -> String {
    let mut text = format!("rewound to task {to_task}");
    if !dropped.is_empty() {
        text.push_str(&format!(", dropped {}", dropped.join(", ")));
    }
    text
}

fn format_kibitz(lane: &str, lines: Option<usize>, skipped: Option<&str>) -> String {
    let Some(lines) = lines else {
        return format!("kibitz {lane} skipped: {}", skipped.unwrap_or("no lines"));
    };
    format!("kibitz {lane}: {lines} lines")
}

fn format_harness_event(event: &HarnessEvent) -> (&'static str, String) {
    if let Some(formatted) = format_harness_activity(event) {
        return formatted;
    }
    format_harness_metrics(event)
}

fn format_harness_activity(event: &HarnessEvent) -> Option<(&'static str, String)> {
    Some(match event {
        HarnessEvent::Started { model } => ("harness/started", format_started(model.as_deref())),
        HarnessEvent::Session { id } => ("harness/session", format!("session {id}")),
        HarnessEvent::Text { text } => ("harness/text", text.clone()),
        HarnessEvent::Tool { name, detail } => ("harness/tool", format!("tool {name}: {detail}")),
        _ => return None,
    })
}

fn format_harness_metrics(event: &HarnessEvent) -> (&'static str, String) {
    match event {
        HarnessEvent::Blocked { command } => ("harness/blocked", format!("blocked: {command}")),
        HarnessEvent::Usage(usage) => (
            "harness/usage",
            format!("usage: {}", format_usage(usage, None)),
        ),
        HarnessEvent::Quota(quota) => ("harness/quota", format_quota_event(quota)),
        _ => ("harness/unknown", String::new()),
    }
}

fn format_started(model: Option<&str>) -> String {
    match model {
        Some(model) if !model.is_empty() => format!("started model {model}"),
        _ => "started".to_string(),
    }
}

fn format_quota_event(quota: &QuotaEvent) -> String {
    let mut parts = Vec::new();
    for window in &quota.windows {
        let mut item = format!(
            "{} {:.2}",
            tag_name(&window.window),
            window.remaining_fraction
        );
        if let Some(reset) = window.reset_at {
            item.push_str(&format!(" reset_at {reset}"));
        }
        parts.push(item);
    }
    let mut text = format!("quota: {}", parts.join(", "));
    if quota.overage {
        text.push_str(" (overage)");
    }
    text
}

fn format_outcome(outcome: &Outcome) -> (&'static str, String) {
    match outcome {
        Outcome::Done { text, structured } => ("outcome/done", format_done(text, structured)),
        Outcome::Failed {
            kind,
            message,
            reset_at,
        } => ("outcome/failed", format_failure(kind, message, *reset_at)),
    }
}

fn format_done(text: &str, structured: &Option<serde_json::Value>) -> String {
    let mut out = format!("done: {text}");
    if let Some(value) = structured {
        out.push_str(&format!("\nstructured: {value}"));
    }
    out
}

fn format_failure(
    kind: &crate::runner::FailureKind,
    message: &str,
    reset_at: Option<u64>,
) -> String {
    with_optional_u64(
        format!("failed ({}): {message}", tag_name(kind)),
        " (reset_at ",
        ")",
        reset_at,
    )
}

fn format_usage(usage: &Usage, cost_micros: Option<u64>) -> String {
    let mut text = format!(
        "in {} out {} cache_read {} cache_write {}",
        usage.input, usage.output, usage.cache_read, usage.cache_write
    );
    if let Some(cost) = cost_micros.or(usage.cost_micros) {
        text.push_str(&format!(" cost_micros {cost}"));
    }
    text
}

fn tag_name(value: &impl Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn read_bounds(req: &ReadRequest) -> Result<(usize, usize, usize, Vec<Clamp>), String> {
    validate_read_id(&req.id)?;
    let mut clamped = Vec::new();
    let start = read_start(req.start, &mut clamped);
    let end = read_end(req.end, start, &mut clamped)?;
    let max_bytes = read_max_bytes(req.max_bytes, &mut clamped);
    Ok((start, end, max_bytes, clamped))
}

fn read_start(requested: Option<usize>, clamped: &mut Vec<Clamp>) -> usize {
    let start = requested.unwrap_or(1).max(1);
    push_count_clamp(clamped, "start", requested, start, "records");
    start
}

fn read_end(
    requested: Option<usize>,
    start: usize,
    clamped: &mut Vec<Clamp>,
) -> Result<usize, String> {
    if requested.is_some_and(|end| end < start) {
        return Err("read_history: end must be >= start".to_string());
    }
    let requested_end = requested.unwrap_or_else(|| start.saturating_add(DEFAULT_READ_RECORDS - 1));
    let max_end = start.saturating_add(MAX_READ_RECORDS - 1);
    if requested_end > max_end {
        clamped.push(Clamp::count("end", requested_end, max_end, "records"));
    }
    Ok(requested_end.min(max_end))
}

fn read_max_bytes(requested: Option<usize>, clamped: &mut Vec<Clamp>) -> usize {
    let max_bytes = requested
        .unwrap_or(MAX_READ_BYTES)
        .clamp(MIN_READ_BYTES, MAX_READ_BYTES);
    if let Some(requested) = requested
        && requested != max_bytes
    {
        clamped.push(Clamp::bytes("max_bytes", requested, max_bytes));
    }
    max_bytes
}

fn read_target_text(repo: &Path, kind: HistoryKind, id: &str) -> Result<String, String> {
    let path = target_path(repo, kind, id);
    let bytes = match crate::nofollow::read_regular(&path, MAX_HISTORY_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(format!("read_history: no {} {}", kind.as_str(), id));
        }
        Err(error) => return Err(read_cannot(kind, id, error)),
    };
    String::from_utf8(bytes).map_err(|error| read_cannot(kind, id, error))
}

fn read_cannot(kind: HistoryKind, id: &str, error: impl std::fmt::Display) -> String {
    format!(
        "read_history: cannot read {} {}: {error}",
        kind.as_str(),
        id
    )
}

fn select_range(lines: &[ParsedLine], start: usize, end: usize) -> Vec<&ParsedLine> {
    lines
        .iter()
        .filter(|line| line.seq >= start && line.seq <= end)
        .collect()
}

fn fit_budget(selected: &[&ParsedLine], max_bytes: usize) -> (Vec<HistoryRecord>, usize, bool) {
    let mut records = Vec::new();
    let mut used_bytes = 0usize;
    for line in selected {
        let remaining = max_bytes.saturating_sub(used_bytes);
        if line.text.len() <= remaining {
            used_bytes += line.text.len();
            records.push(history_record(line, line.text.clone()));
            continue;
        }
        let text = if records.is_empty() {
            truncate_bytes(&line.text, max_bytes)
        } else {
            return (records, used_bytes, true);
        };
        used_bytes = text.len();
        records.push(history_record(line, text));
        return (records, used_bytes, true);
    }
    (records, used_bytes, false)
}

fn history_record(line: &ParsedLine, text: String) -> HistoryRecord {
    HistoryRecord {
        seq: line.seq,
        ts: line.ts,
        label: line.label.clone(),
        text,
    }
}

fn truncate_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let ellipsis = '…';
    if max_bytes < ellipsis.len_utf8() {
        return String::new();
    }
    let budget = max_bytes - ellipsis.len_utf8();
    let mut end = 0usize;
    for ch in text.chars() {
        let next = end + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let mut out = text[..end].to_string();
    out.push(ellipsis);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Routing;
    use crate::plan::{Plan, Task};
    use crate::runner::{
        FailureKind, HarnessEvent, Outcome, QuotaEvent, QuotaWindow, QuotaWindowReport, Role, Usage,
    };
    use crate::store::{LogRecord, PauseReason, Phase, PolicyEvent, StateEvent, WorktreeHook};
    use crate::turn::Proposal;
    use serde::Serialize;
    use serde_json::{Value, json};
    use std::fs;

    fn session_path(repo: &Path, id: &str) -> PathBuf {
        sessions_root(repo).join(id).join("transcript.jsonl")
    }

    fn run_path(repo: &Path, id: &str) -> PathBuf {
        runs_root(repo).join(id).join("log.jsonl")
    }

    fn write_lines(path: &Path, lines: &[String]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut body = lines.join("\n");
        if !lines.is_empty() {
            body.push('\n');
        }
        fs::write(path, body).unwrap();
    }

    fn jsonl<T: Serialize>(values: &[T]) -> Vec<String> {
        values
            .iter()
            .map(|value| serde_json::to_string(value).unwrap())
            .collect()
    }

    fn owner_record(ts: u64, text: &str) -> TranscriptRecord {
        TranscriptRecord {
            ts,
            entry: TranscriptEntry::Owner {
                text: text.to_string(),
                btw: false,
                remote: false,
            },
        }
    }

    fn owner_line(ts: u64, text: &str) -> String {
        serde_json::to_string(&owner_record(ts, text)).unwrap()
    }

    fn search_req(query: &str) -> SearchRequest {
        SearchRequest {
            query: query.to_string(),
            scope: SearchScope::All,
            id: None,
            case_sensitive: false,
            limit: None,
        }
    }

    fn read_req(kind: HistoryKind, id: &str) -> ReadRequest {
        ReadRequest {
            kind,
            id: id.to_string(),
            start: None,
            end: None,
            max_bytes: None,
        }
    }

    fn log_record(value: Value) -> LogRecord {
        serde_json::from_value(value).unwrap()
    }

    fn formatted_log(value: Value) -> (String, String) {
        render_log(&log_record(value))
    }

    fn assert_text_contains(text: &str, needles: &[&str]) {
        for needle in needles {
            assert!(text.contains(needle), "expected {needle:?} in {text:?}");
        }
    }

    #[test]
    fn kind_and_scope_names_round_trip() {
        for kind in [HistoryKind::Session, HistoryKind::Run] {
            assert_eq!(HistoryKind::parse(kind.as_str()), Some(kind));
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(kind.as_str()));
        }
        for scope in [SearchScope::All, SearchScope::Sessions, SearchScope::Runs] {
            assert_eq!(SearchScope::parse(scope.as_str()), Some(scope));
            assert_eq!(serde_json::to_value(scope).unwrap(), json!(scope.as_str()));
        }
        assert_eq!(HistoryKind::parse("other"), None);
        assert_eq!(SearchScope::parse("other"), None);
    }

    #[test]
    fn search_matches_literal_substrings_not_regex() {
        let repo = tempfile::tempdir().unwrap();
        let lines = vec![owner_line(1, "pattern a.*+?()[]\\b here")];
        write_lines(&session_path(repo.path(), "s1"), &lines);

        let literal = search(repo.path(), &search_req(".*+?()[]\\b")).unwrap();
        assert_eq!(literal.total_matches, 1);
        assert_eq!(literal.hits[0].seq, 1);

        // `a.*b` is a regex that would match `aXXb`, but as a literal it does not.
        let other = vec![owner_line(1, "aXXb")];
        write_lines(&session_path(repo.path(), "s2"), &other);
        let regex_like = search(repo.path(), &search_req("a.*b")).unwrap();
        assert_eq!(regex_like.total_matches, 0);
        assert!(regex_like.hits.is_empty());
    }

    #[test]
    fn search_handles_ascii_and_unicode_case_without_panicking() {
        let repo = tempfile::tempdir().unwrap();
        let lines = vec![
            owner_line(1, "CAFÉ"),
            owner_line(2, "ÉCOLE"),
            owner_line(3, "İSTANBUL"),
            owner_line(4, "ıspanak"),
            owner_line(5, "Istanbul"),
            owner_line(6, "é foo"),
        ];
        write_lines(&session_path(repo.path(), "s1"), &lines);

        for (query, seq) in [
            ("café", 1),
            ("école", 2),
            ("İSTANBUL", 3),
            ("ıspanak", 4),
            ("istanbul", 5),
            ("FOO", 6),
        ] {
            let result = search(repo.path(), &search_req(query)).unwrap();
            assert_eq!(result.total_matches, 1, "{query:?}");
            assert_eq!(result.hits[0].seq, seq, "{query:?}");
        }

        // A match starting after a character whose lowercase expands must map
        // back to the original char index without panicking.
        let after_dotted = search(repo.path(), &search_req("stanbul")).unwrap();
        assert_eq!(after_dotted.total_matches, 2);
        assert_eq!(after_dotted.hits[0].seq, 3);
        assert_eq!(after_dotted.hits[1].seq, 5);

        // Case-insensitive matching of the very characters that change length
        // under lowercasing must not panic.
        let dotted = search(repo.path(), &search_req("İ")).unwrap();
        assert_eq!(dotted.total_matches, 1);
        let dotless = search(repo.path(), &search_req("ı")).unwrap();
        assert_eq!(dotless.total_matches, 1);
    }

    #[test]
    fn search_case_sensitive_keeps_exact_case() {
        let repo = tempfile::tempdir().unwrap();
        let lines = vec![owner_line(1, "Hello CAFÉ")];
        write_lines(&session_path(repo.path(), "s1"), &lines);

        let mut req = search_req("hello");
        req.case_sensitive = true;
        assert_eq!(search(repo.path(), &req).unwrap().total_matches, 0);

        req.query = "Hello".to_string();
        assert_eq!(search(repo.path(), &req).unwrap().total_matches, 1);

        req.query = "café".to_string();
        assert_eq!(search(repo.path(), &req).unwrap().total_matches, 0);

        req.query = "CAFÉ".to_string();
        assert_eq!(search(repo.path(), &req).unwrap().total_matches, 1);
    }

    #[test]
    fn search_filters_by_scope_and_id() {
        let repo = tempfile::tempdir().unwrap();
        write_lines(
            &session_path(repo.path(), "s1"),
            &[owner_line(1, "needle session")],
        );
        write_lines(
            &run_path(repo.path(), "r1"),
            &[serde_json::to_string(&json!({
                "ts": 1,
                "kind": "state",
                "data": { "type": "failed", "message": "needle run" }
            }))
            .unwrap()],
        );

        let all = search(repo.path(), &search_req("needle")).unwrap();
        assert_eq!(all.total_matches, 2);
        assert_eq!(all.hits.len(), 2);

        let mut req = search_req("needle");
        req.scope = SearchScope::Sessions;
        let sessions = search(repo.path(), &req).unwrap();
        assert_eq!(sessions.total_matches, 1);
        assert_eq!(sessions.hits[0].kind, HistoryKind::Session);

        req.scope = SearchScope::Runs;
        let runs = search(repo.path(), &req).unwrap();
        assert_eq!(runs.total_matches, 1);
        assert_eq!(runs.hits[0].kind, HistoryKind::Run);

        let mut by_id = search_req("needle");
        by_id.id = Some("s1".to_string());
        let session_only = search(repo.path(), &by_id).unwrap();
        assert_eq!(session_only.total_matches, 1);
        assert_eq!(session_only.hits[0].kind, HistoryKind::Session);

        by_id.scope = SearchScope::Runs;
        let wrong_scope = search(repo.path(), &by_id).unwrap();
        assert_eq!(wrong_scope.total_matches, 0);
        assert_eq!(wrong_scope.scanned_files, 0);

        let mut run_only = search_req("needle");
        run_only.id = Some("r1".to_string());
        let run_result = search(repo.path(), &run_only).unwrap();
        assert_eq!(run_result.total_matches, 1);
        assert_eq!(run_result.hits[0].kind, HistoryKind::Run);

        let mut missing = search_req("needle");
        missing.id = Some("s-missing".to_string());
        let missing_result = search(repo.path(), &missing).unwrap();
        assert_eq!(missing_result.total_matches, 0);
        assert_eq!(missing_result.scanned_files, 0);
        assert_eq!(missing_result.skipped_files, 0);
    }

    #[test]
    fn search_orders_newest_ids_first_and_records_in_seq_order() {
        let repo = tempfile::tempdir().unwrap();
        let ids = [
            ("20260101-000000-aaaa", HistoryKind::Session),
            ("20260103-000000-cccc", HistoryKind::Session),
            ("20260102-000000-bbbb", HistoryKind::Run),
            ("20260104-000000-dddd", HistoryKind::Run),
        ];
        for (id, kind) in ids {
            let lines = match kind {
                HistoryKind::Session => {
                    let mut lines = vec![owner_line(1, "shared")];
                    if id.contains("cccc") {
                        lines.push(owner_line(2, "shared again"));
                    }
                    lines
                }
                HistoryKind::Run => vec![
                    serde_json::to_string(&json!({
                        "ts": 1,
                        "kind": "state",
                        "data": { "type": "failed", "message": "shared" }
                    }))
                    .unwrap(),
                ],
            };
            let path = match kind {
                HistoryKind::Session => session_path(repo.path(), id),
                HistoryKind::Run => run_path(repo.path(), id),
            };
            write_lines(&path, &lines);
        }

        let result = search(repo.path(), &search_req("shared")).unwrap();
        let order: Vec<(&str, usize)> = result
            .hits
            .iter()
            .map(|hit| (hit.id.as_str(), hit.seq))
            .collect();
        assert_eq!(
            order,
            [
                ("20260104-000000-dddd", 1),
                ("20260103-000000-cccc", 1),
                ("20260103-000000-cccc", 2),
                ("20260102-000000-bbbb", 1),
                ("20260101-000000-aaaa", 1),
            ]
        );
    }

    #[test]
    fn search_and_read_refuse_empty_queries_and_unsafe_ids() {
        let repo = tempfile::tempdir().unwrap();
        for query in ["", "   \n\t"] {
            assert_eq!(
                search(repo.path(), &search_req(query)).unwrap_err(),
                "search_history: give a non-empty query"
            );
        }

        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(!is_safe_id(bad), "{bad:?}");
            let mut search_request = search_req("x");
            search_request.id = Some(bad.to_string());
            assert_eq!(
                search(repo.path(), &search_request).unwrap_err(),
                "search_history: id must be a session or run id",
                "{bad:?}"
            );
            let read_request = read_req(HistoryKind::Session, bad);
            assert_eq!(
                read(repo.path(), &read_request).unwrap_err(),
                "read_history: id must be a session or run id",
                "{bad:?}"
            );
        }

        for good in ["s1", "20260101-000000-abcd", "with space", "é"] {
            assert!(is_safe_id(good), "{good:?}");
        }
    }

    #[test]
    fn malformed_jsonl_lines_are_skipped_but_seq_stays_aligned() {
        let repo = tempfile::tempdir().unwrap();
        let lines = vec![
            owner_line(1, "target first"),
            "{not valid json".to_string(),
            owner_line(3, "target third"),
            "   ".to_string(),
            owner_line(5, "other"),
        ];
        write_lines(&session_path(repo.path(), "s1"), &lines);

        let result = search(repo.path(), &search_req("target")).unwrap();
        assert_eq!(result.total_matches, 2);
        assert_eq!(result.scanned_files, 1);
        assert_eq!(result.skipped_files, 0);
        assert_eq!(result.hits[0].seq, 1);
        assert_eq!(result.hits[1].seq, 3);

        let read_result = read(repo.path(), &read_req(HistoryKind::Session, "s1")).unwrap();
        assert_eq!(read_result.total_records, 4);
        assert_eq!(read_result.records.len(), 3);
        assert_eq!(
            read_result
                .records
                .iter()
                .map(|record| record.seq)
                .collect::<Vec<_>>(),
            [1, 3, 4]
        );
        assert_eq!(read_result.end, Some(4));
        assert!(!read_result.has_more);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_skipped_by_search_and_refused_by_read() {
        use std::os::unix::fs::symlink;

        let repo = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("outside.jsonl");
        fs::write(&target, format!("{}\n", owner_line(1, "needle outside"))).unwrap();
        let dir = sessions_root(repo.path()).join("linked");
        fs::create_dir_all(&dir).unwrap();
        symlink(&target, dir.join("transcript.jsonl")).unwrap();

        let result = search(repo.path(), &search_req("needle")).unwrap();
        assert!(result.hits.is_empty());
        assert_eq!(result.scanned_files, 0);
        assert_eq!(result.skipped_files, 1);

        let error = read(repo.path(), &read_req(HistoryKind::Session, "linked")).unwrap_err();
        assert!(
            error.starts_with("read_history: cannot read session linked:"),
            "{error}"
        );

        // A linked title file is not followed either; the transcript still reads.
        write_lines(
            &session_path(repo.path(), "s2"),
            &[owner_line(1, "needle inside")],
        );
        let title_target = outside.path().join("title.txt");
        fs::write(&title_target, "evil title").unwrap();
        symlink(
            &title_target,
            sessions_root(repo.path()).join("s2").join("title.txt"),
        )
        .unwrap();
        let titled = search(repo.path(), &search_req("needle")).unwrap();
        assert_eq!(titled.hits.len(), 1);
        assert_eq!(titled.hits[0].title, None);
    }

    #[test]
    fn search_clamps_limit_and_reports_total_matches() {
        let repo = tempfile::tempdir().unwrap();
        let lines: Vec<String> = (0..110)
            .map(|index| owner_line(index as u64 + 1, &format!("needle {index}")))
            .collect();
        write_lines(&session_path(repo.path(), "s1"), &lines);

        let default = search(repo.path(), &search_req("needle")).unwrap();
        assert_eq!(default.hits.len(), DEFAULT_SEARCH_LIMIT);
        assert_eq!(default.total_matches, 110);
        assert!(default.truncated);
        assert!(default.clamped.is_empty());

        let mut req = search_req("needle");
        req.limit = Some(2);
        let small = search(repo.path(), &req).unwrap();
        assert_eq!(small.hits.len(), 2);
        assert_eq!(small.total_matches, 110);
        assert!(small.truncated);
        assert!(small.clamped.is_empty());

        req.limit = Some(0);
        let zero = search(repo.path(), &req).unwrap();
        assert_eq!(zero.hits.len(), 1);
        assert!(zero.truncated);
        assert_eq!(zero.clamped, [Clamp::count("limit", 0, 1, "hits")]);

        req.limit = Some(500);
        let huge = search(repo.path(), &req).unwrap();
        assert_eq!(huge.hits.len(), MAX_SEARCH_LIMIT);
        assert_eq!(huge.total_matches, 110);
        assert!(huge.truncated);
        assert_eq!(
            huge.clamped,
            [Clamp::count("limit", 500, MAX_SEARCH_LIMIT, "hits")]
        );
    }

    #[test]
    fn search_hit_oneline_snippet_and_title_fields() {
        let repo = tempfile::tempdir().unwrap();
        let long_text = format!("{}NEEDLE{}", "a".repeat(200), "b".repeat(200));
        let lines = vec![
            owner_line(7, "the quick brown fox"),
            owner_line(8, "line\n\n  target \t here"),
            owner_line(9, &long_text),
        ];
        write_lines(&session_path(repo.path(), "s1"), &lines);
        let session_dir = sessions_root(repo.path()).join("s1");
        fs::write(session_dir.join("title.txt"), "  My \n Session  ").unwrap();

        let quick = search(
            repo.path(),
            &SearchRequest {
                query: "brown".to_string(),
                scope: SearchScope::All,
                id: None,
                case_sensitive: false,
                limit: None,
            },
        )
        .unwrap();
        let hit = &quick.hits[0];
        assert_eq!(hit.kind, HistoryKind::Session);
        assert_eq!(hit.id, "s1");
        assert_eq!(hit.seq, 1);
        assert_eq!(hit.ts, 7);
        assert_eq!(hit.label, "owner");
        assert_eq!(hit.title.as_deref(), Some("My Session"));
        assert_eq!(hit.snippet, "the quick brown fox");
        assert_eq!(hit.oneline, "session s1#1 [owner] the quick brown fox");

        let collapsed = search(repo.path(), &search_req("target")).unwrap();
        assert_eq!(collapsed.hits[0].snippet, "line target here");
        assert_eq!(collapsed.hits[0].seq, 2);

        let long = search(repo.path(), &search_req("NEEDLE")).unwrap();
        assert_eq!(long.hits[0].seq, 3);
        let snippet = &long.hits[0].snippet;
        assert!(snippet.contains("NEEDLE"));
        assert!(snippet.starts_with('…'));
        assert!(snippet.ends_with('…'));
        assert!(snippet.chars().count() <= SNIPPET_CHARS);
    }

    #[test]
    fn read_bounds_clamp_and_validate_ranges() {
        let repo = tempfile::tempdir().unwrap();
        let lines: Vec<String> = (0..130)
            .map(|index| owner_line(index as u64 + 1, &format!("record {index}")))
            .collect();
        write_lines(&session_path(repo.path(), "s1"), &lines);

        let default = read(repo.path(), &read_req(HistoryKind::Session, "s1")).unwrap();
        assert_eq!(default.start, 1);
        assert_eq!(default.end, Some(DEFAULT_READ_RECORDS));
        assert_eq!(default.records.len(), DEFAULT_READ_RECORDS);
        assert_eq!(default.total_records, 130);
        assert!(default.has_more);
        assert!(!default.truncated);
        assert!(default.clamped.is_empty());

        let mut req = read_req(HistoryKind::Session, "s1");
        req.start = Some(0);
        let zero_start = read(repo.path(), &req).unwrap();
        assert_eq!(zero_start.start, 1);
        assert_eq!(zero_start.records[0].seq, 1);
        assert_eq!(zero_start.clamped, [Clamp::count("start", 0, 1, "records")]);

        let mut bad_end = read_req(HistoryKind::Session, "s1");
        bad_end.end = Some(0);
        assert_eq!(
            read(repo.path(), &bad_end).unwrap_err(),
            "read_history: end must be >= start"
        );
        bad_end.start = Some(5);
        bad_end.end = Some(2);
        assert_eq!(
            read(repo.path(), &bad_end).unwrap_err(),
            "read_history: end must be >= start"
        );

        let mut big_end = read_req(HistoryKind::Session, "s1");
        big_end.start = Some(5);
        big_end.end = Some(500);
        let clamped_end = read(repo.path(), &big_end).unwrap();
        assert_eq!(clamped_end.start, 5);
        assert_eq!(clamped_end.end, Some(104));
        assert_eq!(clamped_end.records.len(), MAX_READ_RECORDS);
        assert_eq!(
            clamped_end.clamped,
            [Clamp::count("end", 500, 104, "records")]
        );

        let mut small_bytes = read_req(HistoryKind::Session, "s1");
        small_bytes.start = Some(1);
        small_bytes.end = Some(2);
        small_bytes.max_bytes = Some(10);
        let clamped_small = read(repo.path(), &small_bytes).unwrap();
        assert_eq!(
            clamped_small.clamped,
            [Clamp::bytes("max_bytes", 10, MIN_READ_BYTES)]
        );

        let mut big_bytes = read_req(HistoryKind::Session, "s1");
        big_bytes.start = Some(1);
        big_bytes.end = Some(2);
        big_bytes.max_bytes = Some(100_000);
        let clamped_big = read(repo.path(), &big_bytes).unwrap();
        assert_eq!(
            clamped_big.clamped,
            [Clamp::bytes("max_bytes", 100_000, MAX_READ_BYTES)]
        );
    }

    #[test]
    fn read_enforces_byte_budget_across_multiple_records() {
        let repo = tempfile::tempdir().unwrap();
        let lines = vec![
            owner_line(1, &"a".repeat(100)),
            owner_line(2, &"b".repeat(100)),
            owner_line(3, &"c".repeat(100)),
        ];
        write_lines(&session_path(repo.path(), "s1"), &lines);

        let mut req = read_req(HistoryKind::Session, "s1");
        req.max_bytes = Some(MIN_READ_BYTES);
        let result = read(repo.path(), &req).unwrap();

        assert_eq!(result.records.len(), 2);
        assert_eq!(result.records[0].seq, 1);
        assert_eq!(result.records[1].seq, 2);
        assert_eq!(result.records[0].text.len(), 100);
        assert_eq!(result.end, Some(2));
        assert_eq!(result.total_records, 3);
        assert!(result.truncated);
        assert!(result.has_more);
        assert_eq!(result.clamped, [Clamp::bytes("content", 300, 200)]);
    }

    #[test]
    fn read_truncates_an_oversized_first_record_on_a_char_boundary() {
        let repo = tempfile::tempdir().unwrap();
        let lines = vec![owner_line(1, &"é".repeat(300))];
        write_lines(&session_path(repo.path(), "s1"), &lines);

        let mut req = read_req(HistoryKind::Session, "s1");
        req.max_bytes = Some(MIN_READ_BYTES);
        let result = read(repo.path(), &req).unwrap();

        assert_eq!(result.records.len(), 1);
        let text = &result.records[0].text;
        assert!(text.len() <= MIN_READ_BYTES, "{}", text.len());
        assert!(text.ends_with('…'));
        assert!(result.truncated);
        assert!(result.has_more);
        assert_eq!(result.end, Some(1));
        assert_eq!(result.clamped, [Clamp::bytes("content", 600, text.len())]);
    }

    #[test]
    fn truncate_bytes_handles_tiny_budgets_and_multibyte_text() {
        assert_eq!(truncate_bytes("hello", 5), "hello");
        assert_eq!(truncate_bytes("hello", 4), "h…");
        assert_eq!(truncate_bytes("ééé", 3), "…");
        assert_eq!(truncate_bytes("ééé", 2), "");
        assert_eq!(truncate_bytes("ééé", 5), "é…");
    }

    #[test]
    fn search_and_read_load_session_and_run_titles() {
        let repo = tempfile::tempdir().unwrap();
        write_lines(
            &session_path(repo.path(), "s1"),
            &[owner_line(1, "find the session")],
        );
        let session_dir = sessions_root(repo.path()).join("s1");
        fs::write(session_dir.join("title.txt"), "  Refactor \n parser  ").unwrap();

        let session_hit = search(repo.path(), &search_req("find")).unwrap();
        assert_eq!(
            session_hit.hits[0].title.as_deref(),
            Some("Refactor parser")
        );
        let session_read = read(repo.path(), &read_req(HistoryKind::Session, "s1")).unwrap();
        assert_eq!(session_read.title.as_deref(), Some("Refactor parser"));

        fs::write(session_dir.join("title.txt"), "  \u{200B} \n ").unwrap();
        let blank = search(repo.path(), &search_req("find")).unwrap();
        assert_eq!(blank.hits[0].title, None);

        let goal = "  Fix\n the bug  ";
        let long_goal = "ğ".repeat(100);
        write_lines(
            &run_path(repo.path(), "r1"),
            &[
                serde_json::to_string(&json!({
                    "ts": 1,
                    "kind": "state",
                    "data": {
                        "type": "run",
                        "run_id": "r1",
                        "goal": goal,
                        "branch": "main"
                    }
                }))
                .unwrap(),
                serde_json::to_string(&json!({
                    "ts": 2,
                    "kind": "harness",
                    "data": { "type": "text", "text": "find the run" }
                }))
                .unwrap(),
            ],
        );
        let run_hit = search(repo.path(), &search_req("find the run")).unwrap();
        assert_eq!(run_hit.hits[0].title.as_deref(), Some("Fix the bug"));
        let run_read = read(repo.path(), &read_req(HistoryKind::Run, "r1")).unwrap();
        assert_eq!(run_read.title.as_deref(), Some("Fix the bug"));

        write_lines(
            &run_path(repo.path(), "r2"),
            &[
                serde_json::to_string(&json!({
                    "ts": 1,
                    "kind": "state",
                    "data": {
                        "type": "run",
                        "run_id": "r2",
                        "goal": long_goal,
                        "branch": "main"
                    }
                }))
                .unwrap(),
                serde_json::to_string(&json!({
                    "ts": 2,
                    "kind": "harness",
                    "data": { "type": "text", "text": "find long" }
                }))
                .unwrap(),
            ],
        );
        let clipped = read(repo.path(), &read_req(HistoryKind::Run, "r2")).unwrap();
        assert_eq!(
            clipped.title.as_deref(),
            Some("ğ".repeat(RUN_TITLE_CHARS).as_str())
        );

        write_lines(
            &run_path(repo.path(), "r3"),
            &[serde_json::to_string(&json!({
                "ts": 1,
                "kind": "harness",
                "data": { "type": "text", "text": "find without run goal" }
            }))
            .unwrap()],
        );
        let untitled = read(repo.path(), &read_req(HistoryKind::Run, "r3")).unwrap();
        assert_eq!(untitled.title, None);
    }

    #[test]
    fn transcript_entries_format_labels_and_planner_proposals() {
        let repo = tempfile::tempdir().unwrap();
        let proposal = Proposal {
            goal: "Ship the feature".to_string(),
            plan: Plan {
                branch: None,
                tasks: vec![Task {
                    id: "t1".to_string(),
                    title: "Edit the parser".to_string(),
                    instructions: "Change src/parser.rs".to_string(),
                    acceptance: vec!["Tests pass".to_string(), "Docs updated".to_string()],
                    lane: None,
                    from_owner: false,
                }],
            },
        };
        let records = [
            TranscriptRecord {
                ts: 1,
                entry: TranscriptEntry::Planner {
                    text: "Here is my proposal".to_string(),
                    plan: Some(proposal),
                    btw: true,
                },
            },
            TranscriptRecord {
                ts: 2,
                entry: TranscriptEntry::Owner {
                    text: "owner aside".to_string(),
                    btw: true,
                    remote: false,
                },
            },
            TranscriptRecord {
                ts: 3,
                entry: TranscriptEntry::Run {
                    run: "r1".to_string(),
                    from_owner: true,
                    lead: true,
                },
            },
            TranscriptRecord {
                ts: 4,
                entry: TranscriptEntry::System {
                    text: "system note".to_string(),
                },
            },
        ];
        write_lines(&session_path(repo.path(), "s1"), &jsonl(&records));

        let result = read(
            repo.path(),
            &ReadRequest {
                kind: HistoryKind::Session,
                id: "s1".to_string(),
                start: Some(1),
                end: Some(10),
                max_bytes: Some(MAX_READ_BYTES),
            },
        )
        .unwrap();
        assert_eq!(result.records.len(), 4);

        let planner = &result.records[0];
        assert_eq!(planner.seq, 1);
        assert_eq!(planner.ts, 1);
        assert_eq!(planner.label, "planner (btw)");
        assert_text_contains(
            &planner.text,
            &[
                "Here is my proposal",
                "goal: Ship the feature",
                "task t1: Edit the parser",
                "instructions: Change src/parser.rs",
                "acceptance: Tests pass; Docs updated",
            ],
        );
        assert_eq!(result.records[1].label, "owner (btw)");
        assert_eq!(result.records[1].text, "owner aside");
        assert_eq!(result.records[2].label, "run");
        assert_eq!(result.records[2].text, "run r1 (lead) (from_owner)");
        assert_eq!(result.records[3].label, "system");
        assert_eq!(result.records[3].text, "system note");

        let found = search(repo.path(), &search_req("parser.rs")).unwrap();
        assert_eq!(found.hits[0].label, "planner (btw)");
        assert_eq!(found.hits[0].seq, 1);
    }

    #[test]
    fn formats_every_state_event_variant_with_record_tags() {
        let cases: Vec<(Value, &str, Vec<&str>)> = vec![
            (
                json!({"ts":1,"task":1,"attempt":2,"lane":"claude","kind":"state","data":{"type":"run","run_id":"r1","goal":"ship it","branch":"main"}}),
                "state/run [t1 #2 claude]",
                vec!["run r1", "ship it", "main"],
            ),
            (
                json!({"ts":1,"kind":"state","data":{"type":"plan","tasks":2,"titles":["one","two"]}}),
                "state/plan",
                vec!["plan: 2 tasks", "one; two"],
            ),
            (
                json!({"ts":1,"kind":"state","data":{"type":"phase","phase":"executing"}}),
                "state/phase",
                vec!["phase: executing"],
            ),
            (
                json!({"ts":1,"task":3,"kind":"state","data":{"type":"verdict","verdict":"revise","summary":"Needs tests","issues":[{"file":"a.rs","note":"add a test"}]}}),
                "state/verdict [t3]",
                vec!["verdict revise: Needs tests", "a.rs: add a test"],
            ),
            (
                json!({"ts":1,"attempt":4,"kind":"state","data":{"type":"check","command":"cargo test","passed":false,"exit_code":1,"tail":"boom"}}),
                "state/check [#4]",
                vec!["check failed: cargo test (exit 1): boom"],
            ),
            (
                json!({"ts":1,"lane":"w1","kind":"state","data":{"type":"worktree","hook":"on_create","command":"npm ci","passed":true,"exit_code":0,"tail":""}}),
                "state/worktree [w1]",
                vec!["worktree on_create passed: npm ci (exit 0)"],
            ),
            (
                json!({"ts":1,"kind":"state","data":{"type":"job_usage","lane":"w1","role":"worker","usage":{"input":10,"output":20,"cache_read":3,"cache_write":4,"cost_micros":null},"cost_micros":500,"elapsed_ms":1500}}),
                "state/job_usage",
                vec![
                    "job usage w1 worker",
                    "in 10 out 20",
                    "cache_read 3",
                    "cost_micros 500",
                    "(1500 ms)",
                ],
            ),
            (
                json!({"ts":1,"kind":"state","data":{"type":"commit","hash":"abc123","title":"Add thing"}}),
                "state/commit",
                vec!["commit abc123: Add thing"],
            ),
            (
                json!({"ts":1,"kind":"state","data":{"type":"paused","reason":"quota","message":"out of quota"}}),
                "state/paused",
                vec!["paused quota: out of quota"],
            ),
            (
                json!({"ts":1,"kind":"state","data":{"type":"done","branch":"onerig/r1"}}),
                "state/done",
                vec!["done on onerig/r1"],
            ),
            (
                json!({"ts":1,"kind":"state","data":{"type":"failed","message":"boom"}}),
                "state/failed",
                vec!["failed: boom"],
            ),
        ];

        for (value, expected_label, needles) in cases {
            let (label, text) = formatted_log(value);
            assert_eq!(label, expected_label);
            assert_text_contains(&text, &needles);
        }
    }

    #[test]
    fn formats_every_policy_event_variant() {
        let cases: Vec<(Value, &str, Vec<&str>)> = vec![
            (
                json!({"ts":1,"kind":"policy","data":{"type":"quota","lane":"claude","remaining_fraction":0.5,"reset_at":123}}),
                "policy/quota",
                vec!["quota claude: 0.50 remaining", "(reset_at 123)"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"probe","lane":"claude","ok":true,"message":"ready"}}),
                "policy/probe",
                vec!["probe claude ok: ready"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"lane_selected","lane":"w2","manual":false,"routing":"smart"}}),
                "policy/lane_selected",
                vec!["lane w2 selected", "routing smart"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"lane_exhausted","lane":"w1","until":999}}),
                "policy/lane_exhausted",
                vec!["lane w1 exhausted until 999"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"lane_skipped","lane":"w1"}}),
                "policy/lane_skipped",
                vec!["lane w1 skipped"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"handover","path":"/tmp/h.md"}}),
                "policy/handover",
                vec!["handover /tmp/h.md"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"resumed","lane":"claude","session":"ses_1"}}),
                "policy/resumed",
                vec!["resumed claude session ses_1"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"memory","message":"updated"}}),
                "policy/memory",
                vec!["memory: updated"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"rewound","to_task":2,"dropped":["a","b"]}}),
                "policy/rewound",
                vec!["rewound to task 2, dropped a, b"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"own_branch","branch":"onerig/r1","reason":"dirty"}}),
                "policy/own_branch",
                vec!["own branch onerig/r1: dirty"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"kibitz","lane":"w1","lines":4}}),
                "policy/kibitz",
                vec!["kibitz w1: 4 lines"],
            ),
            (
                json!({"ts":1,"kind":"policy","data":{"type":"kibitz","lane":"w1","skipped":"off"}}),
                "policy/kibitz",
                vec!["kibitz w1 skipped: off"],
            ),
        ];

        for (value, expected_label, needles) in cases {
            let (label, text) = formatted_log(value);
            assert_eq!(label, expected_label);
            assert_text_contains(&text, &needles);
        }
    }

    #[test]
    fn formats_every_harness_event_and_outcome_variant() {
        let cases: Vec<(Value, &str, Vec<&str>)> = vec![
            (
                json!({"ts":1,"kind":"harness","data":{"type":"started","model":"claude-opus"}}),
                "harness/started",
                vec!["started model claude-opus"],
            ),
            (
                json!({"ts":1,"kind":"harness","data":{"type":"started","model":null}}),
                "harness/started",
                vec!["started"],
            ),
            (
                json!({"ts":1,"kind":"harness","data":{"type":"session","id":"ses_1"}}),
                "harness/session",
                vec!["session ses_1"],
            ),
            (
                json!({"ts":1,"kind":"harness","data":{"type":"text","text":"hello world"}}),
                "harness/text",
                vec!["hello world"],
            ),
            (
                json!({"ts":1,"kind":"harness","data":{"type":"tool","name":"edit","detail":"src/lib.rs"}}),
                "harness/tool",
                vec!["tool edit: src/lib.rs"],
            ),
            (
                json!({"ts":1,"kind":"harness","data":{"type":"blocked","command":"git push"}}),
                "harness/blocked",
                vec!["blocked: git push"],
            ),
            (
                json!({"ts":1,"kind":"harness","data":{"type":"usage","input":1,"output":2,"cache_read":3,"cache_write":4,"cost_micros":null}}),
                "harness/usage",
                vec!["usage: in 1 out 2 cache_read 3 cache_write 4"],
            ),
            (
                json!({"ts":1,"kind":"harness","data":{"type":"quota","windows":[{"window":"five_hour","remaining_fraction":0.25,"reset_at":100},{"window":"seven_day","remaining_fraction":0.5,"reset_at":null}],"overage":true}}),
                "harness/quota",
                vec![
                    "quota: five_hour 0.25 reset_at 100",
                    "seven_day 0.50",
                    "(overage)",
                ],
            ),
            (
                json!({"ts":1,"kind":"outcome","data":{"type":"done","text":"finished","structured":{"ok":true}}}),
                "outcome/done",
                vec!["done: finished", "structured:", "\"ok\":true"],
            ),
            (
                json!({"ts":1,"kind":"outcome","data":{"type":"failed","kind":"quota","message":"limit","reset_at":555}}),
                "outcome/failed",
                vec!["failed (quota): limit", "(reset_at 555)"],
            ),
        ];

        for (value, expected_label, needles) in cases {
            let (label, text) = formatted_log(value);
            assert_eq!(label, expected_label);
            assert_text_contains(&text, &needles);
        }
    }

    #[test]
    fn direct_event_formatters_cover_all_variants() {
        let state_cases: Vec<StateEvent> = vec![
            StateEvent::Run {
                run_id: "r1".into(),
                goal: "g".into(),
                branch: "b".into(),
            },
            StateEvent::Plan {
                tasks: 1,
                titles: vec![],
            },
            StateEvent::Phase {
                phase: Phase::Reviewing,
            },
            StateEvent::Verdict {
                verdict: VerdictKind::Approve,
                summary: "ok".into(),
                issues: vec![],
            },
            StateEvent::Check {
                command: "true".into(),
                passed: true,
                exit_code: Some(0),
                tail: String::new(),
            },
            StateEvent::Worktree {
                hook: WorktreeHook::OnFinish,
                command: "clean".into(),
                passed: true,
                exit_code: None,
                tail: String::new(),
            },
            StateEvent::JobUsage {
                lane: "w1".into(),
                role: Role::Worker,
                usage: Usage::default(),
                cost_micros: None,
                elapsed_ms: None,
            },
            StateEvent::Commit {
                hash: "abc".into(),
                title: "t".into(),
            },
            StateEvent::Paused {
                reason: PauseReason::Auth,
                message: "login".into(),
            },
            StateEvent::Done {
                branch: "main".into(),
            },
            StateEvent::Failed {
                message: "bad".into(),
            },
        ];
        for event in &state_cases {
            let (label, text) = format_state_event(event);
            assert!(label.starts_with("state/"));
            assert!(!text.is_empty(), "{label}");
        }

        let routing = Routing::Pace;
        let policy_cases: Vec<PolicyEvent> = vec![
            PolicyEvent::Quota {
                lane: "w1".into(),
                remaining_fraction: 0.4,
                reset_at: None,
            },
            PolicyEvent::Probe {
                lane: "w1".into(),
                ok: false,
                message: "missing".into(),
            },
            PolicyEvent::LaneSelected {
                lane: "w1".into(),
                manual: true,
                routing: Some(routing),
            },
            PolicyEvent::LaneExhausted {
                lane: "w1".into(),
                until: None,
            },
            PolicyEvent::LaneSkipped { lane: "w1".into() },
            PolicyEvent::Handover {
                path: PathBuf::from("/tmp/h"),
            },
            PolicyEvent::Resumed {
                lane: "w1".into(),
                session: "s".into(),
            },
            PolicyEvent::Memory {
                message: "m".into(),
            },
            PolicyEvent::Rewound {
                to_task: 1,
                dropped: vec![],
            },
            PolicyEvent::OwnBranch {
                branch: "b".into(),
                reason: "r".into(),
            },
            PolicyEvent::Kibitz {
                lane: "w1".into(),
                lines: None,
                skipped: None,
            },
        ];
        for event in &policy_cases {
            let (label, text) = format_policy_event(event);
            assert!(label.starts_with("policy/"));
            assert!(!text.is_empty(), "{label}");
        }

        let harness_cases: Vec<HarnessEvent> = vec![
            HarnessEvent::Started { model: None },
            HarnessEvent::Session { id: "s".into() },
            HarnessEvent::Text { text: "t".into() },
            HarnessEvent::Tool {
                name: "n".into(),
                detail: "d".into(),
            },
            HarnessEvent::Blocked {
                command: "c".into(),
            },
            HarnessEvent::Usage(Usage::default()),
            HarnessEvent::Quota(QuotaEvent {
                windows: vec![QuotaWindowReport {
                    window: QuotaWindow::ThirtyDay,
                    remaining_fraction: 1.0,
                    reset_at: None,
                }],
                overage: false,
            }),
        ];
        for event in &harness_cases {
            let (label, text) = format_harness_event(event);
            assert!(label.starts_with("harness/"));
            assert!(!text.is_empty(), "{label}");
        }

        let outcome_cases: Vec<Outcome> = vec![
            Outcome::Done {
                text: "done".into(),
                structured: None,
            },
            Outcome::Failed {
                kind: FailureKind::ContextOverflow,
                message: "too long".into(),
                reset_at: None,
            },
        ];
        for outcome in &outcome_cases {
            let (label, text) = format_outcome(outcome);
            assert!(label.starts_with("outcome/"));
            assert!(!text.is_empty(), "{label}");
        }
    }

    #[test]
    fn read_and_search_report_missing_targets() {
        let repo = tempfile::tempdir().unwrap();
        let error = read(repo.path(), &read_req(HistoryKind::Session, "missing")).unwrap_err();
        assert_eq!(error, "read_history: no session missing");

        let error = read(repo.path(), &read_req(HistoryKind::Run, "missing")).unwrap_err();
        assert_eq!(error, "read_history: no run missing");

        // Invalid UTF-8 is refused by read and skipped by search.
        let path = run_path(repo.path(), "badutf8");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, [0xff, 0xfe, b'\n']).unwrap();
        let error = read(repo.path(), &read_req(HistoryKind::Run, "badutf8")).unwrap_err();
        assert!(
            error.starts_with("read_history: cannot read run badutf8:"),
            "{error}"
        );
        let result = search(repo.path(), &search_req("x")).unwrap();
        assert_eq!(result.scanned_files, 0);
        assert_eq!(result.skipped_files, 1);
    }
}
