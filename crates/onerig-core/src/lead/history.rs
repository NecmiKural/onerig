//! The `search_history` and `read_history` lead tools: read-only literal
//! search and bounded range reads across past sessions and runs.

use std::path::Path;

use serde_json::{Value, json};

use crate::history::{self, ReadRequest, SearchRequest};
use crate::mcp::{Clamp, attach_clamp};

/// Searches past sessions and runs for a literal substring.
pub(super) fn search_history(repo: &Path, req: &SearchRequest) -> Result<Value, String> {
    let result = history::search(repo, req)?;
    let has_hits = !result.hits.is_empty();
    let mut out = json!({
        "query": result.query,
        "scope": result.scope,
        "case_sensitive": result.case_sensitive,
        "hits": result.hits,
        "total_matches": result.total_matches,
        "scanned_files": result.scanned_files,
        "skipped_files": result.skipped_files,
        "truncated": result.truncated,
    });
    if has_hits {
        out["hint"] =
            json!("use read_history(kind, id, start, end) to inspect records around a hit");
    }
    attach_clamps(&mut out, result.clamped);
    Ok(out)
}

/// Reads a bounded 1-based record range from one transcript or run log.
pub(super) fn read_history(repo: &Path, req: &ReadRequest) -> Result<Value, String> {
    let result = history::read(repo, req)?;
    let mut out = json!({
        "kind": result.kind,
        "id": result.id,
        "start": result.start,
        "end": result.end,
        "total_records": result.total_records,
        "records": result.records,
        "has_more": result.has_more,
        "truncated": result.truncated,
    });
    if let Some(title) = result.title {
        out["title"] = json!(title);
    }
    attach_clamps(&mut out, result.clamped);
    Ok(out)
}

fn attach_clamps(out: &mut Value, clamps: Vec<Clamp>) {
    for clamp in clamps {
        attach_clamp(out, Some(clamp));
    }
}
