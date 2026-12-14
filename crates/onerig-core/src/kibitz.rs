//! The kibitzer: one cheap lane reads the project's lessons against the task
//! in front of the run and names its traps (owner's choice, 2026-12-14, from
//! `docs/designs/kibitzer/design_draft.md`; the idea is OmO's).
//!
//! Nothing here calls a model: this module builds the request the run sends
//! and reads the answer back. The trap lines are hints for the worker, never
//! orders, and a kibitzer that fails costs the run nothing.

use crate::plan::Task;

/// The most lines one answer may add to a worker's hand-over.
pub const MAX_LINES: usize = 5;
/// The most bytes those lines may take.
pub const MAX_BYTES: usize = 600;
/// The most bytes of lessons the request carries: the newest ones, as the
/// planner's own block does.
pub const LESSONS_BYTES: usize = 4 * 1024;

/// What one kibitzer request needs from the run.
pub struct Request<'a> {
    pub goal: &'a str,
    pub task_number: usize,
    pub task_total: usize,
    pub task: &'a Task,
    /// The lessons block from `.onerig/memory.md`; never empty.
    pub lessons: &'a str,
}

/// The request: the lessons, the task, and the one answer wanted.
pub fn request(input: &Request<'_>) -> String {
    let (lessons, cut) = tail_at_line_start(input.lessons, LESSONS_BYTES);
    let cut = if cut {
        "\n(older lessons left out)\n"
    } else {
        ""
    };
    let acceptance: Vec<String> = input
        .task
        .acceptance
        .iter()
        .map(|item| format!("- {item}"))
        .collect();
    let acceptance = if acceptance.is_empty() {
        String::new()
    } else {
        format!("\nAcceptance criteria:\n{}\n", acceptance.join("\n"))
    };
    format!(
        "# A cheap check before the work starts\n\
         You are the kibitzer of a coding run. A worker is about to take the task below \
         in its own worktree, and it will be handed the project's lessons as they are.\n\
         Your job: read those lessons against this one task and name the traps the worker \
         is most likely to walk into. Use only what the lessons say; this check calls no \
         tools and reads no files.\n\n\
         # The run's goal\n{goal}\n\n\
         # The task (task {number} of {total})\n\
         {title}\n{instructions}\n{acceptance}\n\
         # The project's lessons\n{cut}{lessons}\n\n\
         # What to answer\n\
         Write at most {max} lines, each one concrete and tied to this task: what went wrong \
         before, and what to do instead. No heading, no introduction, no summary of the \
         lessons. Write `NONE` alone when no lesson bears on this task.\n",
        goal = input.goal.lines().next().unwrap_or_default(),
        number = input.task_number,
        total = input.task_total,
        title = input.task.title,
        instructions = input.task.instructions.trim(),
        acceptance = acceptance,
        cut = cut,
        lessons = lessons.trim_end(),
        max = MAX_LINES,
    )
}

/// The answer as the lines a worker's prompt carries, or `None` when the
/// kibitzer found nothing to say. Code fences, a heading and a bullet's own
/// marker are dropped; at most [`MAX_LINES`] lines within [`MAX_BYTES`] bytes.
pub fn answer(text: &str) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("```") || line.starts_with('#') {
            continue;
        }
        if lines.is_empty() && line.eq_ignore_ascii_case("none") {
            return None;
        }
        lines.push(bullet(line));
    }
    if lines.is_empty() {
        return None;
    }
    lines.truncate(MAX_LINES);
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0usize;
    for line in lines {
        let width = line.len() + 1;
        if used + width > MAX_BYTES {
            break;
        }
        used += width;
        kept.push(line);
    }
    if kept.is_empty() {
        return None;
    }
    Some(kept.join("\n"))
}

/// One answer line with a single `- ` in front of it, its own marker removed.
fn bullet(line: &str) -> String {
    let rest = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("• "))
        .unwrap_or(line);
    format!("- {}", rest.trim())
}

/// The last `limit` bytes of `text` from a line start, and whether anything
/// was left out.
fn tail_at_line_start(text: &str, limit: usize) -> (&str, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let mut start = text.len() - limit;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    match text[start..].find('\n') {
        Some(newline) => (&text[start + newline + 1..], true),
        None => (&text[start..], true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task() -> Task {
        Task {
            id: "t1".into(),
            title: "Add a retry to the HTTP client".into(),
            instructions: "Retry twice on a 5xx.".into(),
            acceptance: vec!["A 5xx is retried".into()],
            lane: None,
            from_owner: false,
        }
    }

    fn request_text() -> String {
        request(&Request {
            goal: "add retries\nand a timeout",
            task_number: 2,
            task_total: 3,
            task: &task(),
            lessons: "## lessons\n- the CRLF fixture broke three times",
        })
    }

    #[test]
    fn the_request_carries_the_goal_the_task_and_the_lessons() {
        let text = request_text();

        assert!(text.contains("Goal") || text.contains("# The run's goal"));
        assert!(text.contains("add retries"), "the goal's first line only");
        assert!(!text.contains("and a timeout"), "one goal line: {text}");
        assert!(text.contains("task 2 of 3"));
        assert!(text.contains("Add a retry to the HTTP client"));
        assert!(text.contains("Retry twice on a 5xx."));
        assert!(text.contains("- A 5xx is retried"));
        assert!(text.contains("the CRLF fixture broke three times"));
        assert!(text.contains("Write `NONE` alone"));
    }

    #[test]
    fn a_task_without_acceptance_criteria_leaves_that_section_out() {
        let mut bare = task();
        bare.acceptance.clear();
        let text = request(&Request {
            goal: "g",
            task_number: 1,
            task_total: 1,
            task: &bare,
            lessons: "l",
        });

        assert!(!text.contains("Acceptance criteria"), "{text}");
    }

    #[test]
    fn lessons_past_four_kib_keep_their_newest_lines_and_say_so() {
        let lessons = format!("oldest\n{}\nnewest lesson", "x".repeat(5_000));
        let text = request(&Request {
            goal: "g",
            task_number: 1,
            task_total: 1,
            task: &task(),
            lessons: &lessons,
        });

        assert!(text.contains("older lessons left out"), "{text}");
        assert!(text.contains("newest lesson"));
        assert!(!text.contains(&"x".repeat(4_200)), "the old block is cut");
    }

    #[test]
    fn a_short_lessons_block_is_carried_whole() {
        let text = request(&Request {
            goal: "g",
            task_number: 1,
            task_total: 1,
            task: &task(),
            lessons: "just this one",
        });

        assert!(text.contains("just this one"));
        assert!(!text.contains("older lessons left out"));
    }

    #[test]
    fn an_answer_becomes_dash_lines_without_fences_or_headings() {
        let answer = answer("```\n# Traps\n* the CRLF fixture broke\n• run the tests twice\n  plain line\n- already dashed\n```").unwrap();

        assert_eq!(
            answer,
            "- the CRLF fixture broke\n- run the tests twice\n- plain line\n- already dashed"
        );
    }

    #[test]
    fn none_and_blank_answers_say_nothing() {
        assert_eq!(answer("NONE"), None);
        assert_eq!(answer("  none  \n"), None);
        assert_eq!(answer("   \n\n"), None);
        assert_eq!(answer("```\n```"), None);
    }

    #[test]
    fn an_answer_keeps_at_most_five_lines() {
        let text: String = (0..9).map(|i| format!("- trap {i}\n")).collect();
        let kept = answer(&text).unwrap();

        assert_eq!(kept.lines().count(), MAX_LINES);
        assert!(kept.ends_with("- trap 4"), "{kept}");
    }

    #[test]
    fn an_answer_stops_before_it_passes_its_byte_cap() {
        let long = "y".repeat(594);
        let text = format!("- {long}\n- second\n");
        let kept = answer(&text).unwrap();

        assert_eq!(
            kept,
            format!("- {long}"),
            "the second line would pass 600 bytes"
        );
        assert!(kept.len() <= MAX_BYTES);
    }

    #[test]
    fn a_single_line_longer_than_the_cap_leaves_no_answer() {
        assert_eq!(answer(&format!("- {}", "z".repeat(700))), None);
    }
}
