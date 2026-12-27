//! Colours and line styling for the chat screen (design section 8a).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType};

use crate::chat::state::PanelLane;

pub const ACCENT: Color = Color::Cyan;
pub const MUTED: Color = Color::DarkGray;
const LANE_COLORS: [Color; 4] = [Color::Cyan, Color::Blue, Color::LightCyan, Color::LightBlue];
const BAR: &str = "┃ ";
/// Inline code and fenced code blocks read in this colour.
const CODE: Color = Color::Yellow;

/// Semantic role colours; the base palette stays the terminal's own 16
/// colours so light and dark themes both read them.
pub const OWNER: Color = Color::Green;
pub const PLANNER: Color = Color::Magenta;
pub const REVIEWER: Color = Color::Yellow;
pub const SUCCESS: Color = Color::Green;
pub const WARNING: Color = Color::Yellow;
pub const ERROR: Color = Color::Red;

/// Tinted surfaces are fixed 256-colour wells that carry their own light
/// foreground, so a card stays legible on a dark or a light terminal while
/// the accents above keep using the terminal palette.
pub const SURFACE_OWNER: Color = Color::Indexed(236);
pub const SURFACE_OWNER_FG: Color = Color::Indexed(252);
pub const SURFACE_TOOL: Color = Color::Indexed(237);
pub const SURFACE_TOOL_FG: Color = Color::Indexed(250);
pub const DIFF_ADD_BG: Color = Color::Indexed(22);
pub const DIFF_ADD_FG: Color = Color::Indexed(194);
pub const DIFF_DEL_BG: Color = Color::Indexed(52);
pub const DIFF_DEL_FG: Color = Color::Indexed(217);
pub const DIFF_HUNK_BG: Color = Color::Indexed(236);

pub fn owner_surface() -> Style {
    Style::new().fg(SURFACE_OWNER_FG).bg(SURFACE_OWNER)
}

pub fn tool_surface() -> Style {
    Style::new().fg(SURFACE_TOOL_FG).bg(SURFACE_TOOL)
}

/// One conversation line split into what its rows need.
struct StyledLine {
    first: Vec<Span<'static>>,
    next: Vec<Span<'static>>,
    content: Vec<(String, Style)>,
    blank_before: bool,
}

pub fn who_color(name: &str, lanes: &[PanelLane]) -> Color {
    match name {
        "owner" => OWNER,
        "planner" => PLANNER,
        "reviewer" => REVIEWER,
        _ => lanes
            .iter()
            .position(|lane| lane.name == name)
            .map_or(Color::Reset, |index| LANE_COLORS[index % LANE_COLORS.len()]),
    }
}

pub fn conversation_rows(
    lines: &[String],
    lanes: &[PanelLane],
    width: usize,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut bar = MUTED;
    let mut code = false;
    for (index, line) in lines.iter().enumerate() {
        let styled = style_line(line, lanes, index, &mut bar, &mut code);
        if styled.blank_before {
            rows.push(Line::default());
        }
        push_rows(
            &mut rows,
            &styled.first,
            &styled.next,
            styled.content,
            width,
        );
    }
    rows
}

fn style_line(
    line: &str,
    lanes: &[PanelLane],
    index: usize,
    bar: &mut Color,
    code: &mut bool,
) -> StyledLine {
    if let Some(text) = line.strip_prefix("onerig  ") {
        *code = false;
        return notice_line(text);
    }
    if let Some((lane, text)) = tool_parts(line, lanes) {
        *bar = who_color(lane, lanes);
        *code = false;
        return tool_line(text, *bar);
    }
    if let Some(text) = line.strip_prefix("  ") {
        let prefix = bar_spans(*bar);
        return StyledLine {
            first: prefix.clone(),
            next: prefix,
            content: body_spans(text, code),
            blank_before: false,
        };
    }
    if let Some((from, to, rest)) = message_parts(line) {
        *bar = who_color(&from, lanes);
        if from == "owner" {
            // The owner's own words read as a prompt, the way a shell
            // prompt does: `❯ the message`, wrapped under two spaces, on a
            // tinted block that spans the conversation.
            *code = false;
            let body = rest.trim_start_matches([':', ' ']);
            return StyledLine {
                first: vec![Span::styled(
                    "❯ ",
                    Style::new()
                        .fg(ACCENT)
                        .bg(SURFACE_OWNER)
                        .add_modifier(Modifier::BOLD),
                )],
                next: vec![Span::styled("  ", Style::new().bg(SURFACE_OWNER))],
                content: vec![(body.to_string(), owner_surface())],
                blank_before: index > 0,
            };
        }
        return message_line(&from, &to, &rest, lanes, index == 0, code);
    }
    *code = false;
    StyledLine {
        first: Vec::new(),
        next: Vec::new(),
        content: vec![(line.to_string(), Style::default())],
        blank_before: false,
    }
}

fn message_line(
    from: &str,
    to: &str,
    rest: &str,
    lanes: &[PanelLane],
    first: bool,
    code: &mut bool,
) -> StyledLine {
    let color = who_color(from, lanes);
    let prefix = bar_spans(color);
    let separators = rest.len() - rest.trim_start_matches([':', ' ']).len();
    let (lead, body) = rest.split_at(separators);
    let mut content = vec![
        (
            from.to_string(),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        ),
        (" → ".to_string(), Style::new().fg(MUTED)),
        (to.to_string(), Style::new().fg(who_color(to, lanes))),
    ];
    if !lead.is_empty() {
        content.push((lead.to_string(), Style::default()));
    }
    content.extend(body_spans(body, code));
    StyledLine {
        first: prefix.clone(),
        next: prefix,
        content,
        blank_before: !first,
    }
}

/// One line of an agent's message body: a ```` ``` ```` fence toggles
/// code mode and shows as `┄ rust`, inside the fence the text stays as
/// typed, a heading drops its hashes and a bullet becomes `•`; the rest
/// is inline markdown.
fn body_spans(text: &str, code: &mut bool) -> Vec<(String, Style)> {
    let trimmed = text.trim_start();
    let mut spans: Vec<(String, Style)> = Vec::new();
    let indent = text.len() - trimmed.len();
    if indent > 0 {
        spans.push((text[..indent].to_string(), Style::default()));
    }
    if let Some(language) = trimmed.strip_prefix("```") {
        *code = !*code;
        let language = language.trim();
        let mark = if *code && !language.is_empty() {
            format!("┄ {language}")
        } else {
            "┄".to_string()
        };
        spans.push((mark, Style::new().fg(MUTED)));
        return spans;
    }
    if *code {
        spans.push((trimmed.to_string(), Style::new().fg(CODE)));
        return spans;
    }
    let hashes = trimmed.chars().take_while(|b| *b == '#').count();
    if (1..=6).contains(&hashes)
        && let Some(heading) = trimmed[hashes..].strip_prefix(' ')
    {
        let base = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
        spans.extend(inline_markdown(heading.trim_start(), base));
        return spans;
    }
    if let Some(item) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        spans.push(("• ".to_string(), Style::new().fg(ACCENT)));
        spans.extend(inline_markdown(item, Style::default()));
        return spans;
    }
    spans.extend(inline_markdown(trimmed, Style::default()));
    spans
}

/// The inline markdown agents write — `**bold**`, `*italic*`,
/// `` `code` `` and `[label](url)` — as styled spans. A marker that
/// never closes or hugs a space stays as the literal text typed.
fn inline_markdown(text: &str, base: Style) -> Vec<(String, Style)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<(String, Style)> = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '`'
            && let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '`')
            && end > i + 1
        {
            flush_plain(&mut plain, &mut out, base);
            out.push((chars[i + 1..end].iter().collect(), base.fg(CODE)));
            i = end + 1;
            continue;
        }
        if c == '['
            && let Some((label, end)) = link_at(&chars, i)
        {
            flush_plain(&mut plain, &mut out, base);
            out.push((label, base.fg(ACCENT).add_modifier(Modifier::UNDERLINED)));
            i = end;
            continue;
        }
        if c == '*' {
            let double = chars.get(i + 1) == Some(&'*');
            let width = if double { 2 } else { 1 };
            let opened = chars
                .get(i + width)
                .is_some_and(|next| !next.is_whitespace());
            if opened && let Some(end) = closing_stars(&chars, i + width, width) {
                let inner: String = chars[i + width..end].iter().collect();
                if !inner.ends_with(' ') && !inner.is_empty() {
                    flush_plain(&mut plain, &mut out, base);
                    let style = if double {
                        base.add_modifier(Modifier::BOLD)
                    } else {
                        base.add_modifier(Modifier::ITALIC)
                    };
                    out.extend(inline_markdown(&inner, style));
                    i = end + width;
                    continue;
                }
            }
        }
        plain.push(c);
        i += 1;
    }
    flush_plain(&mut plain, &mut out, base);
    out
}

fn flush_plain(plain: &mut String, out: &mut Vec<(String, Style)>, base: Style) {
    if !plain.is_empty() {
        out.push((std::mem::take(plain), base));
    }
}

/// The closing `*`/`**` at or after `start`: a single star closes only a
/// run of one, so the stars of a nested `**bold**` are not its end.
fn closing_stars(chars: &[char], start: usize, width: usize) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        if chars[j] != '*' {
            j += 1;
            continue;
        }
        let run = chars[j..].iter().take_while(|c| **c == '*').count();
        if (width == 2 && run >= 2) || (width == 1 && run == 1) {
            return Some(j);
        }
        j += run;
    }
    None
}

/// `[label](url)` at `open`: the label and the index past the `)`.
fn link_at(chars: &[char], open: usize) -> Option<(String, usize)> {
    let close = (open + 1..chars.len()).find(|&j| chars[j] == ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = (close + 2..chars.len()).find(|&j| chars[j] == ')')?;
    let label: String = chars[open + 1..close]
        .iter()
        .filter(|c| **c != '\n')
        .collect();
    if label.is_empty() || chars[open + 1..close].contains(&'\n') {
        return None;
    }
    Some((label, end + 1))
}

fn tool_line(text: &str, color: Color) -> StyledLine {
    let bar = Span::styled(BAR, Style::new().fg(color));
    let icon = tool_icon(text);
    let active = matches!(icon, "✎" | "▶");
    // Edits and commands are the acts; they sit on a tinted strip and reads
    // stay quiet.
    let icon_color = if active { WARNING } else { MUTED };
    if active {
        StyledLine {
            first: vec![
                bar.clone(),
                Span::styled(
                    format!(" {} ", icon),
                    Style::new().fg(icon_color).bg(SURFACE_TOOL),
                ),
            ],
            next: vec![bar, Span::styled("   ", Style::new().bg(SURFACE_TOOL))],
            content: vec![(text.to_string(), tool_surface())],
            blank_before: false,
        }
    } else {
        StyledLine {
            first: vec![
                bar.clone(),
                Span::styled(format!(" {} ", icon), Style::new().fg(icon_color)),
            ],
            next: vec![bar, Span::raw("   ")],
            content: vec![(text.to_string(), Style::new().fg(MUTED))],
            blank_before: false,
        }
    }
}

fn notice_line(text: &str) -> StyledLine {
    let (icon, color) = notice_icon(text);
    let content_style = if icon == "·" {
        Style::new().fg(MUTED)
    } else {
        Style::default()
    };
    StyledLine {
        first: vec![
            Span::raw("  "),
            Span::styled(icon, Style::new().fg(color)),
            Span::raw(" "),
        ],
        next: vec![Span::raw("    ")],
        content: vec![(text.to_string(), content_style)],
        blank_before: false,
    }
}

/// `<from> → <to><rest>` split at the first space after the arrow and at the
/// first space or colon that ends the addressee.
fn message_parts(line: &str) -> Option<(String, String, String)> {
    let (from, after) = line.split_once(' ')?;
    let after = after.strip_prefix("→ ")?;
    let boundary = after.find([' ', ':']);
    let (to, rest) = match boundary {
        Some(index) => (&after[..index], &after[index..]),
        None => (after, ""),
    };
    Some((from.to_string(), to.to_string(), rest.to_string()))
}

/// `  <lane>  <tool> <detail>` for a lane of the panel.
fn tool_parts<'a>(line: &'a str, lanes: &[PanelLane]) -> Option<(&'a str, &'a str)> {
    let rest = line.strip_prefix("  ")?;
    let (lane, text) = rest.split_once("  ")?;
    if lanes.iter().any(|panel| panel.name == lane) {
        Some((lane, text))
    } else {
        None
    }
}

fn tool_icon(text: &str) -> &'static str {
    let word = text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if word.contains("edit") || word.contains("write") || word.contains("patch") {
        "✎"
    } else if word.contains("run")
        || word.contains("bash")
        || word.contains("command")
        || word.contains("shell")
        || word.contains("exec")
    {
        "▶"
    } else {
        "·"
    }
}

/// (pattern, at the start? else anywhere, icon, colour); the first match wins.
const NOTICE_ICONS: [(&str, bool, &str, Color); 10] = [
    ("check passed", true, "✓", SUCCESS),
    ("done", true, "✓", SUCCESS),
    ("check failed", true, "✗", ERROR),
    ("check timed out", true, "✗", ERROR),
    ("failed", true, "✗", ERROR),
    ("blocked", true, "✗", ERROR),
    ("commit", true, "◆", ACCENT),
    ("paused", true, "!", WARNING),
    ("out of quota", false, "!", WARNING),
    ("hand-over", false, "!", WARNING),
];

fn notice_icon(text: &str) -> (&'static str, Color) {
    NOTICE_ICONS
        .iter()
        .find(|(pattern, at_start, _, _)| {
            if *at_start {
                text.starts_with(pattern)
            } else {
                text.contains(pattern)
            }
        })
        .map_or(("·", MUTED), |(_, _, icon, color)| (*icon, *color))
}

fn bar_spans(color: Color) -> Vec<Span<'static>> {
    vec![Span::styled(BAR, Style::new().fg(color))]
}

/// Turns one styled line into rows, word-wrapping its content at `width`.
fn push_rows(
    rows: &mut Vec<Line<'static>>,
    first: &[Span<'static>],
    next: &[Span<'static>],
    content: Vec<(String, Style)>,
    width: usize,
) {
    let prefix_width = spans_width(first);
    let fill = content.iter().find_map(|(_, style)| style.bg);
    let (indent, content) = strip_indent(content);
    let wrap_width = width.saturating_sub(prefix_width + indent).max(1);
    let chars: Vec<(char, Style)> = content
        .iter()
        .flat_map(|(text, style)| text.chars().map(|ch| (ch, *style)))
        .collect();
    for (index, row) in wrap_chars(&chars, wrap_width).into_iter().enumerate() {
        let mut spans = if index == 0 {
            first.to_vec()
        } else {
            next.to_vec()
        };
        if indent > 0 {
            let style = fill.map_or_else(Style::default, |bg| Style::new().bg(bg));
            spans.push(Span::styled(" ".repeat(indent), style));
        }
        spans.extend(merge_spans(&row));
        if let Some(bg) = fill {
            let used = spans_width(&spans);
            if used < width {
                spans.push(Span::styled(" ".repeat(width - used), Style::new().bg(bg)));
            }
        }
        rows.push(Line::from(spans));
    }
}

/// Removes the leading spaces of a content and returns their count.
fn strip_indent(content: Vec<(String, Style)>) -> (usize, Vec<(String, Style)>) {
    let mut indent = 0;
    let mut out = Vec::with_capacity(content.len());
    let mut leading = true;
    for (text, style) in content {
        if !leading {
            out.push((text, style));
            continue;
        }
        let trimmed = text.trim_start_matches(' ');
        indent += text.chars().count() - trimmed.chars().count();
        if !trimmed.is_empty() {
            leading = false;
            out.push((trimmed.to_string(), style));
        }
    }
    (indent, out)
}

fn wrap_chars(chars: &[(char, Style)], width: usize) -> Vec<Vec<(char, Style)>> {
    if chars.is_empty() {
        return vec![Vec::new()];
    }
    let mut rows = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        if chars.len() - start <= width {
            rows.push(chars[start..].to_vec());
            break;
        }
        let window = &chars[start..start + width + 1];
        let space = window.iter().rposition(|(ch, _)| *ch == ' ');
        match space {
            Some(index) if index > 0 => {
                rows.push(chars[start..start + index].to_vec());
                start += index + 1;
            }
            _ => {
                rows.push(chars[start..start + width].to_vec());
                start += width;
            }
        }
    }
    rows
}

fn merge_spans(chars: &[(char, Style)]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut text = String::new();
    let mut style = Style::default();
    for (ch, ch_style) in chars {
        if !text.is_empty() && *ch_style != style {
            spans.push(Span::styled(std::mem::take(&mut text), style));
        }
        style = *ch_style;
        text.push(*ch);
    }
    if !text.is_empty() {
        spans.push(Span::styled(text, style));
    }
    spans
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| span.content.chars().count()).sum()
}

pub fn frame<'a>() -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(MUTED))
}

pub fn fit(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

pub fn quota_cells(percent: u32) -> (String, Color) {
    let filled = (percent.min(100) as usize * 5 + 50) / 100;
    let mut cells = "▰".repeat(filled);
    cells.push_str(&"▱".repeat(5 - filled));
    let color = if percent > 50 {
        Color::Green
    } else if percent > 20 {
        Color::Yellow
    } else {
        Color::Red
    };
    (cells, color)
}

pub fn lane_row(lane: &PanelLane, color: Color, width: usize) -> Line<'static> {
    let dot = lane_dot(lane);
    // A wide panel gives the lane's name two more columns: names like
    // `opencode-deepseek` are what the owner reads first.
    let name_width = if width >= 42 { 12 } else { 10 };
    let mut spans = vec![
        Span::styled("●", Style::new().fg(dot)),
        Span::raw(" "),
        Span::styled(
            format!("{:<name_width$}", fit(&lane.name, name_width)),
            Style::new().fg(color),
        ),
        Span::raw(" "),
        Span::styled(
            format!("{:<6}", fit(lane.harness, 6)),
            Style::new().fg(MUTED),
        ),
        Span::raw(" "),
    ];
    let rest = width.saturating_sub(name_width + 10);
    match lane.quota_text() {
        Some(quota) => spans.push(Span::styled(fit(&quota, rest), Style::new().fg(MUTED))),
        None => spans.extend(state_spans(&lane.status, rest)),
    }
    Line::from(spans)
}

/// A gateway row is green only while one of its members is ready, and a lane
/// that used up its budget is red whatever its login has left.
fn lane_dot(lane: &PanelLane) -> Color {
    if lane
        .budget
        .as_deref()
        .is_some_and(onerig_core::budget::is_used_up)
    {
        return Color::Red;
    }
    let Some(quota) = lane.quota.as_deref() else {
        return lane_dot_color(&lane.status);
    };
    if !quota.starts_with("gateway ") {
        return Color::Green;
    }
    match gateway_ready(quota) {
        Some(ready) if ready > 0 => Color::Green,
        _ => Color::Red,
    }
}

/// The ready count of `gateway <ready>/<members>`, or `None` for other text.
fn gateway_ready(quota: &str) -> Option<u32> {
    let (ready, members) = quota.strip_prefix("gateway ")?.split_once('/')?;
    members.parse::<u32>().ok()?;
    ready.parse().ok()
}

fn lane_dot_color(status: &str) -> Color {
    if status == "ok" || status.ends_with("% left") {
        Color::Green
    } else if status == "failed" || status == "exhausted" {
        Color::Red
    } else {
        MUTED
    }
}

fn state_spans(status: &str, width: usize) -> Vec<Span<'static>> {
    if let Some(percent) = quota_percent(status) {
        let (cells, color) = quota_cells(percent);
        return vec![
            Span::styled(cells, Style::new().fg(color)),
            Span::styled(format!(" {percent}%"), Style::new().fg(MUTED)),
        ];
    }
    vec![Span::styled(fit(status, width), Style::new().fg(MUTED))]
}

fn quota_percent(status: &str) -> Option<u32> {
    status.strip_suffix("% left")?.trim().parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    fn lanes() -> Vec<PanelLane> {
        vec![
            PanelLane {
                name: "deepseek".into(),
                harness: "codex",
                status: "…".into(),
                quota: None,
                budget: None,
            },
            PanelLane {
                name: "m365".into(),
                harness: "pi",
                status: "…".into(),
                quota: None,
                budget: None,
            },
        ]
    }

    fn rows(lines: &[&str], width: usize) -> Vec<Line<'static>> {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_string()).collect();
        conversation_rows(&lines, &lanes(), width)
    }

    #[test]
    fn the_owners_message_reads_as_a_prompt_and_an_agent_line_keeps_its_bar() {
        let owners = rows(&["owner → planner: add sub"], 60);
        let agents = rows(&["planner → owner: Two tasks"], 60);

        assert_eq!(text(&agents[0]), "┃ planner → owner: Two tasks");
        assert_eq!(agents[0].spans[0].style.fg, Some(Color::Magenta));
        assert_eq!(agents[0].spans[1].content, "planner");
        assert_eq!(agents[0].spans[1].style.fg, Some(Color::Magenta));
        assert!(
            agents[0].spans[1]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(agents[0].spans[2].content, " → ");
        assert_eq!(agents[0].spans[2].style.fg, Some(MUTED));
        assert_eq!(agents[0].spans[3].content, "owner");
        assert_eq!(agents[0].spans[3].style.fg, Some(Color::Green));

        // The owner's line is a prompt: a bold accent chevron and the
        // words themselves, with no role arrow.
        assert_eq!(text(&owners[0]), "❯ add sub");
        assert_eq!(owners[0].spans[0].content, "❯ ");
        assert_eq!(owners[0].spans[0].style.fg, Some(ACCENT));
        assert!(
            owners[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(owners[0].spans[1].content, "add sub");
    }

    #[test]
    fn messages_are_separated_by_a_blank_row_and_continuations_keep_the_bar() {
        let rows = rows(
            &[
                "owner → planner: hi",
                "planner → owner: Two tasks",
                "  proposed plan: X",
                "    t1: A",
            ],
            60,
        );
        let texts: Vec<String> = rows.iter().map(text).collect();

        assert_eq!(
            texts,
            [
                "❯ hi",
                "",
                "┃ planner → owner: Two tasks",
                "┃ proposed plan: X",
                "┃   t1: A",
            ]
        );
        assert_eq!(rows[3].spans[0].style.fg, Some(Color::Magenta));
        assert_eq!(rows[4].spans[0].style.fg, Some(Color::Magenta));
    }

    #[test]
    fn edits_and_commands_show_an_amber_icon_and_reads_stay_quiet() {
        let rows = rows(
            &[
                "  deepseek  edit_file src/http.rs",
                "  deepseek  read src/a.rs",
            ],
            60,
        );

        assert_eq!(rows[0].spans[1].style.fg, Some(Color::Yellow));
        assert_eq!(rows[1].spans[1].style.fg, Some(MUTED));
    }

    #[test]
    fn a_tool_line_uses_the_lanes_colour_and_an_icon() {
        let rows = rows(
            &[
                "  deepseek  edit_file src/http.rs",
                "  m365  run_command cargo test",
                "  m365  read src/a.rs",
            ],
            60,
        );

        assert_eq!(rows.len(), 3);
        assert_eq!(text(&rows[0]), "┃  ✎ edit_file src/http.rs");
        assert_eq!(rows[0].spans[0].style.fg, Some(Color::Cyan));
        assert_eq!(text(&rows[1]), "┃  ▶ run_command cargo test");
        assert_eq!(rows[1].spans[0].style.fg, Some(Color::Blue));
        assert_eq!(text(&rows[2]), "┃  · read src/a.rs");
        // The edit strip is tinted; its bar stays the lane's colour and
        // reads stay quiet.
        for row in &rows[..2] {
            assert_eq!(row.spans[2].style.fg, Some(SURFACE_TOOL_FG));
            assert!(
                row.spans[1..]
                    .iter()
                    .all(|span| span.style.bg == Some(SURFACE_TOOL))
            );
        }
        assert!(rows[2].spans.iter().all(|span| span.style.bg.is_none()));
    }

    #[test]
    fn owner_messages_and_active_tools_pad_their_surface_to_the_width() {
        let owners = rows(&["owner → planner: hi"], 20);
        let width = |line: &Line| -> usize {
            line.spans
                .iter()
                .map(|span| span.content.chars().count())
                .sum()
        };

        assert_eq!(width(&owners[0]), 20);
        assert!(
            owners[0]
                .spans
                .iter()
                .all(|span| span.style.bg == Some(SURFACE_OWNER))
        );
        assert_eq!(owners[0].spans[1].style.fg, Some(SURFACE_OWNER_FG));

        let tools = rows(
            &[
                "  deepseek  edit_file src/a.rs",
                "  deepseek  read src/a.rs",
            ],
            60,
        );
        assert_eq!(width(&tools[0]), 60);
        assert_eq!(
            tools[0].spans[0].style.bg, None,
            "the gutter bar is not tinted"
        );
        assert!(
            tools[0].spans[1..]
                .iter()
                .all(|span| span.style.bg == Some(SURFACE_TOOL))
        );
        assert!(tools[1].spans.iter().all(|span| span.style.bg.is_none()));
    }

    #[test]
    fn each_tool_word_picks_its_icon() {
        for tool in ["Write", "apply_patch", "edit"] {
            let line = format!("  deepseek  {tool} x");
            assert_eq!(
                text(&rows(&[line.as_str()], 60)[0]),
                format!("┃  ✎ {tool} x")
            );
        }
        for tool in ["run", "Bash", "command", "shell", "exec"] {
            let line = format!("  deepseek  {tool} x");
            assert_eq!(
                text(&rows(&[line.as_str()], 60)[0]),
                format!("┃  ▶ {tool} x")
            );
        }
        assert_eq!(text(&rows(&["  deepseek  read x"], 60)[0]), "┃  · read x");
    }

    #[test]
    fn notices_have_no_bar_and_an_icon_by_meaning() {
        let rows = rows(
            &[
                "onerig  check passed: cargo test",
                "onerig  check failed (exit 1): cargo test",
                "onerig  commit a397452 Add",
                "onerig  deepseek out of quota",
                "onerig  run 20261201: Add",
            ],
            80,
        );

        assert_eq!(text(&rows[0]), "  ✓ check passed: cargo test");
        assert_eq!(rows[0].spans[1].style.fg, Some(Color::Green));
        assert!(text(&rows[1]).starts_with("  ✗ "));
        assert_eq!(rows[1].spans[1].style.fg, Some(Color::Red));
        assert!(text(&rows[2]).starts_with("  ◆ "));
        assert_eq!(rows[2].spans[1].style.fg, Some(Color::Cyan));
        assert!(text(&rows[3]).starts_with("  ! "));
        assert_eq!(rows[3].spans[1].style.fg, Some(Color::Yellow));
        assert_eq!(text(&rows[4]), "  · run 20261201: Add");
        assert_eq!(rows[4].spans[1].style.fg, Some(MUTED));
        assert_eq!(rows[4].spans[3].style.fg, Some(MUTED));
    }

    #[test]
    fn long_lines_wrap_at_spaces_keeping_bar_and_indent() {
        let at_spaces = rows(&["owner → planner: alpha beta gamma delta"], 20);
        let texts: Vec<String> = at_spaces.iter().map(text).collect();
        assert_eq!(texts, ["❯ alpha beta gamma", "  delta"]);

        let long_word = rows(&["owner → planner: abcdefghijklmnopqrstuvwxyz"], 20);
        let texts: Vec<String> = long_word.iter().map(text).collect();
        assert_eq!(texts, ["❯ abcdefghijklmnopqr", "  stuvwxyz",]);

        let cont = rows(&["owner → planner: x", "    t1: one two three four"], 16);
        let tail: Vec<String> = cont.iter().map(text).rev().take(2).rev().collect();
        assert_eq!(tail, ["┃   t1: one two", "┃   three four"]);
        for row in &cont[cont.len() - 2..] {
            assert_eq!(row.spans[0].style.fg, Some(Color::Green));
        }
    }

    #[test]
    fn wrapping_handles_exact_widths_trailing_and_double_spaces() {
        let exact = rows(&["abcdef"], 6);
        assert_eq!(exact.iter().map(text).collect::<Vec<_>>(), ["abcdef"]);

        let trailing = rows(&["abcdef "], 6);
        assert_eq!(trailing.iter().map(text).collect::<Vec<_>>(), ["abcdef"]);

        let at_space = rows(&["abc def"], 3);
        assert_eq!(
            at_space.iter().map(text).collect::<Vec<_>>(),
            ["abc", "def"]
        );

        let double_space = rows(&["abc  defgh"], 3);
        assert!(double_space.iter().all(|row| !text(row).is_empty()));
    }

    #[test]
    fn a_one_space_indent_is_kept() {
        let rows = rows(&["owner → planner: x", "   y"], 60);

        assert_eq!(text(rows.last().expect("a continuation row")), "┃  y");
    }

    #[test]
    fn fit_adds_an_ellipsis_only_when_needed() {
        assert_eq!(fit("abc", 3), "abc");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("x", 0), "");
    }

    #[test]
    fn a_quota_state_shows_five_cells_coloured_by_level() {
        assert_eq!(quota_cells(72), ("▰▰▰▰▱".to_string(), Color::Green));
        assert_eq!(quota_cells(48), ("▰▰▱▱▱".to_string(), Color::Yellow));
        assert_eq!(quota_cells(10), ("▰▱▱▱▱".to_string(), Color::Red));
        assert_eq!(quota_cells(0), ("▱▱▱▱▱".to_string(), Color::Red));
        assert_eq!(quota_cells(100), ("▰▰▰▰▰".to_string(), Color::Green));
        assert_eq!(quota_cells(50), ("▰▰▰▱▱".to_string(), Color::Yellow));
        assert_eq!(quota_cells(20), ("▰▱▱▱▱".to_string(), Color::Red));
    }

    #[test]
    fn lane_rows_show_a_dot_name_harness_and_state() {
        let mut lane = PanelLane {
            name: "deepseek".into(),
            harness: "codex",
            status: "72% left".into(),
            quota: None,
            budget: None,
        };

        let row = lane_row(&lane, Color::Cyan, 33);
        assert_eq!(text(&row), "● deepseek   codex  ▰▰▰▰▱ 72%");
        assert_eq!(row.spans[0].style.fg, Some(Color::Green));
        assert_eq!(row.spans[2].style.fg, Some(Color::Cyan));

        lane.status = "exhausted".into();
        let row = lane_row(&lane, Color::Cyan, 33);
        assert!(text(&row).ends_with("exhausted"));
        assert_eq!(row.spans[0].style.fg, Some(Color::Red));

        lane.status = "…".into();
        assert_eq!(
            lane_row(&lane, Color::Cyan, 33).spans[0].style.fg,
            Some(MUTED)
        );

        lane.quota = Some("14% of 7-day left, resets Tue 13:00".into());
        let row = lane_row(&lane, Color::Cyan, 60);
        assert!(text(&row).ends_with("14% of 7-day left, resets Tue 13:00"));
        assert_eq!(row.spans[0].style.fg, Some(Color::Green));

        lane.budget = Some("budget used up, $5.02 of $5.00 a day, resets Tue 13:00".into());
        let row = lane_row(&lane, Color::Cyan, 60);
        assert!(text(&row).contains("budget used up, $5.02"));
        assert_eq!(row.spans[0].style.fg, Some(Color::Red));
    }

    #[test]
    fn a_gateway_row_is_green_only_with_a_ready_member() {
        let mut lane = PanelLane {
            name: "gateway".into(),
            harness: "claude",
            status: "ok".into(),
            quota: Some("gateway 1/2".into()),
            budget: None,
        };

        assert_eq!(
            lane_row(&lane, Color::Cyan, 60).spans[0].style.fg,
            Some(Color::Green)
        );

        lane.quota = Some("gateway 0/2".into());
        assert_eq!(
            lane_row(&lane, Color::Cyan, 60).spans[0].style.fg,
            Some(Color::Red)
        );

        lane.quota = Some("gateway not running".into());
        assert_eq!(
            lane_row(&lane, Color::Cyan, 60).spans[0].style.fg,
            Some(Color::Red)
        );
    }
    #[test]
    fn stars_backticks_and_links_render_as_styles_not_markers() {
        let rows = rows(
            &["planner → owner: **Engel:** see `src/a.rs` and [docs](https://x) *now*"],
            90,
        );
        let spans = &rows[0].spans;

        assert_eq!(
            text(&rows[0]),
            "┃ planner → owner: Engel: see src/a.rs and docs now"
        );
        let bold = spans.iter().find(|span| span.content == "Engel:").unwrap();
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        assert!(!bold.style.add_modifier.contains(Modifier::ITALIC));
        let code = spans
            .iter()
            .find(|span| span.content == "src/a.rs")
            .unwrap();
        assert_eq!(code.style.fg, Some(CODE));
        let link = spans.iter().find(|span| span.content == "docs").unwrap();
        assert_eq!(link.style.fg, Some(ACCENT));
        assert!(link.style.add_modifier.contains(Modifier::UNDERLINED));
        let italic = spans.iter().find(|span| span.content == "now").unwrap();
        assert!(italic.style.add_modifier.contains(Modifier::ITALIC));
    }

    #[test]
    fn an_unclosed_or_spaced_star_stays_literal() {
        let rows = rows(
            &[
                "planner → owner: 2 * 3 * 4 and **open ** x **y **z",
                "  plain **star",
            ],
            90,
        );

        assert_eq!(
            text(&rows[0]),
            "┃ planner → owner: 2 * 3 * 4 and **open ** x **y **z"
        );
        // The body keeps its markers as typed and none of it is styled.
        let body = rows[0].spans.last().unwrap();
        assert!(
            body.content.ends_with("2 * 3 * 4 and **open ** x **y **z"),
            "{}",
            body.content
        );
        assert!(!body.style.add_modifier.contains(Modifier::BOLD));
        assert!(!body.style.add_modifier.contains(Modifier::ITALIC));
        assert_eq!(text(&rows[1]), "┃ plain **star");
    }

    #[test]
    fn a_bullet_becomes_a_dot_a_heading_loses_its_hashes_and_a_fence_marks_code() {
        let rows = rows(
            &[
                "planner → owner: ## Plan",
                "  - **one**",
                "  ```rust",
                "  let **x** = `y`;",
                "  ```",
                "  done",
            ],
            60,
        );
        let texts: Vec<String> = rows.iter().map(text).collect();

        assert_eq!(
            texts,
            [
                "┃ planner → owner: Plan",
                "┃ • one",
                "┃ ┄ rust",
                "┃ let **x** = `y`;",
                "┃ ┄",
                "┃ done",
            ]
        );
        let heading = rows[0].spans.iter().find(|s| s.content == "Plan").unwrap();
        assert_eq!(heading.style.fg, Some(ACCENT));
        assert!(heading.style.add_modifier.contains(Modifier::BOLD));
        let dot = rows[1].spans.iter().find(|s| s.content == "• ").unwrap();
        assert_eq!(dot.style.fg, Some(ACCENT));
        let one = rows[1].spans.iter().find(|s| s.content == "one").unwrap();
        assert!(one.style.add_modifier.contains(Modifier::BOLD));
        let body = rows[3]
            .spans
            .iter()
            .find(|s| s.content.starts_with("let"))
            .unwrap();
        assert_eq!(body.style.fg, Some(CODE));
        assert!(
            !body.style.add_modifier.contains(Modifier::BOLD),
            "code stays as typed"
        );
        let done = rows[5].spans.iter().find(|s| s.content == "done").unwrap();
        assert_eq!(done.style.fg, None);
        assert!(!done.style.add_modifier.contains(Modifier::BOLD));
    }
}
