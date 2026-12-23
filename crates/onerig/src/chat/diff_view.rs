//! The `/diff` card: the run's patch as a scrollable modal with a line-number
//! gutter and tinted add/remove rows (inspiration note
//! `docs/designs/inspirations/opentui-opencode-pi.md` section 4 item 4).

use serde::Serialize;

/// What a row of the card is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    /// `diff --git …`: the start of one file's patch.
    File,
    /// `index`, `---`, `+++`, modes and other patch headers.
    Meta,
    Hunk,
    Added,
    Removed,
    Context,
    /// A note the card adds (no changes, a clip notice).
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    /// The old (removed) or new (added/context) line number in the file.
    pub number: Option<usize>,
    pub text: String,
}

impl DiffLine {
    pub fn new(kind: DiffLineKind, text: impl Into<String>) -> DiffLine {
        DiffLine {
            kind,
            number: None,
            text: text.into(),
        }
    }

    pub fn meta(text: impl Into<String>) -> DiffLine {
        DiffLine::new(DiffLineKind::Meta, text)
    }

    pub fn note(text: impl Into<String>) -> DiffLine {
        DiffLine::new(DiffLineKind::Note, text)
    }
}

/// The patch rows of the card, scrolled from the top.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffView {
    pub title: String,
    pub lines: Vec<DiffLine>,
    #[serde(skip)]
    pub scroll: usize,
}

impl DiffView {
    pub fn new(title: impl Into<String>, lines: Vec<DiffLine>) -> DiffView {
        DiffView {
            title: title.into(),
            lines,
            scroll: 0,
        }
    }

    /// Reads a `git diff` patch into rows, numbering the added, removed and
    /// context lines from the hunk headers.
    pub fn parse_patch(patch: &str) -> Vec<DiffLine> {
        let mut lines = Vec::new();
        let mut old = 0usize;
        let mut new = 0usize;
        let mut in_hunk = false;
        for raw in patch.lines() {
            if raw.starts_with("@@") {
                if let Some((old_start, new_start)) = hunk_start(raw) {
                    old = old_start;
                    new = new_start;
                    in_hunk = true;
                }
                lines.push(DiffLine::new(DiffLineKind::Hunk, raw));
                continue;
            }
            if in_hunk {
                if raw.starts_with('+') {
                    let mut line = DiffLine::new(DiffLineKind::Added, raw);
                    line.number = Some(new);
                    new += 1;
                    lines.push(line);
                    continue;
                }
                if raw.starts_with('-') {
                    let mut line = DiffLine::new(DiffLineKind::Removed, raw);
                    line.number = Some(old);
                    old += 1;
                    lines.push(line);
                    continue;
                }
                if raw.starts_with(' ') {
                    let mut line = DiffLine::new(DiffLineKind::Context, raw);
                    line.number = Some(new);
                    old += 1;
                    new += 1;
                    lines.push(line);
                    continue;
                }
            }
            if raw.starts_with("diff --git ") {
                in_hunk = false;
                lines.push(DiffLine::new(DiffLineKind::File, raw));
            } else {
                lines.push(DiffLine::new(DiffLineKind::Meta, raw));
            }
        }
        lines
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let last = self.lines.len().saturating_sub(1);
        if delta < 0 {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
        } else {
            self.scroll = self.scroll.saturating_add(delta as usize).min(last);
        }
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll = 0;
    }

    pub fn scroll_to_end(&mut self) {
        self.scroll = self.lines.len().saturating_sub(1);
    }
}

/// The old and new starting line numbers of `@@ -10,2 +10,3 @@` (the
/// counts default to 1).
fn hunk_start(header: &str) -> Option<(usize, usize)> {
    let rest = header.strip_prefix("@@ -")?;
    let old = rest.split([',', ' ']).next()?.parse().ok()?;
    let rest = rest.split_once(" +")?.1;
    let new = rest.split([',', ' ']).next()?.parse().ok()?;
    Some((old, new))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = r#"diff --git a/a.rs b/a.rs
index 1..2 100644
--- a/a.rs
+++ b/a.rs
@@ -10,2 +10,2 @@ fn x
-old
+new
 keep
\ No newline at end of file"#;

    #[test]
    fn a_patch_is_split_into_file_meta_hunk_added_removed_and_context_rows() {
        let lines = DiffView::parse_patch(PATCH);

        assert_eq!(
            lines.iter().map(|line| line.kind).collect::<Vec<_>>(),
            [
                DiffLineKind::File,
                DiffLineKind::Meta,
                DiffLineKind::Meta,
                DiffLineKind::Meta,
                DiffLineKind::Hunk,
                DiffLineKind::Removed,
                DiffLineKind::Added,
                DiffLineKind::Context,
                DiffLineKind::Meta,
            ]
        );
        assert_eq!(lines[0].text, "diff --git a/a.rs b/a.rs");
        assert_eq!(lines[5].text, "-old");
        assert_eq!(lines[5].number, Some(10));
        assert_eq!(lines[6].text, "+new");
        assert_eq!(lines[6].number, Some(10));
        assert_eq!(lines[7].text, " keep");
        assert_eq!(lines[7].number, Some(11));
        assert_eq!(lines[8].text, "\\ No newline at end of file");
    }

    #[test]
    fn scrolling_stops_at_the_first_and_last_rows() {
        let view_lines: Vec<DiffLine> = (0..20)
            .map(|i| DiffLine::new(DiffLineKind::Context, format!(" {i}")))
            .collect();
        let mut view = DiffView::new(" Diff ", view_lines);

        view.scroll_by(5);
        assert_eq!(view.scroll, 5);
        view.scroll_by(-100);
        assert_eq!(view.scroll, 0);
        view.scroll_to_end();
        assert_eq!(view.scroll, 19);
        view.scroll_by(100);
        assert_eq!(view.scroll, 19);
        view.scroll_to_top();
        assert_eq!(view.scroll, 0);
    }
}
