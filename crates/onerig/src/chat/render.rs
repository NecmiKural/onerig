//! Ratatui rendering for the interactive chat screen and `/model` modal.

use std::ops::Range;
use std::time::Duration;

use onerig_core::turn::TaskMark;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

use crate::chat::diff_view::{DiffLineKind, DiffView};
use crate::chat::picker::{PickerLine, PickerView};
use crate::chat::state::{Chat, SlashCommand, spinner_frame};
use crate::chat::style::{self, *};

const PANEL_WIDTH: u16 = 36;
/// The panel on a wide screen: at 36 columns a role line ends in ``…`` inside
/// the harness and model the owner asked to read (owner's report, 2026-12-14).
const WIDE_PANEL_WIDTH: u16 = 50;
const WIDE_PANEL_COLS: u16 = 110;
const MIN_PANEL_COLS: u16 = 80;

/// The input box shows one row per wrapped row of text and stops growing here,
/// so a long message never takes the body's room.
const MAX_INPUT_ROWS: usize = 8;
/// The prompt the input starts with, and the indent lining a wrapped row up
/// under it. Both are two columns, so every row has the same text width.
const INPUT_PROMPT: &str = "› ";
const INPUT_INDENT: &str = "  ";
/// The ghost hint in an empty input box: what can be typed or done there.
const INPUT_PLACEHOLDER: &str =
    "Message onerig…  ·  / commands  ·  @lane task  ·  Ctrl+V pastes an image";
/// The frame's own rows above and below the text.
const INPUT_BORDER_ROWS: u16 = 2;

/// The rig: a mast in the text colour and a sail in the accent, drawn in half
/// blocks on the pixel grid of `docs/assets/onerig-logo-*.svg`.
const RIG: [(&str, &str); 5] = [
    ("█ ", "█▄▄"),
    ("█ ", "████▄"),
    ("█ ", "██████"),
    ("█ ", "███████"),
    ("█", ""),
];
/// Columns the rig takes before the banner's text.
const RIG_WIDTH: usize = 11;

/// One tab in the tab bar.
pub struct TabLabel {
    pub title: String,
    pub working: bool,
    /// The frame a working tab's spinner has turned to.
    pub spin: u8,
    /// Something ended in this tab since it was last visited.
    pub finished: bool,
    /// This tab's lead asked a question and waits for the owner; the
    /// chooser is only drawn on the active tab, so the bar marks it.
    pub asking: bool,
}

/// The remote state the status bar shows, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteBadge {
    Telegram,
    Retrying,
    Web,
    TelegramWeb,
}

/// What a click on the tab bar hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabTarget {
    Switch(usize),
    Close(usize),
    New,
}

/// The bar's first row and the column ranges a click there acts on.
pub struct TabBar {
    pub line: Line<'static>,
    pub targets: Vec<(Range<u16>, TabTarget)>,
}

/// One piece of the bar: its spans and at most one target, which covers the
/// whole piece.
struct BarPart {
    spans: Vec<Span<'static>>,
    target: Option<TabTarget>,
}

impl BarPart {
    fn plain(spans: Vec<Span<'static>>) -> BarPart {
        BarPart {
            spans,
            target: None,
        }
    }

    fn width(&self) -> usize {
        self.spans.iter().map(|span| span.width()).sum()
    }
}

fn to_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// What a frame draws: the active tab's conversation, the tab bar above it,
/// and the session list when it is open.
pub struct View<'a> {
    pub chat: &'a Chat,
    pub bar: Line<'static>,
    pub modal: Option<PickerView>,
    pub remote: Option<RemoteBadge>,
}

/// The tab bar of design section 6.10: one space, the labels, then the always
/// shown `+ New`, with a target for every clickable column range.
pub fn tab_bar(labels: &[TabLabel], active: usize, width: u16) -> TabBar {
    let width = usize::from(width);
    if width < 9 {
        return narrow_bar(width);
    }
    let room = width - 9;
    assemble(fitted_parts(labels, active, room), room)
}

/// The full labels at 18 then 8 title columns; else only the active label.
fn fitted_parts(labels: &[TabLabel], active: usize, room: usize) -> Vec<BarPart> {
    if labels.get(active).is_none() {
        return Vec::new();
    }
    for title_width in [18usize, 8] {
        let parts = label_parts(labels, active, title_width);
        if parts.iter().map(BarPart::width).sum::<usize>() <= room {
            return parts;
        }
    }
    active_parts(labels, active, room)
}

fn label_parts(labels: &[TabLabel], active: usize, title_width: usize) -> Vec<BarPart> {
    let mut parts = Vec::new();
    for (index, label) in labels.iter().enumerate() {
        if index > 0 {
            parts.push(BarPart::plain(vec![Span::styled(
                " │ ",
                Style::new().fg(MUTED),
            )]));
        }
        parts.push(switch_part(index, label, title_width, index == active));
        parts.push(BarPart {
            spans: vec![Span::styled(" ×", Style::new().fg(MUTED))],
            target: Some(TabTarget::Close(index)),
        });
    }
    parts
}

fn switch_part(index: usize, label: &TabLabel, title_width: usize, active: bool) -> BarPart {
    let title = fit(&label.title, title_width);
    // The active tab is a solid pill: black on the accent, so the eye
    // finds where it is in one glance.
    let pill = Style::new()
        .fg(Color::Black)
        .bg(ACCENT)
        .add_modifier(Modifier::BOLD);
    let mut spans = if active {
        vec![
            Span::styled(format!("{} ", index + 1), pill),
            Span::styled(title, pill),
        ]
    } else {
        vec![Span::styled(
            format!("{0} {1}", index + 1, title),
            Style::new().fg(MUTED),
        )]
    };
    if label.working {
        spans.push(Span::styled(
            format!(" {}", spinner_frame(label.spin)),
            Style::new().fg(Color::Yellow),
        ));
    }
    if !active && label.finished {
        spans.push(Span::styled(" ●", Style::new().fg(Color::Green)));
    }
    if !active && label.asking {
        spans.push(Span::styled(
            " ?",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    BarPart {
        spans,
        target: Some(TabTarget::Switch(index)),
    }
}

/// The fallback with one label and the counts of the tabs hidden beside it.
fn active_parts(labels: &[TabLabel], active: usize, room: usize) -> Vec<BarPart> {
    let Some(label) = labels.get(active) else {
        return Vec::new();
    };
    let before = active;
    let after = labels.len().saturating_sub(active + 1);
    let mut fixed = 2 + 2; // "<n> " and " ×"
    fixed += if before > 0 { 3 } else { 0 };
    fixed += if after > 0 { 3 } else { 0 };
    fixed += if label.working { 2 } else { 0 };
    let title_width = room.saturating_sub(fixed).max(1);

    let mut parts = Vec::new();
    if before > 0 {
        parts.push(arrow_part(
            &format!("‹{active} "),
            TabTarget::Switch(active - 1),
        ));
    }
    parts.push(switch_part(active, label, title_width, true));
    parts.push(BarPart {
        spans: vec![Span::styled(" ×", Style::new().fg(MUTED))],
        target: Some(TabTarget::Close(active)),
    });
    if after > 0 {
        parts.push(arrow_part(
            &format!(" {after}›"),
            TabTarget::Switch(active + 1),
        ));
    }
    parts
}

fn arrow_part(text: &str, target: TabTarget) -> BarPart {
    let spans = vec![Span::styled(text.to_string(), Style::new().fg(MUTED))];
    BarPart {
        spans,
        target: Some(target),
    }
}

/// Lays the parts out after the leading space, dropping whole parts from the
/// end while they overflow, and always appends `+ New`.
fn assemble(mut parts: Vec<BarPart>, room: usize) -> TabBar {
    while parts.iter().map(BarPart::width).sum::<usize>() > room {
        parts.pop();
    }
    let mut spans = vec![Span::raw(" ")];
    let mut targets = Vec::new();
    let mut column = 1usize;
    for part in parts {
        if let Some(target) = part.target {
            targets.push((to_u16(column)..to_u16(column + part.width()), target));
        }
        column += part.width();
        spans.extend(part.spans);
    }
    targets.push((to_u16(column + 3)..to_u16(column + 8), TabTarget::New));
    spans.push(Span::raw("   "));
    spans.push(Span::styled(
        "+",
        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(" New", Style::new().fg(ACCENT)));
    TabBar {
        line: Line::from(spans),
        targets,
    }
}

/// Below nine columns only ` + New` fits; there are no labels to click.
fn narrow_bar(width: usize) -> TabBar {
    if width >= 6 {
        return TabBar {
            line: Line::from(vec![
                Span::raw(" "),
                Span::styled("+", Style::new().fg(ACCENT)),
                Span::styled(" New", Style::new().fg(MUTED)),
            ]),
            targets: vec![(1..6, TabTarget::New)],
        };
    }
    let text: String = " + New".chars().take(width).collect();
    TabBar {
        line: Line::from(text),
        targets: Vec::new(),
    }
}

/// How far the conversation scrolls: the rows between its first row and the
/// bottom, and the rows a page key moves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrollBounds {
    pub max: usize,
    pub page: usize,
    /// Where the conversation's text was drawn, in screen cells: the
    /// screen turns a mouse selection back into text with it.
    pub area: Rect,
    /// The first conversation row this frame shows, counted from the
    /// top of the whole conversation, which is `total` rows long. The
    /// screen maps a mouse's screen cell to a content row with these.
    pub start: usize,
    pub total: usize,
}

/// Draws one frame and returns the conversation's scroll limits.
pub fn render(view: &View, frame: &mut Frame) -> ScrollBounds {
    let chat = view.chat;
    let full = frame.area();
    let [bar, title, body, input, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(input_box_height(chat, full)),
        Constraint::Length(1),
    ])
    .areas(full);

    frame.render_widget(Paragraph::new(view.bar.clone()), bar);
    render_title(view, frame, title);
    let bounds = if body.width >= MIN_PANEL_COLS && body.height >= 8 {
        let panel = if full.width >= WIDE_PANEL_COLS {
            WIDE_PANEL_WIDTH
        } else {
            PANEL_WIDTH
        };
        let [left, right] =
            Layout::horizontal([Constraint::Min(20), Constraint::Length(panel)]).areas(body);
        let bounds = render_conversation(chat, frame, left);
        render_panel(chat, frame, right);
        bounds
    } else {
        render_conversation(chat, frame, body)
    };
    render_input(
        chat,
        frame,
        input,
        view.modal.is_some() || chat.question_modal_open(),
    );
    render_footer(chat, frame, footer);

    if let Some(diff) = &chat.diff {
        render_diff_view(diff, frame, full);
    } else if let Some(picker) = &chat.picker {
        render_picker_view(&picker.view(), frame, full);
    } else if let Some(modal) = &view.modal {
        render_picker_view(modal, frame, full);
    } else if let Some(question) = question_view(chat, full.width) {
        render_picker_view(&question, frame, full);
    } else {
        render_slash_popup(chat, frame, input, full);
    }
    bounds
}

fn render_title(view: &View, frame: &mut Frame, area: Rect) {
    let left = vec![
        Span::styled(" ◣", Style::new().fg(ACCENT)),
        Span::raw(" "),
        Span::styled("onerig", Style::new().add_modifier(Modifier::BOLD)),
        Span::styled(
            format!(" v{}", env!("CARGO_PKG_VERSION")),
            Style::new().fg(MUTED),
        ),
    ];
    frame.render_widget(Paragraph::new(Line::from(left)), area);

    let mut right = status_spans(view);
    right.push(Span::raw(" "));
    let right = Paragraph::new(Line::from(right)).alignment(Alignment::Right);
    frame.render_widget(right, area);
}

fn status_spans(view: &View) -> Vec<Span<'static>> {
    let chat = view.chat;
    let (text, color) = match (&chat.main_busy, chat.side_busy) {
        (Some(main), true) => (format!("{} {main} + btw", chat.spinner()), Color::Yellow),
        (Some(main), false) => (format!("{} {main}", chat.spinner()), Color::Yellow),
        (None, true) => (format!("{} btw", chat.spinner()), Color::Yellow),
        (None, false) if chat.waiting_plan.is_some() => {
            ("◇ plan waiting · /go".to_string(), Color::Magenta)
        }
        (None, false) => ("○ ready".to_string(), Color::Green),
    };
    let mut spans = vec![Span::styled(text, Style::new().fg(color))];
    if let Some(run) = &chat.active_run
        && !run.tasks.is_empty()
    {
        let current = run
            .tasks
            .iter()
            .filter(|(_, mark)| matches!(mark, TaskMark::Done | TaskMark::Current))
            .count();
        let total = run.tasks.len();
        spans.push(Span::styled(
            format!("  t{current}/{total}"),
            Style::new().fg(MUTED),
        ));
    }
    if let Some(remote) = view.remote {
        let (text, color) = match remote {
            RemoteBadge::Telegram => ("remote: telegram", ACCENT),
            RemoteBadge::Retrying => ("remote: retrying", Color::Yellow),
            RemoteBadge::Web => ("remote: web", ACCENT),
            RemoteBadge::TelegramWeb => ("remote: telegram+web", ACCENT),
        };
        spans.push(Span::styled(format!("  {text}"), Style::new().fg(color)));
    }
    spans
}

/// Draws the conversation and returns how far it scrolls: its first row, and
/// one page, which is the rows a screen shows less the note's own row.
fn render_conversation(chat: &Chat, frame: &mut Frame, area: Rect) -> ScrollBounds {
    let area = Rect {
        x: area.x.saturating_add(1),
        // One column of margin on the left, one before the panel.
        width: area.width.saturating_sub(2),
        ..area
    };
    let width = usize::from(area.width).max(1);
    let mut rows = welcome_banner(chat, width);
    rows.extend(conversation_rows(&chat.lines, &chat.lanes, width));
    if chat.is_busy() {
        rows.push(Line::default());
        rows.push(busy_line(chat));
    }

    let scrolled = chat.scroll_from_bottom > 0 && area.height > 0;
    let text_area = Rect {
        height: if scrolled {
            area.height - 1
        } else {
            area.height
        },
        ..area
    };
    // The "more below" note takes a row while the owner scrolls, so the cap
    // counts that row too; otherwise the first row would never come into view.
    let reach = usize::from(area.height.saturating_sub(1));
    let top = rows.len().saturating_sub(reach);
    let total = rows.len();
    let (start, end) = visible_window(
        total,
        usize::from(text_area.height),
        chat.scroll_from_bottom,
    );
    frame.render_widget(Paragraph::new(rows[start..end].to_vec()), text_area);
    if let Some((from, to)) = chat.text_selection {
        paint_selection(frame.buffer_mut(), text_area, from, to, (start, end));
    }

    if scrolled {
        let note = Rect {
            y: area.y + area.height - 1,
            height: 1,
            ..area
        };
        frame.render_widget(
            Paragraph::new(Line::styled("↓ more below · PgDn", Style::new().fg(MUTED))),
            note,
        );
    }
    ScrollBounds {
        max: top,
        page: reach.max(1),
        area: text_area,
        start,
        total,
    }
}

/// Every row of the conversation as plain text, laid out at `width`:
/// the banner, the conversation's lines and the busy line. A mouse
/// selection is kept in these rows, so its text can be taken even for
/// rows scrolled out of the frame.
pub fn conversation_text_rows(chat: &Chat, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = welcome_banner(chat, width);
    rows.extend(conversation_rows(&chat.lines, &chat.lanes, width));
    if chat.is_busy() {
        rows.push(Line::default());
        rows.push(busy_line(chat));
    }
    rows.iter()
        .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect()
}

/// Marks the cells of a content selection reversed: positions are
/// (column, row), the column counted from the conversation's left and
/// the row from the top of the whole conversation. The frame shows
/// the content rows `window` = (start, end) on its own rows.
fn paint_selection(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    start: (u16, usize),
    head: (u16, usize),
    window: (usize, usize),
) {
    let (first, end) = window;
    if area.width == 0 || area.height == 0 || end <= first {
        return;
    }
    // Ordered by row first: the column only breaks a tie inside one row.
    let (a, b) = if (start.1, start.0) <= (head.1, head.0) {
        (start, head)
    } else {
        (head, start)
    };
    let last_col = area.width.saturating_sub(1);
    let cell_col = |column: u16| area.left() + column.min(last_col);
    let top = a.1.max(first);
    let bottom = b.1.min(end - 1);
    for row in top..=bottom {
        let Ok(offset) = u16::try_from(row - first) else {
            continue;
        };
        let y = area.top() + offset;
        let from = if row == a.1 {
            cell_col(a.0)
        } else {
            area.left()
        };
        let to = if row == b.1 {
            cell_col(b.0)
        } else {
            area.left() + last_col
        };
        for x in from..=to {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.modifier.insert(Modifier::REVERSED);
            }
        }
    }
}

/// The conversation rows `(start, end)` a frame of `height` rows shows
/// when scrolled `scroll_from_bottom` rows up from the end.
fn visible_window(rows: usize, height: usize, scroll_from_bottom: usize) -> (usize, usize) {
    // A scroll past the first row (a line trimmed between two draws) shows
    // the top page rather than an empty screen.
    let scroll = scroll_from_bottom.min(rows.saturating_sub(height.max(1)));
    let end = rows - scroll;
    (end.saturating_sub(height), end)
}

fn welcome_banner(chat: &Chat, width: usize) -> Vec<Line<'static>> {
    let ver = env!("CARGO_PKG_VERSION");
    let sail = Style::new().fg(ACCENT);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    if width < 54 {
        let mut lines = vec![
            Line::from(vec![
                Span::raw("▌"),
                Span::styled("▙", sail),
                Span::styled(format!(" onerig  v{ver}"), bold),
            ]),
            Line::styled("type / for commands · /model", Style::new().fg(MUTED)),
        ];
        if let Some(note) = &chat.update_note {
            lines.push(update_banner_line(note, false));
        }
        lines.push(Line::from(""));
        return lines;
    }
    let info = [
        format!("  onerig  v{ver}"),
        "  one rig for every agent harness".into(),
        format!("  {}", chat.role_summary[0]),
        format!("  {}", chat.role_summary[2]),
        "  type / for commands · /model to configure".into(),
    ];
    let mut lines: Vec<Line<'static>> = RIG
        .iter()
        .zip(info)
        .enumerate()
        .map(|(i, ((mast, cloth), text))| {
            let info_style = if i == 0 {
                bold
            } else if i == 1 || i == 4 {
                Style::new().fg(MUTED)
            } else {
                Style::default()
            };
            let pad = RIG_WIDTH - mast.chars().count() - cloth.chars().count();
            Line::from(vec![
                Span::raw(*mast),
                Span::styled(format!("{cloth}{}", " ".repeat(pad)), sail),
                Span::styled(text, info_style),
            ])
        })
        .collect();
    if let Some(note) = &chat.update_note {
        lines.push(update_banner_line(note, true));
    }
    lines.push(Line::from(""));
    lines
}

/// The one banner line a newer release adds (design section 6.8).
fn update_banner_line(note: &str, indent: bool) -> Line<'static> {
    let mut spans = Vec::new();
    if indent {
        spans.push(Span::raw(" ".repeat(13)));
    }
    spans.push(Span::styled("/update", Style::new().fg(ACCENT)));
    spans.push(Span::styled(
        format!(" to install v{note}"),
        Style::new().fg(MUTED),
    ));
    Line::from(spans)
}

fn render_panel(chat: &Chat, frame: &mut Frame, area: Rect) {
    let desired = u16::try_from(chat.lanes.len() + chat.role_summary.len() + 5).unwrap_or(10);
    let lanes_len = desired.min(area.height.saturating_sub(4));
    let [tasks_area, lanes_area] =
        Layout::vertical([Constraint::Min(4), Constraint::Length(lanes_len)]).areas(area);

    let tasks = Paragraph::new(panel_task_lines(chat, tasks_area)).block(tasks_block(chat));
    frame.render_widget(tasks, tasks_area);

    let lanes_title = if chat.has_session_models {
        " Lanes · session "
    } else {
        " Lanes "
    };
    let lanes = Paragraph::new(panel_lane_lines(chat, lanes_area))
        .block(style::frame().title(Line::from(lanes_title).fg(ACCENT).bold()));
    frame.render_widget(lanes, lanes_area);
}

fn tasks_block(chat: &Chat) -> Block<'static> {
    let block = style::frame().title(Line::from(" Tasks ").fg(ACCENT).bold());
    if let Some(run) = &chat.active_run {
        let done = run
            .tasks
            .iter()
            .filter(|(_, mark)| *mark == TaskMark::Done)
            .count();
        return block.title(Line::from(format!(" {done}/{} ", run.tasks.len())).right_aligned());
    }
    if chat.waiting_plan.is_some() {
        return block.title(Line::from(" proposed ").right_aligned());
    }
    block
}

fn panel_columns(area: Rect) -> usize {
    usize::from(area.width.saturating_sub(2)).saturating_sub(1)
}

fn panel_task_lines(chat: &Chat, area: Rect) -> Vec<Line<'static>> {
    let width = panel_columns(area);
    if let Some(run) = &chat.active_run {
        let mut lines: Vec<Line<'static>> = run
            .tasks
            .iter()
            .enumerate()
            .map(|(i, (title, mark))| task_row(i + 1, title, mark, width))
            .collect();
        if !run.usage.is_empty() {
            lines.push(Line::styled(
                format!(
                    " {}",
                    fit(&format!("run {}", run.usage.tokens_line()), width)
                ),
                Style::new().fg(MUTED),
            ));
            lines.push(Line::styled(
                format!(" {}", fit(&run.usage.cost_line(), width)),
                Style::new().fg(MUTED),
            ));
        }
        return lines;
    }
    if let Some(waiting) = &chat.waiting_plan {
        return waiting
            .plan
            .tasks
            .iter()
            .enumerate()
            .map(|(i, task)| {
                task_line(
                    "·",
                    Style::new().fg(MUTED),
                    &format!(" t{} {}", i + 1, task.title),
                    Style::default(),
                    width,
                )
            })
            .collect();
    }
    vec![Line::styled(" (no active plan)", Style::new().fg(MUTED))]
}

fn task_row(number: usize, title: &str, mark: &TaskMark, width: usize) -> Line<'static> {
    let (icon, icon_style, text_style) = match mark {
        TaskMark::Done => ("✓", Style::new().fg(Color::Green), Style::new().fg(MUTED)),
        TaskMark::Current => (
            "▸",
            Style::new().fg(ACCENT),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        TaskMark::Waiting => ("·", Style::new().fg(MUTED), Style::new().fg(MUTED)),
    };
    task_line(
        icon,
        icon_style,
        &format!(" t{number} {title}"),
        text_style,
        width,
    )
}

fn task_line(
    icon: &str,
    icon_style: Style,
    text: &str,
    text_style: Style,
    width: usize,
) -> Line<'static> {
    Line::from(vec![
        Span::raw(" "),
        Span::styled(icon.to_string(), icon_style),
        Span::styled(fit(text, width.saturating_sub(1)), text_style),
    ])
}

fn panel_lane_lines(chat: &Chat, area: Rect) -> Vec<Line<'static>> {
    let width = panel_columns(area);
    let summary_style = Style::new().fg(MUTED);
    let mut lines: Vec<Line<'static>> = chat
        .role_summary
        .iter()
        .map(|summary| Line::styled(format!(" {}", fit(summary, width)), summary_style))
        .collect();
    if !chat.session_usage.is_empty() {
        lines.push(Line::styled(
            format!(
                " {}",
                fit(
                    &format!("session {}", chat.session_usage.tokens_line()),
                    width
                )
            ),
            summary_style,
        ));
        lines.push(Line::styled(
            format!(" {}", fit(&chat.session_usage.cost_line(), width)),
            summary_style,
        ));
    }
    lines.push(Line::default());
    for lane in &chat.lanes {
        let row = lane_row(lane, who_color(&lane.name, &chat.lanes), width);
        let mut spans = vec![Span::raw(" ")];
        spans.extend(row.spans);
        lines.push(Line::from(spans));
    }
    lines
}

/// The columns one row of the input's text has, the frame's borders and the
/// two columns of the prompt taken out.
fn input_text_width(width: u16) -> usize {
    usize::from(width.saturating_sub(4)).max(1)
}

/// The input's rows: a `\n` (Shift+Enter) starts a new row and every line is
/// hard wrapped at the text width. `input_caret` gives the caret's place in
/// them.
fn input_wrapped(input: &str, width: usize) -> Vec<String> {
    let lines: Vec<&str> = input.split('\n').collect();
    let last = lines.len() - 1;
    let mut rows: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let mut wrapped: Vec<String> = chars
            .chunks(width)
            .map(|chunk| chunk.iter().collect())
            .collect();
        if wrapped.is_empty() {
            // An empty line still has a row for the caret.
            wrapped.push(String::new());
        } else if index == last && chars.len().is_multiple_of(width) {
            // A caret after the last character of a full row sits on a row of
            // its own.
            wrapped.push(String::new());
        }
        rows.extend(wrapped);
    }
    rows
}

/// The character index each `input_wrapped` row starts at, so the
/// selection (in characters) can be highlighted on the drawn rows.
fn input_row_starts(input: &str, width: usize) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut line_start = 0;
    let lines: Vec<&str> = input.split('\n').collect();
    let last = lines.len() - 1;
    for (index, line) in lines.iter().enumerate() {
        let chars = line.chars().count();
        for chunk in 0..chars.div_ceil(width).max(1) {
            starts.push(line_start + chunk * width);
        }
        if index == last && chars > 0 && chars.is_multiple_of(width) {
            // The extra row a full last line gives the caret.
            starts.push(line_start + chars);
        }
        line_start += chars + 1;
    }
    starts
}

/// One row of the input as spans: the selected part reversed, so
/// Shift+Left or Ctrl+Shift+Right shows what the next key replaces.
fn selected_spans(
    text: &str,
    row_start: usize,
    selection: Option<(usize, usize)>,
) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let Some((low, high)) = selection else {
        return vec![Span::raw(text.to_string())];
    };
    let row_end = row_start + chars.len();
    let a = low.clamp(row_start, row_end) - row_start;
    let b = high.clamp(row_start, row_end) - row_start;
    if a >= b {
        return vec![Span::raw(text.to_string())];
    }
    let part = |range: std::ops::Range<usize>| -> String { chars[range].iter().collect() };
    vec![
        Span::raw(part(0..a)),
        Span::styled(part(a..b), Style::new().add_modifier(Modifier::REVERSED)),
        Span::raw(part(b..chars.len())),
    ]
}

/// The caret's `(row, column)` in `input_wrapped`'s rows for a character
/// index: each line before the caret's moves the row on by its wrapped rows,
/// and a line break starts a row of its own.
fn input_caret(input: &str, cursor: usize, width: usize) -> (usize, usize) {
    let mut row = 0;
    let mut start = 0;
    let lines: Vec<&str> = input.split('\n').collect();
    let last = lines.len() - 1;
    for (index, line) in lines.iter().enumerate() {
        let len = line.chars().count();
        if index == last || cursor <= start + len {
            let within = cursor.saturating_sub(start);
            return (row + within / width, within % width);
        }
        row += len.div_ceil(width).max(1);
        start += len + 1;
    }
    (row, 0)
}

/// The rows the input box takes: its frame and the text's wrapped rows, up to
/// the cap and never more than the screen can give it.
fn input_box_height(chat: &Chat, screen: Rect) -> u16 {
    let rows = input_wrapped(&chat.input, input_text_width(screen.width)).len();
    let room = usize::from(screen.height.saturating_sub(6)).max(1);
    to_u16(rows.min(MAX_INPUT_ROWS).min(room)) + INPUT_BORDER_ROWS
}

/// The rows of the input the box shows, and where they start: the caret's row
/// stays in view, the rows above it go first.
fn input_window(rows: usize, height: u16, cursor_row: usize) -> (usize, usize) {
    let visible = usize::from(height.saturating_sub(INPUT_BORDER_ROWS)).max(1);
    let start = (cursor_row + 1)
        .saturating_sub(visible)
        .min(rows.saturating_sub(1));
    let shown = visible.min(rows - start).max(1);
    (start, shown)
}

fn render_input(chat: &Chat, frame: &mut Frame, area: Rect, modal: bool) {
    let width = input_text_width(area.width);
    let rows = input_wrapped(&chat.input, width);
    let starts = input_row_starts(&chat.input, width);
    let (cursor_row, column) = input_caret(&chat.input, chat.cursor, width);
    let (start, shown) = input_window(rows.len(), area.height, cursor_row);
    let selection = chat.selection();
    let empty = chat.input.is_empty() && chat.picker.is_none() && !modal;
    let lines: Vec<Line<'static>> = rows[start..start + shown]
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let row = start + index;
            let lead = if row == 0 {
                Span::styled(
                    INPUT_PROMPT,
                    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                )
            } else {
                Span::raw(INPUT_INDENT)
            };
            let mut spans = vec![lead];
            if row == 0 && empty {
                spans.push(Span::styled(INPUT_PLACEHOLDER, Style::new().fg(MUTED)));
            } else {
                spans.extend(selected_spans(
                    text,
                    starts.get(row).copied().unwrap_or(0),
                    selection,
                ));
            }
            Line::from(spans)
        })
        .collect();
    // The frame says whose turn it is: amber while an agent works, magenta
    // for a plan waiting on `/go`, the accent when the input is the owner's.
    let frame_color = if chat.is_busy() {
        Color::Yellow
    } else if chat.waiting_plan.is_some() {
        Color::Magenta
    } else {
        ACCENT
    };
    let mut block = style::frame()
        .border_style(Style::new().fg(frame_color))
        .title(Line::from(chat.context_chip.clone()).style(Style::new().fg(MUTED)));
    if let Some(status) = input_status_title(chat) {
        block = block.title(status);
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
    if chat.picker.is_none() && !modal && area.width > 4 && area.height > 2 {
        let prompt = to_u16(INPUT_INDENT.len());
        let column = to_u16(column);
        let max_x = area.x + area.width.saturating_sub(2);
        let x = (area.x + 1 + prompt + column).min(max_x);
        let y = area.y + 1 + to_u16(cursor_row - start);
        frame.set_cursor_position((x, y));
    }
}

/// The working state in the input's top border: the spinner, the action and
/// its elapsed time, right-aligned beside the context chip, so the box itself
/// says the turn is running.
fn input_status_title(chat: &Chat) -> Option<Line<'static>> {
    let label = match (&chat.main_busy, chat.side_busy) {
        (Some(main), true) => format!("{main} + btw"),
        (Some(main), false) => main.clone(),
        (None, true) => "btw".to_string(),
        (None, false) => return None,
    };
    let mut spans = vec![Span::styled(
        format!(" {} {}", chat.spinner(), label),
        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
    )];
    if let Some(elapsed) = chat.busy_for() {
        spans.push(Span::styled(
            format!(" · {} ", busy_time(elapsed)),
            Style::new().fg(MUTED),
        ));
    } else {
        spans.push(Span::raw(" "));
    }
    Some(Line::from(spans).right_aligned())
}

/// How long an action has been running, short enough for the status line.
fn busy_time(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// The line under the conversation that says an action is running, so it is
/// seen the moment it starts.
fn busy_line(chat: &Chat) -> Line<'static> {
    let label = chat.main_busy.as_deref().unwrap_or("btw");
    let mut spans = vec![
        Span::styled(
            format!("{} ", chat.spinner()),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{label} is working"),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ];
    let mut tail = String::new();
    if let Some(elapsed) = chat.busy_for() {
        tail.push_str(&format!(" · {}", busy_time(elapsed)));
    }
    if chat.main_busy.is_some() {
        tail.push_str(" · /stop to cancel");
    }
    if !tail.is_empty() {
        spans.push(Span::styled(tail, Style::new().fg(MUTED)));
    }
    Line::from(spans)
}

fn render_footer(chat: &Chat, frame: &mut Frame, area: Rect) {
    let hints: &[(&str, &str)] = if chat.question_modal_open() {
        &[
            ("Enter", "choose"),
            ("1-9", "pick"),
            ("type", "own answer"),
            ("Esc", "decline"),
        ]
    } else if chat.main_busy.is_some() {
        &[
            ("/btw <q>", "ask meanwhile"),
            ("/stop", "cancel"),
            ("/quit", "exit"),
            ("PgUp/PgDn", "scroll"),
        ]
    } else if chat.waiting_plan.is_some() {
        &[
            ("/go", "approve plan"),
            ("/model", "providers"),
            ("@lane <task>", "one lane"),
            ("/quit", "exit"),
        ]
    } else {
        &[
            ("Enter", "send"),
            ("/model", "providers"),
            ("@lane <task>", "one lane"),
            ("PgUp/PgDn", "scroll"),
            ("/quit", "exit"),
        ]
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    if let Some(note) = &chat.update_note {
        // The banner's note scrolls away with the conversation; the footer
        // keeps the update line in view for as long as one is available.
        spans.push(Span::styled(" /update", Style::new().fg(ACCENT)));
        spans.push(Span::styled(
            format!(" to install v{note}"),
            Style::new().fg(MUTED),
        ));
        spans.push(Span::styled("  ·  ", Style::new().fg(MUTED)));
    }
    if !chat.later.is_empty() {
        spans.push(Span::styled(" /queue", Style::new().fg(ACCENT)));
        spans.push(Span::styled(
            format!(" {} waiting  ·  ", chat.later.len()),
            Style::new().fg(MUTED),
        ));
    }
    spans.extend(hint_spans(hints));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn hint_spans(hints: &[(&str, &str)]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, (key, description)) in hints.iter().enumerate() {
        if i == 0 {
            spans.push(Span::raw(" "));
        } else {
            spans.push(Span::styled("  ·  ", Style::new().fg(MUTED)));
        }
        spans.push(Span::styled((*key).to_string(), Style::new().fg(ACCENT)));
        spans.push(Span::styled(
            format!(" {description}"),
            Style::new().fg(MUTED),
        ));
    }
    spans
}

/// The last row of the question chooser: choosing it puts the caret in
/// the input box, so the owner answers in their own words.
const QUESTION_TYPE_ROW: &str = "✎ Type your own answer…";

/// The lead's open question as a modal picker: the question's own
/// lines wrapped to the popup's measure, its numbered choices, and the
/// typing row last. `None` while the owner is typing (the input box is
/// theirs again). Wrapping to real rows matters: `picker_popup` sizes
/// itself by `lines.len()`, so unwrapped prose overflowed the box and
/// pushed the choices out of sight.
fn question_view(chat: &Chat, screen_width: u16) -> Option<PickerView> {
    let (text, choices) = chat.pending_question.as_ref()?;
    if chat.question_typing {
        return None;
    }
    let width = question_text_width(screen_width);
    let mut lines: Vec<PickerLine> = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        for row in wrap_words(line.trim(), width) {
            lines.push(PickerLine {
                text: row,
                selected: false,
            });
        }
    }
    if lines.is_empty() {
        lines.push(PickerLine {
            text: "(no question text)".to_string(),
            selected: false,
        });
    }
    lines.push(PickerLine {
        text: String::new(),
        selected: false,
    });
    for (index, choice) in choices.iter().enumerate() {
        lines.push(PickerLine {
            text: format!("{}. {choice}", index + 1),
            selected: index == chat.question_selected,
        });
    }
    lines.push(PickerLine {
        text: QUESTION_TYPE_ROW.to_string(),
        selected: chat.question_selected >= choices.len(),
    });
    Some(PickerView {
        title: " Lead asks ".to_string(),
        lines,
        footer: "Enter choose · type to answer · Esc decline".to_string(),
    })
}

/// The text width inside the question chooser's popup for a screen this
/// wide: the xlarge class capped two columns inside the screen, minus the
/// frame's two border columns and the ` ▸ ` row prefix.
fn question_text_width(screen_width: u16) -> usize {
    let popup = usize::from(screen_width.saturating_sub(2).min(MODAL_XLARGE as u16)).max(12);
    popup.saturating_sub(5).max(8)
}

/// Splits `text` into rows no wider than `width` columns, at spaces and
/// inside a word longer than a whole row (a path or URL).
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for word in text.split_whitespace() {
        let mut chars: Vec<char> = word.chars().collect();
        let gap = usize::from(current_len > 0);
        if current_len + gap + chars.len() <= width {
            if gap == 1 {
                current.push(' ');
            }
            current_len += gap + chars.len();
            current.extend(chars);
            continue;
        }
        if !current.is_empty() {
            rows.push(std::mem::take(&mut current));
        }
        while chars.len() > width {
            rows.push(chars[..width].iter().collect());
            chars.drain(..width);
        }
        current_len = chars.len();
        current = chars.into_iter().collect();
    }
    if !current.is_empty() {
        rows.push(current);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

/// Wraps a picker line to `width` without trimming it: the first row keeps
/// the line's own leading and inner spacing, and a word longer than a row
/// is split. `width` counts characters.
fn wrap_picker_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return vec![text.to_string()];
    }
    let mut rows = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        if chars.len() - start <= width {
            rows.push(chars[start..].iter().collect());
            break;
        }
        let limit = start + width;
        let space = (start..limit)
            .rev()
            .find(|&index| chars[index] == ' ')
            .filter(|&index| index > start);
        let split = match space {
            Some(space) => {
                rows.push(chars[start..space].iter().collect());
                space + 1
            }
            None => {
                rows.push(chars[start..limit].iter().collect());
                limit
            }
        };
        start = split;
    }
    rows
}

/// One drawn row of a picker item: wrapped continuation rows carry the
/// item's selection but no arrow.
struct PickerRow {
    text: String,
    selected: bool,
    arrow: bool,
}

/// Turns picker items into the rows the popup draws for `inner_width`:
/// a line longer than the text measure (`inner_width - 3` for the ` ▸ `
/// prefix) is word-wrapped into continuation rows. Sizing, `list_window`
/// and rendering all count these rows, so a wrapped list still keeps the
/// selected item in view instead of clipping it below the border.
fn picker_rows(lines: &[PickerLine], inner_width: usize) -> Vec<PickerRow> {
    let text_width = inner_width.saturating_sub(3).max(1);
    let mut rows = Vec::new();
    for line in lines {
        let wrapped = wrap_picker_text(&line.text, text_width);
        for (index, text) in wrapped.into_iter().enumerate() {
            rows.push(PickerRow {
                text,
                selected: line.selected,
                arrow: index == 0,
            });
        }
    }
    rows
}

/// The slice of a list a popup of `room` rows shows: the selected row
/// stays in view, and rows out of view are counted on `↑ N more` /
/// `↓ N more` lines that take one row each from the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ListWindow {
    start: usize,
    end: usize,
    above: usize,
    below: usize,
}

fn list_window(total: usize, selected: usize, room: usize) -> ListWindow {
    let room = room.max(1);
    if total <= room {
        return ListWindow {
            start: 0,
            end: total,
            above: 0,
            below: 0,
        };
    }
    let selected = selected.min(total - 1);
    // Two rows are kept for the `more` lines of a list cut on both
    // sides; a side with nothing hidden hands its row to one more item.
    let items = room.saturating_sub(2).max(1);
    let start = selected.saturating_sub(items / 2).min(total - items);
    let mut window = ListWindow {
        start,
        end: start + items,
        above: start,
        below: total - (start + items),
    };
    if room >= 3 {
        if window.above == 0 && window.below > 0 {
            window.end += 1;
            window.below = total - window.end;
        } else if window.below == 0 && window.above > 0 {
            window.start -= 1;
            window.above = window.start;
        }
    }
    window
}

/// Dialog width classes: medium, large, xlarge (the OpenCode sizes).
const MODAL_MEDIUM: usize = 60;
const MODAL_LARGE: usize = 88;
const MODAL_XLARGE: usize = 116;

/// How wide a picker's content wants to be: its longest row, title or
/// footer plus the frame's padding.
fn modal_content_width(view: &PickerView) -> usize {
    view.lines
        .iter()
        .map(|line| line.text.chars().count())
        .chain([view.title.chars().count(), view.footer.chars().count()])
        .max()
        .unwrap_or(0)
        + 4
}

fn modal_desired_width(content: usize) -> u16 {
    if content > MODAL_LARGE {
        MODAL_XLARGE as u16
    } else if content > MODAL_MEDIUM {
        MODAL_LARGE as u16
    } else {
        MODAL_MEDIUM as u16
    }
}

/// The popup rectangle for a picker: 60, 88 or 116 columns by its content,
/// capped two columns inside the screen; short screens (under 18 rows) drop
/// the blank row above the footer before a list row is cut.
fn picker_popup(area: Rect, view: &PickerView) -> Option<Rect> {
    if area.width < 12 || area.height < 5 {
        return None;
    }
    let desired = modal_desired_width(modal_content_width(view));
    let cap = area.width.saturating_sub(2);
    let width = desired.min(cap).max(12.min(area.width));
    let overhead = if area.height < 18 { 3 } else { 4 };
    let max_h = area.height.saturating_sub(2).max(5);
    let inner_width = usize::from(width.saturating_sub(2)).max(1);
    let rows = picker_rows(&view.lines, inner_width).len();
    let height = u16::try_from(rows)
        .unwrap_or(14)
        .saturating_add(overhead)
        .clamp(5, max_h);
    Some(Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    })
}

/// One footer chunk `Key description` as an accent key and muted rest; a
/// chunk that is prose (`mode: …`) stays muted.
fn footer_part_spans(part: &str) -> Vec<Span<'static>> {
    match part.split_once(' ') {
        Some((key, rest)) if !key.ends_with(':') => vec![
            Span::styled(
                key.to_string(),
                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {rest}"), Style::new().fg(MUTED)),
        ],
        _ => vec![Span::styled(part.to_string(), Style::new().fg(MUTED))],
    }
}

fn footer_parts_spans(parts: &[&str]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled("  ", Style::new().fg(MUTED)));
        }
        spans.extend(footer_part_spans(part));
    }
    spans
}

/// A dialog footer split like OpenCode's: secondary hints on the left and
/// the primary action(s) (`Enter …`, `y …`) right-aligned, keys in the
/// accent. A footer without chunks stays one muted line.
fn dialog_footer(footer: &str, width: usize) -> Line<'static> {
    let parts: Vec<&str> = footer.split("  ").filter(|part| !part.is_empty()).collect();
    let primary = |part: &str| part.starts_with("Enter") || part.starts_with("y ");
    let left: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|part| !primary(part))
        .collect();
    let right: Vec<&str> = parts.iter().copied().filter(|part| primary(part)).collect();
    if parts.len() < 2 || right.is_empty() {
        return Line::styled(fit(&format!(" {footer}"), width), Style::new().fg(MUTED));
    }
    let left_text = left.join("  ");
    let right_text = right.join("  ");
    let gap = if left.is_empty() { 0 } else { 2 };
    let used = 1 + left_text.chars().count() + gap + right_text.chars().count();
    if used > width {
        return Line::styled(fit(&format!(" {footer}"), width), Style::new().fg(MUTED));
    }
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    spans.extend(footer_parts_spans(&left));
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used) + gap)));
    spans.extend(footer_parts_spans(&right));
    Line::from(spans)
}

fn render_picker_view(view: &PickerView, frame: &mut Frame, area: Rect) {
    let Some(popup) = picker_popup(area, view) else {
        return;
    };
    let tight = area.height < 18;
    let inner_width = usize::from(popup.width.saturating_sub(2)).max(1);
    let overhead = if tight { 3 } else { 4 };
    let room = usize::from(popup.height.saturating_sub(overhead)).max(1);
    frame.render_widget(Clear, popup);

    let rows = picker_rows(&view.lines, inner_width);
    let total = rows.len();
    let first = rows.iter().position(|row| row.selected).unwrap_or(0);
    let last = rows.iter().rposition(|row| row.selected).unwrap_or(first);
    let selected = first + (last - first) / 2;
    let window = list_window(total, selected, room);
    let more = |count: usize, arrow: &str| {
        Line::styled(format!("   {arrow} {count} more"), Style::new().fg(MUTED))
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    if window.above > 0 {
        lines.push(more(window.above, "↑"));
    }
    for item in &rows[window.start..window.end] {
        let prefix = if item.selected && item.arrow {
            " ▸ "
        } else {
            "   "
        };
        let style = if item.selected {
            Style::default()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD)
        } else if item.text.starts_with('✎') {
            Style::new().fg(MUTED).add_modifier(Modifier::ITALIC)
        } else {
            Style::default()
        };
        let mut text = format!("{prefix}{}", item.text);
        if item.selected {
            let used = text.chars().count();
            if used < inner_width {
                text.push_str(&" ".repeat(inner_width - used));
            }
        }
        lines.push(Line::styled(text, style));
    }
    if window.below > 0 {
        lines.push(more(window.below, "↓"));
    }
    if !tight {
        lines.push(Line::from(""));
    }
    lines.push(dialog_footer(&view.footer, inner_width));

    let block = style::frame()
        .border_style(Style::new().fg(ACCENT))
        .title(Line::from(view.title.clone()).fg(ACCENT).bold());
    let widget = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

/// The diff card's popup: the width class its widest row wants (up to 116
/// columns), capped inside the screen, sized to hold up to the whole screen.
fn diff_popup(area: Rect, view: &DiffView) -> Option<Rect> {
    if area.width < 20 || area.height < 7 {
        return None;
    }
    let widest = view
        .lines
        .iter()
        .map(|line| line.text.chars().count() + 9)
        .max()
        .unwrap_or(20)
        + 4;
    let desired = modal_desired_width(widest);
    let cap = area.width.saturating_sub(2);
    let width = desired.min(cap).max(20.min(area.width));
    let max_h = area.height.saturating_sub(2).max(7);
    let height = u16::try_from(view.lines.len())
        .unwrap_or(10)
        .saturating_add(2)
        .clamp(5, max_h);
    Some(Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    })
}

/// `/diff`'s card: the patch rows with a line-number gutter, hunk bars,
/// tinted added/removed rows, and a scrolling position in the bottom border.
fn render_diff_view(view: &DiffView, frame: &mut Frame, area: Rect) {
    let Some(popup) = diff_popup(area, view) else {
        return;
    };
    let inner_width = usize::from(popup.width.saturating_sub(2)).max(1);
    let room = usize::from(popup.height.saturating_sub(2)).max(1);
    frame.render_widget(Clear, popup);

    let total = view.lines.len();
    let start = view.scroll.min(total.saturating_sub(room));
    let end = (start + room).min(total);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for line in view.lines.get(start..end).unwrap_or(&[]) {
        let text = match line.number {
            Some(number)
                if matches!(
                    line.kind,
                    DiffLineKind::Added | DiffLineKind::Removed | DiffLineKind::Context
                ) =>
            {
                format!(" {:>4} │ {}", number, line.text)
            }
            _ => format!("  {}", line.text),
        };
        let style = match line.kind {
            DiffLineKind::File => Style::new().add_modifier(Modifier::BOLD),
            DiffLineKind::Meta => Style::new().fg(MUTED),
            DiffLineKind::Hunk => Style::new()
                .fg(ACCENT)
                .bg(DIFF_HUNK_BG)
                .add_modifier(Modifier::BOLD),
            DiffLineKind::Added => Style::new().fg(DIFF_ADD_FG).bg(DIFF_ADD_BG),
            DiffLineKind::Removed => Style::new().fg(DIFF_DEL_FG).bg(DIFF_DEL_BG),
            DiffLineKind::Context => Style::default(),
            DiffLineKind::Note => Style::new().fg(WARNING),
        };
        let filled = matches!(
            line.kind,
            DiffLineKind::Hunk | DiffLineKind::Added | DiffLineKind::Removed
        );
        let mut text = fit(&text, inner_width);
        if filled {
            let used = text.chars().count();
            if used < inner_width {
                text.push_str(&" ".repeat(inner_width - used));
            }
        }
        lines.push(Line::styled(text, style));
    }
    let footer = match total {
        0 => " Esc close ".to_string(),
        total if total > room => format!(
            " rows {}–{} of {} · ↑↓ PgUp/PgDn · Esc close ",
            start + 1,
            end,
            total
        ),
        _ => format!(" {total} rows · Esc close "),
    };
    let title = fit(
        &view.title,
        usize::from(popup.width.saturating_sub(4)).max(4),
    );
    let block = style::frame()
        .border_style(Style::new().fg(ACCENT))
        .title(Line::from(title).fg(ACCENT).bold())
        .title_bottom(Line::from(footer).right_aligned().fg(MUTED));
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn render_slash_popup(chat: &Chat, frame: &mut Frame, input: Rect, full: Rect) {
    let matches = chat.slash_matches();
    if matches.is_empty() || full.width < 20 {
        return;
    }
    // Below the tab bar and the status bar, so the two stay visible.
    let top = full.y.saturating_add(2);
    let available = input.y.saturating_sub(top);
    if available < 3 {
        return;
    }
    let selected = chat.slash_selected.min(matches.len() - 1);
    let height = u16::try_from(matches.len() + 2).unwrap_or(7).min(available);
    let visible = usize::from(height.saturating_sub(2));
    let offset = (selected + 1).saturating_sub(visible);
    let end = (offset + visible).min(matches.len());
    let width = full.width.saturating_sub(4).clamp(20, 68);
    let popup = Rect {
        x: full.x + 1,
        y: input.y.saturating_sub(height),
        width: width.min(full.width.saturating_sub(1)),
        height,
    };
    frame.render_widget(Clear, popup);
    let lines = slash_popup_lines(&matches[offset..end], selected - offset);
    let block = style::frame().border_style(Style::new().fg(ACCENT)).title(
        Line::from(" Commands (Tab fill · Enter run) ")
            .fg(ACCENT)
            .bold(),
    );
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn slash_popup_lines<'a>(matches: &[&'static SlashCommand], selected: usize) -> Vec<Line<'a>> {
    matches
        .iter()
        .enumerate()
        .map(|(i, cmd)| {
            let prefix = if i == selected { " ▸ " } else { "   " };
            let style = if i == selected {
                Style::default()
                    .add_modifier(Modifier::REVERSED)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Line::styled(
                format!("{prefix}{:<16} {}", cmd.usage, cmd.description),
                style,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::picker::PickerLine;
    use crate::chat::sessions::{SessionEntry, SessionPicker};
    use crate::chat::state::RunPanel;
    use onerig_core::config::{EXAMPLE, parse};
    use onerig_core::plan::{Plan, Task};
    use onerig_core::session::TranscriptEntry;
    use onerig_core::store::UsageTotals;
    use onerig_core::turn::Proposal;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;
    use std::time::{Duration, Instant};

    fn view(chat: &Chat) -> View<'_> {
        View {
            chat,
            bar: tab_bar(&[label("s1", false)], 0, 80).line,
            modal: None,
            remote: None,
        }
    }

    fn label(title: &str, working: bool) -> TabLabel {
        TabLabel {
            title: title.into(),
            working,
            spin: 0,
            finished: false,
            asking: false,
        }
    }

    #[test]
    fn a_finished_tab_keeps_a_dot_until_it_is_the_active_one() {
        let labels = vec![
            label("one", false),
            TabLabel {
                finished: true,
                ..label("two", false)
            },
        ];

        let behind = bar_text(&tab_bar(&labels, 0, 80));
        assert!(behind.contains("2 two ●"), "{behind}");

        let seen = bar_text(&tab_bar(&labels, 1, 80));
        assert!(!seen.contains('●'), "{seen}");
    }

    #[test]
    fn a_background_tab_waiting_on_a_question_is_marked_in_the_bar() {
        let labels = vec![
            label("one", false),
            TabLabel {
                asking: true,
                ..label("two", false)
            },
        ];

        let behind = bar_text(&tab_bar(&labels, 0, 80));
        assert!(behind.contains("2 two ?"), "{behind}");

        let seen = bar_text(&tab_bar(&labels, 1, 80));
        assert!(!seen.contains('?'), "{seen}");
    }

    /// The bar's text, its spans joined.
    fn bar_text(bar: &TabBar) -> String {
        bar.line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// The bar drawn alone in a one-row buffer, for the span colours.
    fn bar_buffer(labels: &[TabLabel], active: usize, width: u16) -> ratatui::buffer::Buffer {
        let bar = tab_bar(labels, active, width);
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(Paragraph::new(bar.line), frame.area()))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// The display columns `text` takes, as the bar counts them.
    fn cols(text: &str) -> u16 {
        u16::try_from(Span::raw(text).width()).expect("the width fits")
    }

    fn screen_buffer(chat: &Chat, width: u16, height: u16) -> ratatui::buffer::Buffer {
        screen_buffer_of(&view(chat), width, height)
    }

    fn screen_buffer_of(view: &View, width: u16, height: u16) -> ratatui::buffer::Buffer {
        screen_buffer_and_bounds_of(view, width, height).0
    }

    /// The frame's cells and the scroll limits it returned.
    fn screen_buffer_and_bounds_of(
        view: &View,
        width: u16,
        height: u16,
    ) -> (ratatui::buffer::Buffer, ScrollBounds) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut bounds = ScrollBounds::default();
        terminal
            .draw(|frame| {
                bounds = render(view, frame);
            })
            .unwrap();
        (terminal.backend().buffer().clone(), bounds)
    }

    /// The column where `needle` starts in a row, counted in characters.
    fn column_of(row: &str, needle: &str) -> u16 {
        let byte = row.find(needle).expect("the needle is in the row");
        u16::try_from(row[..byte].chars().count()).expect("the column fits")
    }

    /// Where needle first appears on screen, as (column, row).
    fn position_of(buffer: &ratatui::buffer::Buffer, needle: &str) -> (u16, u16) {
        let y = (0..buffer.area.height)
            .find(|&y| row_text(buffer, y).contains(needle))
            .expect("the text is on screen");
        (column_of(&row_text(buffer, y), needle), y)
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol().to_string())
            .collect()
    }

    /// Every row of the screen, top to bottom.
    fn screen_rows(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
        (0..buffer.area.height)
            .map(|y| row_text(buffer, y))
            .collect()
    }

    fn screen_text(chat: &Chat, width: u16, height: u16) -> String {
        screen_text_of(&view(chat), width, height)
    }

    fn screen_text_of(view: &View, width: u16, height: u16) -> String {
        let buffer = screen_buffer_of(view, width, height);
        (0..buffer.area.height)
            .map(|y| row_text(&buffer, y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_panel_at_80_cols_and_hides_it_below_80() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.apply_transcript(&TranscriptEntry::Owner {
            text: "add sub".into(),
            btw: false,
            remote: false,
        });
        chat.apply_transcript(&TranscriptEntry::Planner {
            text: "Proposed.".into(),
            plan: Some(Proposal {
                goal: "Add sub".into(),
                plan: Plan {
                    branch: None,
                    tasks: vec![Task {
                        id: "t1".into(),
                        title: "Add subtract".into(),
                        instructions: "do".into(),
                        acceptance: vec!["ok".into()],
                        lane: None,
                        from_owner: false,
                    }],
                },
            }),
            btw: false,
        });

        let wide = screen_text(&chat, 100, 22);
        let narrow = screen_text(&chat, 70, 22);

        assert!(wide.contains("proposed"));
        assert!(wide.contains("Lanes"));
        assert!(wide.contains("t1 Add subtract"));
        assert!(!narrow.contains("Lanes"));
        assert!(narrow.contains("❯ add sub"));
    }

    #[test]
    fn the_screen_has_rounded_frames_a_status_chip_and_coloured_bars() {
        for width in [80u16, 120] {
            let cfg = parse(EXAMPLE, false).unwrap();
            let mut chat = Chat::new(&cfg);
            chat.apply_transcript(&TranscriptEntry::Owner {
                text: "add sub".into(),
                btw: false,
                remote: false,
            });
            chat.main_busy = Some("run".into());

            let buffer = screen_buffer(&chat, width, 30);
            let screen = (0..buffer.area.height)
                .map(|y| row_text(&buffer, y))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(screen.contains('╭'));
            // A working tab turns a spinner instead of the idle dot.
            assert!(screen.contains("⠋ run"), "{screen}");
            assert!(screen.contains("⠋ run is working"), "{screen}");
            assert!(!screen.contains("○ ready"));

            let y = (0..buffer.area.height)
                .find(|&y| row_text(&buffer, y).contains("❯ add sub"))
                .expect("the owner message is on screen");
            let x = (0..buffer.area.width)
                .find(|&x| buffer[(x, y)].symbol() == "❯")
                .expect("the message has its prompt");
            assert_eq!(buffer[(x, y)].fg, ACCENT);
            assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));

            chat.main_busy = None;
            assert!(screen_text(&chat, width, 30).contains("○ ready"));
        }
    }

    #[test]
    fn scrolled_up_shows_more_below() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..60).map(|i| format!("onerig  line {i}")));

        chat.scroll_from_bottom = 1;
        let screen = screen_text(&chat, 100, 30);
        assert!(screen.contains("↓ more below"));
        let rows: Vec<&str> = screen.lines().collect();
        let note = rows
            .iter()
            .position(|row| row.contains("↓ more below"))
            .expect("the note is on screen");
        assert!(rows[note - 1].contains("line 58"));
        assert!(!screen.contains("line 59"));

        chat.scroll_from_bottom = 0;
        assert!(!screen_text(&chat, 100, 30).contains("↓ more below"));
    }

    #[test]
    fn a_wide_screen_gives_the_panel_room_to_show_the_model() {
        let model = "gemini-4-hydrogen-medium";
        let text = EXAMPLE.replace("model = \"opus\"", &format!("model = \"{model}\""));
        let cfg = parse(&text, false).unwrap();
        let chat = Chat::new(&cfg);
        let role_row = |screen: &str| -> Option<String> {
            screen
                .lines()
                .find(|row| row.trim_start().starts_with("│ plan: "))
                .map(str::to_string)
        };

        let narrow = role_row(&screen_text(&chat, 100, 30)).expect("the panel's role row");
        assert!(narrow.contains('…'), "36 columns cut it: {narrow}");

        let wide = role_row(&screen_text(&chat, 120, 30)).expect("the panel's role row");
        assert!(
            wide.contains(model),
            "50 columns show the model whole: {wide}"
        );
    }

    #[test]
    fn the_panel_ends_long_role_lines_with_an_ellipsis() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        assert!(chat.role_summary[0].chars().count() > 33);
        let expected = fit(&chat.role_summary[0], 33);
        assert!(expected.ends_with('…'));
        assert!(screen_text(&chat, 80, 30).contains(&expected));
    }

    #[test]
    fn a_wrapped_picker_list_keeps_the_selected_row_in_view() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let filler =
            "long session title words that need more than one row at this width ".repeat(2);
        let lines: Vec<PickerLine> = (0..12)
            .map(|index| PickerLine {
                text: format!("session {index} {filler} tail-{index}"),
                selected: index == 10,
            })
            .collect();
        let modal = PickerView {
            title: " Sessions · darphane ".into(),
            lines,
            footer: "Enter open · Esc close".into(),
        };
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|frame| {
                let view = View {
                    chat: &chat,
                    bar: tab_bar(&[label("s1", false)], 0, 120).line,
                    modal: Some(modal),
                    remote: None,
                };
                render(&view, frame);
            })
            .unwrap();

        let buffer = terminal.backend().buffer().clone();
        let text: String = (0..buffer.area.height)
            .map(|y| row_text(&buffer, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("tail-10"), "selected item shown: {text}");
        let (_, y) = position_of(&buffer, "tail-10");
        assert!(
            (0..120).any(|x| buffer[(x, y)].modifier.contains(Modifier::REVERSED)),
            "the selected item's row is highlighted"
        );
    }

    #[test]
    fn renders_model_picker_modal_when_open() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.open_picker(&cfg);

        let view = screen_text(&chat, 90, 22);

        assert!(view.contains("Models & Providers"));
        assert!(view.contains("opus"));
    }

    #[test]
    fn renders_rig_banner_slash_popup_and_adapts_on_resize() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);

        let startup_wide = screen_text(&chat, 100, 24);
        assert!(startup_wide.contains("█ ███████"));
        assert!(startup_wide.contains("onerig  v"));

        chat.input = "/".into();
        chat.cursor = 1;
        let with_slash = screen_text(&chat, 100, 24);
        assert!(with_slash.contains("Commands"));
        assert!(with_slash.contains("/model"));
        assert!(with_slash.contains("/btw <question>"));

        // Narrow & tiny resize never panics and stays responsive. The command
        // popup of ten rows now covers the banner at this height, so the input
        // is cleared first.
        chat.input.clear();
        chat.cursor = 0;
        let narrow = screen_text(&chat, 48, 14);
        assert!(narrow.contains("▌▙ onerig"), "narrow: {narrow}");
        chat.open_picker(&cfg);
        let tiny_picker = screen_text(&chat, 24, 9);
        assert!(tiny_picker.contains("Models"));
    }

    #[test]
    fn the_rig_has_a_mast_in_the_text_colour_and_a_sail_in_the_accent() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        let wide = screen_buffer(&chat, 100, 24);
        let y = (0..wide.area.height)
            .find(|&y| row_text(&wide, y).contains("█ ███████"))
            .expect("the rig's widest row is on screen");
        let mast = column_of(&row_text(&wide, y), "█ ███████");
        assert_eq!(wide[(mast, y)].fg, Color::Reset);
        assert_eq!(wide[(mast + 2, y)].fg, ACCENT);

        let narrow = screen_buffer(&chat, 48, 14);
        let y = (0..narrow.area.height)
            .find(|&y| row_text(&narrow, y).contains("▌▙"))
            .expect("the small rig is on screen");
        let mast = column_of(&row_text(&narrow, y), "▌▙");
        assert_eq!(narrow[(mast, y)].fg, Color::Reset);
        assert_eq!(narrow[(mast + 1, y)].fg, ACCENT);
    }

    #[test]
    fn the_banner_text_starts_after_the_rig_and_keeps_its_colours() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.update_note = Some("9.9.9".into());
        // 70 columns: the wide banner, and no panel to share the rows with.
        let buffer = screen_buffer(&chat, 70, 24);
        let (mast, _) = position_of(&buffer, "█ ███████");
        for text in [
            "onerig  v",
            "one rig for every agent harness",
            "plan: ",
            "work: ",
            "type / for commands · /model to configure",
            "/update to install",
        ] {
            assert_eq!(position_of(&buffer, text).0, mast + 13, "{text}");
        }
        let fg = |text: &str| {
            let (x, y) = position_of(&buffer, text);
            buffer[(x, y)].fg
        };
        assert_eq!(fg("plan: "), Color::Reset);
        assert_eq!(
            fg("type / for commands · /model to configure"),
            Color::DarkGray
        );
    }

    #[test]
    fn the_rig_needs_54_columns_and_the_narrow_banner_keeps_to_the_margin() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.update_note = Some("9.9.9".into());
        // One column of margin on each side: 56 columns leave the rig its 54.
        assert!(screen_text(&chat, 56, 14).contains("█ ███████"));
        assert!(screen_text(&chat, 55, 14).contains("▌▙ onerig"));
        let narrow = screen_buffer(&chat, 48, 14);
        assert_eq!(
            position_of(&narrow, "/update to install").0,
            position_of(&narrow, "▌▙").0
        );
    }

    #[test]
    fn the_panel_needs_80_columns_and_8_body_rows() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        assert!(screen_text(&chat, 80, 30).contains("Lanes"));
        assert!(!screen_text(&chat, 79, 30).contains("Lanes"));
        assert!(screen_text(&chat, 100, 14).contains("Lanes"));
        assert!(!screen_text(&chat, 100, 13).contains("Lanes"));
    }

    #[test]
    fn the_status_bar_shows_the_remote_state_while_it_is_live() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let view = |remote| View {
            chat: &chat,
            bar: tab_bar(&[label("s1", false)], 0, 100).line,
            modal: None,
            remote,
        };

        assert!(
            screen_text_of(&view(Some(RemoteBadge::Telegram)), 100, 20)
                .contains("remote: telegram")
        );
        assert!(
            screen_text_of(&view(Some(RemoteBadge::Retrying)), 100, 20)
                .contains("remote: retrying")
        );
        assert!(!screen_text_of(&view(None), 100, 20).contains("remote:"));
    }

    #[test]
    fn a_waiting_plan_shows_in_the_status_bar() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.apply_transcript(&TranscriptEntry::Owner {
            text: "add sub".into(),
            btw: false,
            remote: false,
        });
        chat.apply_transcript(&TranscriptEntry::Planner {
            text: "Proposed.".into(),
            plan: Some(Proposal {
                goal: "Add sub".into(),
                plan: Plan {
                    branch: None,
                    tasks: vec![Task {
                        id: "t1".into(),
                        title: "Add subtract".into(),
                        instructions: "do".into(),
                        acceptance: vec!["ok".into()],
                        lane: None,
                        from_owner: false,
                    }],
                },
            }),
            btw: false,
        });

        let screen = screen_text(&chat, 100, 22);

        assert!(screen.contains("◇ plan waiting · /go"));
        assert!(!screen.contains("○ ready"));
    }

    #[test]
    fn the_panel_lists_every_lane_and_numbers_run_tasks() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.active_run = Some(RunPanel {
            run_id: Some("r".into()),
            goal: "g".into(),
            tasks: vec![
                ("Add a helper".into(), TaskMark::Done),
                ("Use it".into(), TaskMark::Current),
            ],
            lane: None,
            attempt: None,
            phase: None,
            usage: UsageTotals::default(),
        });

        let screen = screen_text(&chat, 100, 30);

        assert!(screen.contains("✓ t1 Add a helper"));
        assert!(screen.contains("▸ t2 Use it"));
        assert!(screen.contains(" 1/2 "));
        assert!(!chat.lanes.is_empty());
        for lane in &chat.lanes {
            assert!(
                screen.contains(&format!("● {}", lane.name)),
                "lane {} is listed",
                lane.name
            );
        }
    }

    #[test]
    fn footer_hints_are_spaced_and_start_with_one_space() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        let screen = screen_text(&chat, 100, 30);
        let last = screen.lines().last().expect("a footer row");

        assert!(last.starts_with(" Enter send"));
        assert!(screen.contains("send  ·  /model providers"));
        // Keys are the accent, descriptions muted, groups parted by dots.
        let buffer = screen_buffer(&chat, 100, 30);
        let last_y = buffer.area.height - 1;
        let entry = column_of(&row_text(&buffer, last_y), "Enter");
        assert_eq!(buffer[(entry, last_y)].fg, ACCENT);
        let hint = column_of(&row_text(&buffer, last_y), "send");
        assert_eq!(buffer[(hint, last_y)].fg, MUTED);
    }

    #[test]
    fn the_input_cursor_sits_after_the_prompt() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "ab".into();
        chat.cursor = 2;

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();

        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(5, 27)
        );
    }

    #[test]
    fn the_banner_title_is_bold_and_its_hints_are_dark_grey() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let buffer = screen_buffer(&chat, 100, 30);

        let title_y = (0..buffer.area.height)
            .find(|&y| row_text(&buffer, y).contains("onerig  v"))
            .expect("the banner title is on screen");
        let title_x = column_of(&row_text(&buffer, title_y), "onerig  v");
        assert!(buffer[(title_x, title_y)].modifier.contains(Modifier::BOLD));

        let hint_y = (0..buffer.area.height)
            .find(|&y| row_text(&buffer, y).contains("one rig for every agent harness"))
            .expect("the banner hint is on screen");
        let hint_x = column_of(&row_text(&buffer, hint_y), "one rig");
        assert_eq!(buffer[(hint_x, hint_y)].fg, Color::DarkGray);
    }

    #[test]
    fn the_slash_popup_marks_exactly_one_row_and_clamps_the_selection() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "/".into();
        chat.cursor = 1;

        let screen = screen_text(&chat, 100, 24);
        assert_eq!(screen.matches(" ▸ /").count(), 1);

        chat.slash_selected = 99;
        assert!(screen_text(&chat, 100, 24).contains("▸ /quit"));
    }

    #[test]
    fn the_picker_opens_from_12_columns_and_5_rows() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.open_picker(&cfg);

        assert!(screen_text(&chat, 12, 9).contains("Models"));
        assert!(!screen_text(&chat, 11, 9).contains("Models"));
        assert!(screen_text(&chat, 30, 5).contains("Models"));
        assert!(!screen_text(&chat, 30, 4).contains("Models"));
    }

    #[test]
    fn the_update_note_stays_in_the_footer_after_the_banner_scrolls_away() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..60).map(|index| format!("line {index}")));
        chat.update_note = Some("9.9.9".into());

        let text = screen_text(&chat, 100, 24);

        assert!(
            text.contains("/update to install v9.9.9"),
            "the footer keeps the update line in view: {text}"
        );
        assert!(
            !text.contains("ONE RIG"),
            "the banner scrolled away: {text}"
        );
    }

    #[test]
    fn the_footer_counts_the_queued_messages() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        assert!(!screen_text(&chat, 100, 24).contains("/queue"));

        chat.later = vec!["one".into(), "two".into()];

        assert!(screen_text(&chat, 100, 24).contains("/queue 2 waiting"));
    }

    #[test]
    fn a_newer_version_adds_the_update_note_to_the_banner() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);

        assert!(!screen_text(&chat, 100, 24).contains("/update to install"));

        chat.update_note = Some("9.9.9".into());
        assert!(screen_text(&chat, 100, 24).contains("/update to install v9.9.9"));
        assert!(screen_text(&chat, 48, 14).contains("/update to install v9.9.9"));
    }

    #[test]
    fn three_tabs_show_their_titles_and_the_active_number_in_the_accent() {
        let labels = [
            label("add retries to the HTTP client", false),
            label("fix login", true),
            label("new session", false),
        ];

        let buffer = bar_buffer(&labels, 1, 80);
        let row = row_text(&buffer, 0);

        assert!(row.contains("1 add retries to th…"), "row: {row}");
        assert!(row.contains("2 fix login ⠋"), "row: {row}");
        assert!(row.contains("│ 3 new session"), "row: {row}");
        assert!(!row.contains("v0."), "row: {row}");
        let number = column_of(&row, "2 fix login");
        assert_eq!(buffer[(number, 0)].fg, Color::Black);
        assert_eq!(buffer[(number, 0)].bg, ACCENT, "the active tab is a pill");
        assert!(buffer[(number, 0)].modifier.contains(Modifier::BOLD));
        let title = column_of(&row, "fix login");
        assert!(buffer[(title, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(title, 0)].bg, ACCENT);
        let inactive = column_of(&row, "1 add retries");
        assert_eq!(buffer[(inactive, 0)].fg, MUTED);
        let spinner = column_of(&row, "⠋");
        assert_eq!(buffer[(spinner, 0)].fg, Color::Yellow);
    }

    #[test]
    fn one_tab_keeps_the_sail_and_the_version_in_the_status_bar() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let buffer = screen_buffer(&chat, 80, 24);
        // The tab bar is row 0; the status bar moved down to row 1.
        let row = row_text(&buffer, 1);

        assert!(row.contains(" ◣ onerig v"), "row: {row}");
        let sail = column_of(&row, "◣");
        assert_eq!(buffer[(sail, 1)].fg, ACCENT);
        let name = column_of(&row, "onerig");
        assert!(buffer[(name, 1)].modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn the_session_modal_renders_its_title_and_lines() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let picker = SessionPicker::new(vec![
            SessionEntry {
                id: "20261201-014227-0a14".into(),
                title: "add retries".into(),
            },
            SessionEntry {
                id: "20261201-014228-0a15".into(),
                title: "fix login".into(),
            },
        ]);
        let view = View {
            chat: &chat,
            bar: tab_bar(&[label("s1", false)], 0, 90).line,
            modal: Some(picker.view()),
            remote: None,
        };

        let screen = screen_text_of(&view, 90, 22);

        assert!(screen.contains("Sessions"));
        assert!(screen.contains("2026-12-01 01:42  #0a14  add retries"));
        assert!(screen.contains("Enter open · Esc close"));
    }

    fn push_target(
        expected: &mut Vec<(Range<u16>, TabTarget)>,
        column: &mut u16,
        text: &str,
        target: TabTarget,
    ) {
        let end = *column + cols(text);
        expected.push((*column..end, target));
        *column = end;
    }

    #[test]
    fn the_designs_example_fills_the_tab_bar_and_its_targets_cover_those_columns() {
        let labels = [
            label("add retries to the HTTP client", false),
            label("fix login", true),
            label("new session", false),
        ];

        let bar = tab_bar(&labels, 1, 80);

        assert_eq!(
            bar_text(&bar),
            " 1 add retries to th… × │ 2 fix login ⠋ × │ 3 new session ×   + New"
        );

        let mut column = cols(" ");
        let mut expected = Vec::new();
        push_target(
            &mut expected,
            &mut column,
            "1 add retries to th…",
            TabTarget::Switch(0),
        );
        push_target(&mut expected, &mut column, " ×", TabTarget::Close(0));
        column += cols(" │ ");
        push_target(
            &mut expected,
            &mut column,
            "2 fix login ●",
            TabTarget::Switch(1),
        );
        push_target(&mut expected, &mut column, " ×", TabTarget::Close(1));
        column += cols(" │ ");
        push_target(
            &mut expected,
            &mut column,
            "3 new session",
            TabTarget::Switch(2),
        );
        push_target(&mut expected, &mut column, " ×", TabTarget::Close(2));
        column += cols("   ");
        push_target(&mut expected, &mut column, "+ New", TabTarget::New);

        assert_eq!(bar.targets, expected);
    }

    #[test]
    fn a_long_wrapped_chat_scrolls_up_to_its_first_row() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        // Each line wraps into several rows, so the conversation is far taller
        // than the number of lines it holds.
        chat.push_lines((0..40).map(|i| format!("onerig  line {i} {}", "x".repeat(150))));

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut bounds = ScrollBounds::default();
        terminal
            .draw(|frame| bounds = render(&view(&chat), frame))
            .unwrap();
        assert!(
            bounds.max > chat.lines.len(),
            "wrapped rows outrun the lines"
        );
        let max_scroll = bounds.max;
        chat.max_scroll = max_scroll;

        chat.scroll_by(10_000, true);
        assert_eq!(
            chat.scroll_from_bottom, max_scroll,
            "the top stops the scroll"
        );
        let screen = screen_text(&chat, 100, 30);
        assert!(
            screen.contains("onerig  v"),
            "the first row is reachable: {screen}"
        );
    }

    #[test]
    fn a_scroll_past_the_top_shows_the_top_not_a_blank_screen() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..20).map(|i| format!("onerig  line {i}")));

        // What a draw with fewer rows than the scroll assumed leaves behind.
        chat.scroll_from_bottom = 10_000;
        let screen = screen_text(&chat, 100, 30);
        assert!(screen.contains("onerig  v"), "the top is shown: {screen}");
        assert!(screen.contains("line 0"), "{screen}");
    }

    #[test]
    fn a_working_tabs_marker_turns_with_its_own_frame() {
        let mut working = label("s1", true);
        working.spin = 3;
        let bar = tab_bar(&[working], 0, 40);
        let text = bar_text(&bar);
        assert!(text.contains("⠸"), "the bar shows the tab's frame: {text}");
        assert!(!text.contains('●'), "the still dot is gone: {text}");

        // An idle tab has no marker at all.
        let idle = tab_bar(&[label("s1", false)], 0, 40);
        assert!(!bar_text(&idle).contains("⠸"));
    }

    #[test]
    fn one_tab_at_forty_columns_ends_with_new_and_offers_its_targets() {
        let bar = tab_bar(&[label("s1", false)], 0, 40);
        let text = bar_text(&bar);

        assert!(text.ends_with("+ New"), "row: {text}");
        let kinds: Vec<TabTarget> = bar.targets.iter().map(|(_, target)| *target).collect();
        assert_eq!(
            kinds,
            [TabTarget::Switch(0), TabTarget::Close(0), TabTarget::New]
        );
        assert!(bar.targets.iter().all(|(range, _)| range.end <= 40));
    }

    #[test]
    fn twelve_tabs_at_sixty_columns_show_both_hidden_counts_and_their_targets() {
        let labels: Vec<TabLabel> = (0..12)
            .map(|index| label(&format!("a very long tab title number {index}"), false))
            .collect();

        let bar = tab_bar(&labels, 5, 60);
        let text = bar_text(&bar);

        assert!(text.contains('‹'), "row: {text}");
        assert!(text.contains('›'), "row: {text}");
        assert!(text.ends_with("+ New"), "row: {text}");
        for target in [
            TabTarget::Switch(4),
            TabTarget::Switch(5),
            TabTarget::Close(5),
            TabTarget::Switch(6),
            TabTarget::New,
        ] {
            assert!(
                bar.targets.iter().any(|(_, found)| *found == target),
                "{target:?} missing"
            );
        }
        assert!(bar.targets.iter().all(|(range, _)| range.end <= 60));
    }

    #[test]
    fn thirty_columns_keep_the_new_button_and_never_pass_the_width() {
        let labels: Vec<TabLabel> = (0..12)
            .map(|index| label(&format!("a very long tab title number {index}"), index == 5))
            .collect();

        let bar = tab_bar(&labels, 5, 30);

        assert!(bar.line.width() <= 30, "row width: {}", bar.line.width());
        assert!(bar_text(&bar).ends_with("+ New"), "row: {}", bar_text(&bar));
        assert!(bar.targets.iter().all(|(range, _)| range.end <= 30));
    }

    #[test]
    fn the_fallback_fills_the_bar_exactly_whichever_tabs_it_hides() {
        let title = "a title much longer than any room";

        for (tabs, active, working) in [
            (2usize, 0usize, false),
            (2, 1, false),
            (3, 1, false),
            (3, 1, true),
        ] {
            let labels: Vec<TabLabel> = (0..tabs)
                .map(|index| label(title, index == active && working))
                .collect();

            let bar = tab_bar(&labels, active, 30);
            let width: usize = bar.line.spans.iter().map(|span| span.width()).sum();

            assert_eq!(width, 30, "{tabs} tabs, active {active}, working {working}");
            assert_eq!(
                bar_text(&bar).matches('×').count(),
                1,
                "{tabs} tabs, active {active}, working {working}"
            );
        }
    }

    #[test]
    fn the_bar_at_nine_columns_still_lays_out_and_below_that_only_new_fits() {
        let bar = tab_bar(&[label("s1", false)], 0, 9);
        assert_eq!(bar_text(&bar), "    + New");
        assert_eq!(bar.targets, vec![(4..9, TabTarget::New)]);

        let bar = tab_bar(&[label("s1", false)], 0, 6);
        assert_eq!(bar_text(&bar), " + New");
        assert_eq!(bar.targets, vec![(1..6, TabTarget::New)]);

        let bar = tab_bar(&[label("s1", false)], 0, 5);
        assert_eq!(bar_text(&bar), " + Ne");
        assert!(bar.targets.is_empty());
    }

    #[test]
    fn labels_that_fill_the_room_exactly_are_all_shown() {
        let bar = tab_bar(&[label("a", false), label("b", false)], 0, 22);

        assert_eq!(bar_text(&bar), " 1 a × │ 2 b ×   + New");
    }

    #[test]
    fn the_fallback_draws_no_arrow_for_tabs_that_do_not_exist() {
        let bar = tab_bar(&[label("a long title", false), label("b", false)], 1, 20);

        assert_eq!(bar_text(&bar), " ‹1 2 b ×   + New");
    }

    #[test]
    fn the_fallback_points_its_arrows_at_the_neighbouring_tabs() {
        let title = "a title much longer than any room";
        let labels: Vec<TabLabel> = (0..3).map(|_| label(title, false)).collect();

        let bar = tab_bar(&labels, 1, 30);
        let text = bar_text(&bar);

        assert!(text.starts_with(" ‹1 "), "row: {text}");
        let before_new = text.find(" 1›").expect("the › count is drawn");
        assert!(
            before_new < text.find("   + New").expect("the New gap is drawn"),
            "row: {text}"
        );
        assert_eq!(
            bar.targets[0],
            (cols(" ")..cols(" ") + cols("‹1 "), TabTarget::Switch(0))
        );
        let new_start = bar
            .targets
            .iter()
            .find(|(_, target)| *target == TabTarget::New)
            .expect("the New target is drawn")
            .0
            .start;
        let switch_two = bar
            .targets
            .iter()
            .find(|(_, target)| *target == TabTarget::Switch(2))
            .expect("the › target is drawn");
        assert_eq!(switch_two.0.end, new_start - 3);
        assert_eq!(switch_two.0.end - switch_two.0.start, cols(" 1›"));

        let hidden: Vec<TabLabel> = (0..2).map(|_| label(title, false)).collect();

        let bar = tab_bar(&hidden, 0, 30);
        let text = bar_text(&bar);

        assert!(text.contains(" 1›"), "row: {text}");
        assert!(!text.contains('‹'), "row: {text}");
        let arrow = cols(&text[..text.find(" 1›").expect("the › count is drawn")]);
        assert!(
            bar.targets
                .contains(&(arrow..arrow + cols(" 1›"), TabTarget::Switch(1))),
            "targets: {:?}",
            bar.targets
        );

        let bar = tab_bar(&hidden, 1, 30);
        let text = bar_text(&bar);

        assert!(text.starts_with(" ‹1 "), "row: {text}");
        assert!(!text.contains('›'), "row: {text}");
    }

    #[test]
    fn the_fallback_draws_its_label_as_the_active_one() {
        let labels: Vec<TabLabel> = (0..3)
            .map(|_| label("a title much longer than any room", false))
            .collect();

        let buffer = bar_buffer(&labels, 1, 30);
        let cell = &buffer[(4, 0)];

        assert_eq!(cell.fg, Color::Black);
        assert_eq!(cell.bg, ACCENT);
        assert!(cell.modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn a_wide_title_shifts_the_following_targets_by_its_display_width() {
        let labels = [label("日本語", false), label("b", false)];

        let bar = tab_bar(&labels, 0, 60);

        assert_eq!(bar_text(&bar), " 1 日本語 × │ 2 b ×   + New");
        let start = cols(" ") + cols("1 日本語");
        assert!(
            bar.targets
                .contains(&(start..start + cols(" ×"), TabTarget::Close(0))),
            "targets: {:?}",
            bar.targets
        );
        let next = bar
            .targets
            .iter()
            .find(|(_, target)| *target == TabTarget::Switch(1));
        assert_eq!(
            next.map(|(range, _)| range.start),
            Some(start + cols(" × │ "))
        );
    }

    #[test]
    fn no_target_range_reaches_past_the_width() {
        let labels: Vec<TabLabel> = (0..12)
            .map(|index| label(&format!("tab {index} with a long title"), index % 3 == 0))
            .collect();

        for width in [1u16, 5, 9, 20, 30, 40, 60, 80, 120] {
            let bar = tab_bar(&labels, 4, width);
            for (range, _) in &bar.targets {
                assert!(range.start <= range.end, "{range:?} at {width}");
                assert!(range.end <= width, "{range:?} past {width}");
            }
            assert!(bar.line.width() <= usize::from(width), "row past {width}");
        }
    }

    #[test]
    fn the_panel_shows_the_run_and_session_usage_totals() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.active_run = Some(RunPanel {
            run_id: Some("r".into()),
            goal: "g".into(),
            tasks: vec![("one".into(), TaskMark::Current)],
            lane: None,
            attempt: None,
            phase: None,
            usage: UsageTotals {
                input: 10,
                output: 20,
                cache_read: 5,
                cache_write: 0,
                cost_micros: 12_300,
                unpriced: 1,
            },
        });
        chat.session_usage = UsageTotals {
            input: 2,
            output: 3,
            cache_read: 5,
            cache_write: 0,
            cost_micros: 420_000,
            unpriced: 2,
        };

        let screen = screen_text(&chat, 100, 30);

        assert!(
            screen.contains("run in 10 out 20 (cache 5 read)"),
            "{screen}"
        );
        assert!(screen.contains("$0.01 + 1 job unpriced"), "{screen}");
        assert!(
            screen.contains("session in 2 out 3 (cache 5 read)"),
            "{screen}"
        );
        assert!(screen.contains("$0.42 + 2 jobs unpriced"), "{screen}");
    }

    #[test]
    fn the_status_bar_counts_run_tasks_only_when_the_run_has_some() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.active_run = Some(RunPanel {
            run_id: Some("r".into()),
            goal: "g".into(),
            tasks: vec![
                ("one".into(), TaskMark::Done),
                ("two".into(), TaskMark::Waiting),
            ],
            lane: None,
            attempt: None,
            phase: None,
            usage: UsageTotals::default(),
        });

        let row = row_text(&screen_buffer(&chat, 100, 30), 1);
        assert!(row.contains("t1/2"), "row: {row}");

        chat.active_run.as_mut().unwrap().tasks.clear();
        let row = row_text(&screen_buffer(&chat, 100, 30), 1);
        assert!(!row.contains("t0/0"), "row: {row}");
    }

    #[test]
    fn the_conversation_keeps_one_column_of_margin() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.apply_transcript(&TranscriptEntry::Owner {
            text: "add sub".into(),
            btw: false,
            remote: false,
        });

        let buffer = screen_buffer(&chat, 100, 30);
        let (bar, _) = position_of(&buffer, "❯");

        assert_eq!(bar, 1);
    }

    #[test]
    fn the_conversation_keeps_a_column_even_at_three_columns_wide() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        let buffer = screen_buffer(&chat, 3, 10);

        // Row 0 is the tab bar and row 1 the status bar; the body starts at 2.
        assert_eq!(buffer[(1, 2)].symbol(), "▌");
    }

    #[test]
    fn one_row_of_scroll_shows_the_more_below_note() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..10).map(|i| format!("onerig  line {i}")));
        chat.scroll_from_bottom = 1;

        // Seven rows leave the conversation a single row, which the note takes.
        let screen = screen_text(&chat, 100, 7);
        assert!(screen.contains("↓ more below"), "screen: {screen}");
    }

    #[test]
    fn a_zero_height_conversation_does_not_underflow_when_scrolled() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..10).map(|i| format!("onerig  line {i}")));
        chat.scroll_from_bottom = 1;

        // An empty conversation body has no row to give the note.
        let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
        terminal
            .draw(|frame| {
                render_conversation(&chat, frame, Rect::new(0, 0, 40, 0));
            })
            .unwrap();
    }

    #[test]
    fn the_tasks_title_counts_only_done_tasks() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.active_run = Some(RunPanel {
            run_id: None,
            goal: "g".into(),
            tasks: vec![
                ("one".into(), TaskMark::Done),
                ("two".into(), TaskMark::Current),
                ("three".into(), TaskMark::Waiting),
            ],
            lane: None,
            attempt: None,
            phase: None,
            usage: UsageTotals::default(),
        });

        let screen = screen_text(&chat, 100, 30);

        assert!(screen.contains(" 1/3 "), "screen: {screen}");
    }

    #[test]
    fn a_long_task_title_ends_with_an_ellipsis_at_the_panel_border() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.active_run = Some(RunPanel {
            run_id: None,
            goal: "g".into(),
            tasks: vec![("x".repeat(60), TaskMark::Current)],
            lane: None,
            attempt: None,
            phase: None,
            usage: UsageTotals::default(),
        });

        let buffer = screen_buffer(&chat, 100, 30);
        let y = (0..buffer.area.height)
            .find(|&y| row_text(&buffer, y).contains("▸ t1 "))
            .expect("the task row is on screen");
        let row = row_text(&buffer, y);

        assert_eq!(buffer[(98, y)].symbol(), "…", "row: {row}");
        assert_eq!(buffer[(99, y)].symbol(), "│", "row: {row}");
    }

    #[test]
    fn the_cursor_is_hidden_while_the_picker_or_a_modal_is_open() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "ab".into();
        chat.cursor = 2;
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        terminal
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();
        assert!(terminal.backend().cursor_visible());

        chat.open_picker(&cfg);
        terminal
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();
        assert!(!terminal.backend().cursor_visible());

        chat.picker = None;
        let modal = PickerView {
            title: " Sessions ".into(),
            lines: vec![PickerLine {
                text: "one".into(),
                selected: false,
            }],
            footer: "Enter open · Esc close".into(),
        };
        let with_modal = View {
            chat: &chat,
            bar: tab_bar(&[label("s1", false)], 0, 100).line,
            modal: Some(modal),
            remote: None,
        };
        terminal
            .draw(|frame| {
                render(&with_modal, frame);
            })
            .unwrap();
        assert!(!terminal.backend().cursor_visible());

        let mut narrow = Terminal::new(TestBackend::new(4, 10)).unwrap();
        narrow
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();
        assert!(!narrow.backend().cursor_visible());
    }

    #[test]
    fn the_picker_is_centred() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.open_picker(&cfg);

        let width = 90u16;
        let view = chat.picker.as_ref().expect("the picker is open").view();
        let popup = picker_popup(Rect::new(0, 0, width, 30), &view).expect("a popup");
        let buffer = screen_buffer(&chat, width, 30);
        let row = (0..buffer.area.height)
            .map(|y| row_text(&buffer, y))
            .find(|row| row.contains("Models & Providers"))
            .expect("the picker title is on screen");

        assert_eq!(column_of(&row, "╭"), popup.x, "row: {row}");
    }

    #[test]
    fn dialogs_size_by_content_and_go_tight_on_short_screens() {
        let view = |lines: usize, title: &str| PickerView {
            title: title.to_string(),
            lines: (0..lines)
                .map(|index| PickerLine {
                    text: format!(" row {index}"),
                    selected: false,
                })
                .collect(),
            footer: "Esc close".to_string(),
        };
        let area = Rect::new(0, 0, 100, 30);
        assert_eq!(picker_popup(area, &view(2, " Small ")).unwrap().width, 60);
        let wide = view(2, &format!(" {}", "x".repeat(70)));
        assert_eq!(picker_popup(area, &wide).unwrap().width, 88);
        let wider = view(2, &format!(" {}", "x".repeat(100)));
        assert_eq!(
            picker_popup(area, &wider).unwrap().width,
            98,
            "capped inside 100"
        );
        assert_eq!(
            picker_popup(Rect::new(0, 0, 150, 30), &wider)
                .unwrap()
                .width,
            116
        );

        // Four rows: normal leaves the blank row + footer (4 rows of
        // overhead) while a 12-row screen drops the blank row (3).
        let four = view(4, " Four ");
        assert_eq!(picker_popup(area, &four).unwrap().height, 8);
        assert_eq!(
            picker_popup(Rect::new(0, 0, 100, 12), &four)
                .unwrap()
                .height,
            7
        );
    }

    #[test]
    fn a_dialog_footer_puts_secondary_hints_left_and_the_primary_action_right() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let view = View {
            chat: &chat,
            bar: tab_bar(&[label("s1", false)], 0, 100).line,
            modal: Some(PickerView {
                title: " Model ".into(),
                lines: vec![PickerLine {
                    text: "row".into(),
                    selected: true,
                }],
                footer: "type to filter  Enter choose effort  Esc back".into(),
            }),
            remote: None,
        };
        let buffer = screen_buffer_of(&view, 100, 24);
        let row_y = (0..buffer.area.height)
            .find(|&y| {
                let row = row_text(&buffer, y);
                row.contains("type to filter") && row.contains("Enter choose effort")
            })
            .expect("the footer row is on screen");
        let row = row_text(&buffer, row_y);
        assert!(row.contains("Esc back"), "{row}");
        let enter = column_of(&row, "Enter choose effort");
        let esc = column_of(&row, "Esc back");
        assert!(enter > esc, "primary action is on the right: {row}");
        assert_eq!(buffer[(enter, row_y)].fg, ACCENT);
        assert_eq!(buffer[(esc, row_y)].fg, ACCENT);
        assert_eq!(buffer[(enter + 18, row_y)].fg, MUTED);
    }

    #[test]
    fn a_diff_card_draws_gutter_numbers_tints_added_and_removed_and_closes() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        let patch = r#"diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -9,2 +9,2 @@ fn x
-old
+new
 keep"#;
        chat.open_diff(DiffView::new(
            " Diff — run r1 · task 2 ",
            DiffView::parse_patch(patch),
        ));
        let buffer = screen_buffer(&chat, 100, 20);
        let screen = screen_text(&chat, 100, 20);
        assert!(screen.contains("Diff — run r1 · task 2"), "{screen}");
        assert!(screen.contains("9 │ -old"), "{screen}");
        assert!(screen.contains("9 │ +new"), "{screen}");
        assert!(screen.contains("10 │  keep"), "{screen}");
        assert!(screen.contains("Esc close"), "{screen}");

        let (add_x, add_y) = position_of(&buffer, "+new");
        assert_eq!(buffer[(add_x, add_y)].bg, DIFF_ADD_BG);
        assert_eq!(buffer[(add_x, add_y)].fg, DIFF_ADD_FG);
        let (del_x, del_y) = position_of(&buffer, "-old");
        assert_eq!(buffer[(del_x, del_y)].bg, DIFF_DEL_BG);
        assert_eq!(buffer[(del_x, del_y)].fg, DIFF_DEL_FG);
        let (hunk_x, hunk_y) = position_of(&buffer, "@@ -9,2 +9,2 @@");
        assert_eq!(buffer[(hunk_x, hunk_y)].bg, DIFF_HUNK_BG);
        let (keep_x, keep_y) = position_of(&buffer, "keep");
        assert_ne!(buffer[(keep_x, keep_y)].bg, DIFF_ADD_BG);
        assert_ne!(buffer[(keep_x, keep_y)].bg, DIFF_DEL_BG);
        let popup = diff_popup(Rect::new(0, 0, 100, 20), chat.diff.as_ref().unwrap()).unwrap();
        assert_eq!(
            buffer[(popup.right() - 2, add_y)].bg,
            DIFF_ADD_BG,
            "the added row fills the card's inner width"
        );
    }

    #[test]
    fn a_long_diff_card_shows_the_visible_window_and_its_scroll_position() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        let lines: Vec<_> = (0..60)
            .map(|index| {
                crate::chat::diff_view::DiffLine::new(
                    DiffLineKind::Context,
                    format!(" line {index}"),
                )
            })
            .collect();
        chat.open_diff(DiffView::new(" Diff ", lines));
        let text = screen_text(&chat, 100, 14);
        assert!(text.contains("rows 1–"), "{text}");
        assert!(text.contains("of 60"), "{text}");
        assert!(!text.contains("line 59"), "{text}");

        chat.diff.as_mut().unwrap().scroll_to_end();
        let text = screen_text(&chat, 100, 14);
        assert!(text.contains("line 59"), "{text}");
        assert!(text.contains("of 60"), "{text}");
    }

    #[test]
    fn a_selected_modal_row_is_reversed_across_the_popup_width() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let view = View {
            chat: &chat,
            bar: tab_bar(&[label("s1", false)], 0, 100).line,
            modal: Some(PickerView {
                title: " Pick ".into(),
                lines: vec![
                    PickerLine {
                        text: "first".into(),
                        selected: true,
                    },
                    PickerLine {
                        text: "second".into(),
                        selected: false,
                    },
                ],
                footer: "Enter pick  Esc close".into(),
            }),
            remote: None,
        };
        let buffer = screen_buffer_of(&view, 100, 24);
        let popup = picker_popup(Rect::new(0, 0, 100, 24), view.modal.as_ref().unwrap()).unwrap();
        let (x, y) = position_of(&buffer, "first");
        for column in x..popup.right() - 1 {
            assert!(
                buffer[(column, y)].modifier.contains(Modifier::REVERSED),
                "column {column} at row {y}: {}",
                row_text(&buffer, y)
            );
        }
        let (_, second_y) = position_of(&buffer, "second");
        assert!(
            !buffer[(x, second_y)].modifier.contains(Modifier::REVERSED),
            "an unselected row is plain"
        );
    }

    #[test]
    fn a_long_picker_line_wraps_without_trimming_its_leading_spaces() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let modal = PickerView {
            title: " Long ".into(),
            lines: vec![PickerLine {
                text: format!("   {}", "word ".repeat(40)),
                selected: false,
            }],
            footer: "Esc close".into(),
        };
        let view = View {
            chat: &chat,
            bar: tab_bar(&[label("s1", false)], 0, 90).line,
            modal: Some(modal),
            remote: None,
        };
        let popup = picker_popup(Rect::new(0, 0, 90, 30), view.modal.as_ref().unwrap()).unwrap();

        let buffer = screen_buffer_of(&view, 90, 30);
        let y = (0..buffer.area.height)
            .find(|&y| row_text(&buffer, y).contains("word"))
            .expect("the wrapped line is on screen");
        let row = row_text(&buffer, y);

        // The popup's border, the "   " prefix and the text's own three
        // leading spaces: "word" starts after all six spaces.
        assert_eq!(column_of(&row, "word"), popup.x + 7, "row: {row}");
    }

    #[test]
    fn the_slash_popup_needs_three_rows_below_the_two_bars_and_twenty_columns() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "/".into();
        chat.cursor = 1;
        let render_popup = |input: Rect, full: Rect| {
            let mut terminal = Terminal::new(TestBackend::new(full.width, full.height)).unwrap();
            terminal
                .draw(|frame| render_slash_popup(&chat, frame, input, full))
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            (0..buffer.area.height)
                .map(|y| row_text(&buffer, y))
                .collect::<Vec<_>>()
        };

        // The two bars take rows 0 and 1, so the popup needs three rows from
        // row two: at row four there is not enough room.
        let high = render_popup(Rect::new(0, 4, 100, 3), Rect::new(0, 0, 100, 24));
        assert!(!high.join("\n").contains("Commands"));
        let low = render_popup(Rect::new(0, 5, 100, 3), Rect::new(0, 0, 100, 24));
        assert!(low.join("\n").contains("Commands"));

        // Nineteen columns is one too few; twenty draws it from column one to
        // the last column.
        let narrow = render_popup(Rect::new(0, 20, 19, 3), Rect::new(0, 0, 19, 24));
        assert!(!narrow.join("\n").contains("Commands"));
        let wide = render_popup(Rect::new(0, 20, 20, 3), Rect::new(0, 0, 20, 24));
        let y = wide
            .iter()
            .position(|row| row.contains("Commands"))
            .expect("the popup title is on screen");
        assert_eq!(column_of(&wide[y], "╭"), 1, "row: {}", wide[y]);

        // Every command plus the two borders, clamped to the 18 rows available
        // between row two and `input.y = 20`.
        let rows = (chat.slash_matches().len() + 2).min(18);
        let bottom_row = &wide[y + rows - 1];
        assert_eq!(column_of(bottom_row, "╰"), 1, "row: {bottom_row}");
        assert_eq!(column_of(bottom_row, "╯"), 19, "row: {bottom_row}");
    }

    #[test]
    fn only_the_selected_slash_row_is_reversed() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "/".into();
        let matches = chat.slash_matches();

        let lines = slash_popup_lines(&matches, 2);
        let reversed: Vec<bool> = lines
            .iter()
            .map(|line| line.style.add_modifier.contains(Modifier::REVERSED))
            .collect();

        assert_eq!(reversed.iter().filter(|&&flag| flag).count(), 1);
        assert!(reversed[2]);
    }

    #[test]
    fn a_single_conversation_row_shows_the_more_below_note() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..10).map(|i| format!("onerig  line {i}")));
        chat.scroll_from_bottom = 1;

        let mut terminal = Terminal::new(TestBackend::new(100, 1)).unwrap();
        terminal
            .draw(|frame| {
                render_conversation(&chat, frame, Rect::new(0, 0, 100, 1));
            })
            .unwrap();

        let row = row_text(terminal.backend().buffer(), 0);
        assert!(row.contains("↓ more below"), "row: {row}");
    }

    #[test]
    fn a_long_input_wraps_onto_the_rows_below_the_prompt() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        // 100 columns leave 96 for the text, the prompt's two taken out.
        chat.input = "a".repeat(120);
        chat.cursor = 120;

        let buffer = screen_buffer(&chat, 100, 30);
        let rows = screen_rows(&buffer);
        let first = rows
            .iter()
            .position(|row| row.contains('›'))
            .expect("the prompt row is on screen");
        let wrapped = &rows[first + 1];

        assert_eq!(rows[first].matches('a').count(), 96, "{}", rows[first]);
        assert_eq!(wrapped.matches('a').count(), 24, "{wrapped}");
        assert!(!wrapped.contains('›'), "a wrapped row carries no prompt");
        assert!(wrapped.starts_with("│  a"), "it lines up under the prompt");
    }

    #[test]
    fn a_newline_in_the_input_starts_a_row_of_its_own() {
        assert_eq!(input_wrapped("ab\ncd", 96), ["ab", "cd"]);
        assert_eq!(input_wrapped("ab\n", 96), ["ab", ""]);

        assert_eq!(input_caret("ab\ncd", 5, 96), (1, 2));
        assert_eq!(input_caret("ab\ncd", 3, 96), (1, 0));
        assert_eq!(input_caret("ab\n\ncd", 5, 96), (2, 1));
    }

    #[test]
    fn a_newline_before_a_full_row_wraps_and_keeps_the_caret_inside_the_rows() {
        let rows = input_wrapped("abcd\nefgh", 4);
        assert_eq!(rows, ["abcd", "efgh", ""]);
        let (row, column) = input_caret("abcd\nefgh", 9, 4);
        assert_eq!((row, column), (2, 0));
        assert!(row < rows.len(), "the caret has a row to sit on");
    }

    #[test]
    fn the_input_box_grows_with_its_text_up_to_its_cap() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        let screen = Rect::new(0, 0, 100, 30);

        assert_eq!(input_box_height(&chat, screen), 3);
        chat.input = "a".repeat(97);
        assert_eq!(input_box_height(&chat, screen), 4);
        chat.input = "a".repeat(2_000);
        assert_eq!(input_box_height(&chat, screen), 10);
        // A short screen gives the box only what it has room for.
        assert_eq!(input_box_height(&chat, Rect::new(0, 0, 100, 12)), 8);
    }

    #[test]
    fn a_longer_input_keeps_the_caret_on_screen_by_scrolling_the_box() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "a".repeat(2_000);
        chat.cursor = 2_000;

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();

        // The box's last text row, at the caret's column in it.
        let rows = input_wrapped(&chat.input, 96);
        let row = chat.cursor / 96;
        let (start, shown) = input_window(rows.len(), 10, row);
        assert_eq!(shown, 8, "the box shows its full cap");
        assert_eq!(start, row + 1 - 8, "the last rows carry the caret");
        // The box starts three rows above the footer, and the caret sits on
        // the last of its rows.
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(
                1 + 2 + u16::try_from(2_000 % 96).unwrap(),
                30 - 1 - 10 + 1 + 7
            )
        );
    }

    #[test]
    fn the_cursor_follows_the_text_onto_a_wrapped_row() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "a".repeat(100);
        chat.cursor = 100;

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();

        // The second text row: one column in, on the box's second row.
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(1 + 2 + 4, 25 + 1 + 1)
        );
    }

    #[test]
    fn a_working_tab_shows_a_turning_spinner_and_its_seconds() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.main_busy = Some("run".into());
        chat.busy_since = Some(Instant::now() - Duration::from_secs(12));

        let screen = screen_text(&chat, 100, 30);
        assert!(screen.contains("⠋ run · 12s"), "{screen}");
        assert!(
            screen.contains("⠋ run is working · 12s · /stop to cancel"),
            "{screen}"
        );

        chat.spin = 1;
        let turned = screen_text(&chat, 100, 30);
        assert!(turned.contains("⠙ run"), "{turned}");
        assert!(!turned.contains("⠋ run"), "{turned}");
    }

    #[test]
    fn a_side_turn_alone_turns_the_spinner_without_the_stop_hint() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.side_busy = true;
        chat.busy_since = Some(Instant::now());

        let screen = screen_text(&chat, 100, 30);
        assert!(screen.contains("⠋ btw is working · 0s"), "{screen}");
        assert!(!screen.contains("/stop to cancel"), "{screen}");
    }

    #[test]
    fn an_idle_screen_shows_no_spinner() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        let screen = screen_text(&chat, 100, 30);
        assert!(screen.contains("○ ready"), "{screen}");
        assert!(!screen.contains("is working"), "{screen}");
    }

    #[test]
    fn working_state_sits_in_the_input_top_border_beside_the_chip() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.main_busy = Some("run".into());
        chat.busy_since = Some(Instant::now() - Duration::from_secs(12));

        let buffer = screen_buffer(&chat, 100, 30);
        let y = (0..buffer.area.height)
            .find(|&y| row_text(&buffer, y).contains("lead · claude"))
            .expect("the input border is on screen");
        let row = row_text(&buffer, y);
        assert!(row.contains("⠋ run · 12s"), "{row}");
        let x = column_of(&row, "⠋");
        assert_eq!(buffer[(x, y)].fg, ACCENT);
        assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));

        chat.main_busy = None;
        let idle = screen_text(&chat, 100, 30);
        assert!(idle.contains("lead · claude"), "{idle}");
        assert!(!idle.contains("⠋ run"), "{idle}");
    }

    #[test]
    fn the_busy_seconds_roll_into_minutes() {
        assert_eq!(busy_time(Duration::from_secs(9)), "9s");
        assert_eq!(busy_time(Duration::from_secs(59)), "59s");
        assert_eq!(busy_time(Duration::from_secs(61)), "1m 01s");
        assert_eq!(busy_time(Duration::from_secs(3_600)), "60m 00s");
    }

    #[test]
    fn a_page_key_crosses_a_long_chat_in_screens_not_in_eight_rows() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..400).map(|i| format!("onerig  line {i}")));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut bounds = ScrollBounds::default();
        terminal
            .draw(|frame| bounds = render(&view(&chat), frame))
            .unwrap();
        chat.max_scroll = bounds.max;
        chat.page_rows = bounds.page;

        // One page is the rows the body shows (24 of the 30, less the note).
        assert_eq!(chat.page_rows, 23, "the page follows the body");
        assert!(chat.max_scroll > chat.page_rows * 10, "a long chat");

        let mut pages = 0;
        while chat.scroll_from_bottom < chat.max_scroll && pages < 100 {
            chat.scroll_page(true);
            terminal
                .draw(|frame| bounds = render(&view(&chat), frame))
                .unwrap();
            chat.max_scroll = bounds.max;
            chat.page_rows = bounds.page;
            chat.scroll_from_bottom = chat.scroll_from_bottom.min(bounds.max);
            pages += 1;
        }
        assert_eq!(pages, 17, "17 screens to the first row, not 48 keys");

        // The first row, the banner, is what the owner sees at the top.
        assert!(
            screen_text(&chat, 100, 30).contains("█ ███████"),
            "the top of the chat is reachable"
        );
    }

    #[test]
    fn the_top_and_bottom_keys_jump_the_conversation() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..400).map(|i| format!("onerig  line {i}")));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut bounds = ScrollBounds::default();
        terminal
            .draw(|frame| bounds = render(&view(&chat), frame))
            .unwrap();
        chat.max_scroll = bounds.max;
        chat.page_rows = bounds.page;

        chat.scroll_by(40, true);
        chat.scroll_to_top();
        terminal
            .draw(|frame| bounds = render(&view(&chat), frame))
            .unwrap();
        chat.scroll_from_bottom = chat.scroll_from_bottom.min(bounds.max);
        assert_eq!(chat.scroll_from_bottom, chat.max_scroll);
        assert!(screen_text(&chat, 100, 30).contains("█ ███████"));

        chat.scroll_to_bottom();
        assert_eq!(chat.scroll_from_bottom, 0);
        assert!(screen_text(&chat, 100, 30).contains("line 399"));
    }

    #[test]
    fn the_input_cursor_needs_more_than_two_rows() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();

        terminal
            .draw(|frame| render_input(&chat, frame, Rect::new(0, 0, 40, 2), false))
            .unwrap();
        assert!(!terminal.backend().cursor_visible());

        terminal
            .draw(|frame| render_input(&chat, frame, Rect::new(0, 0, 40, 3), false))
            .unwrap();
        assert!(terminal.backend().cursor_visible());
    }

    #[test]
    fn a_shift_selection_shows_reversed_on_the_input_row_and_wraps_across_rows() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "hello world".into();
        chat.cursor = 11;
        chat.selection_anchor = Some(6);

        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let row = (0..buffer.area.height)
            .find(|&y| row_text(&buffer, y).contains("hello world"))
            .expect("the input row is drawn");
        let start = column_of(&row_text(&buffer, row), "hello");
        assert!(
            !buffer[(start + 5, row)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        for offset in 0..5 {
            assert!(
                buffer[(start + 6 + offset, row)]
                    .modifier
                    .contains(Modifier::REVERSED),
                "column {}",
                start + 6 + offset
            );
        }

        // A selection over a wrapped row is drawn on the second row too.
        chat.input = format!("{} tail", "x".repeat(56));
        chat.cursor = chat.input.chars().count();
        chat.selection_anchor = Some(50);
        let buffer = screen_buffer(&chat, 60, 12);
        let rows: Vec<u16> = (0..buffer.area.height)
            .filter(|&y| row_text(&buffer, y).contains("xxxx"))
            .collect();
        let reversed = rows
            .iter()
            .any(|&y| (0..60).any(|x| buffer[(x, y)].modifier.contains(Modifier::REVERSED)));
        assert!(reversed, "the selection is drawn on the wrapped rows");
    }

    #[test]
    fn the_lead_question_renders_as_a_numbered_chooser_with_a_typing_row() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.open_question(
            "which database?".into(),
            vec!["postgres".into(), "sqlite".into()],
        );
        chat.question_selected = 1;

        let text = screen_text(&chat, 100, 30);

        assert!(text.contains(" Lead asks "), "{text}");
        assert!(text.contains("which database?"), "{text}");
        assert!(text.contains("1. postgres"), "{text}");
        assert!(text.contains("2. sqlite"), "{text}");
        assert!(text.contains("✎ Type your own answer…"), "{text}");
        let buffer = screen_buffer(&chat, 100, 30);
        let (x, y) = position_of(&buffer, "2. sqlite");
        assert!(buffer[(x - 3, y)].modifier.contains(Modifier::REVERSED));
        let (x, y) = position_of(&buffer, "1. postgres");
        assert!(!buffer[(x - 3, y)].modifier.contains(Modifier::REVERSED));

        // While the owner types their own answer the chooser is away and the
        // caret is back in the input box.
        chat.question_typing = true;
        chat.input = "mongo".into();
        chat.cursor = 5;
        let text = screen_text(&chat, 100, 30);
        assert!(!text.contains(" Lead asks "), "{text}");
        assert!(text.contains("mongo"), "{text}");
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| {
                render(&view(&chat), frame);
            })
            .unwrap();
        assert!(terminal.backend().cursor_visible());
    }

    #[test]
    fn a_long_question_wraps_so_its_choices_still_show() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        let question = "Bu uzun bir soru metni; secenekler hep gorunmeli. ".repeat(12);
        chat.open_question(
            question,
            vec!["first choice".into(), "second choice".into()],
        );

        for (width, height) in [(100, 30), (60, 24)] {
            let text = screen_text(&chat, width, height);
            assert!(text.contains(" Lead asks "), "{width}x{height}: {text}");
            assert!(text.contains("1. first choice"), "{width}x{height}: {text}");
            assert!(
                text.contains("2. second choice"),
                "{width}x{height}: {text}"
            );
            assert!(
                text.contains("Type your own answer"),
                "{width}x{height}: {text}"
            );
        }
    }

    #[test]
    fn the_input_frame_turns_amber_while_working_and_magenta_for_a_waiting_plan() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        let border = |chat: &Chat| {
            let buffer = screen_buffer(chat, 100, 30);
            let row = (0..buffer.area.height)
                .find(|&y| row_text(&buffer, y).contains(" lead · claude · opus · medium "))
                .expect("the input frame's top border is on screen");
            let dash = column_of(&row_text(&buffer, row), "─");
            buffer[(dash, row)].fg
        };
        assert_eq!(border(&chat), ACCENT, "the owner's turn is the accent");

        chat.main_busy = Some("lead".into());
        assert_eq!(border(&chat), Color::Yellow, "working is amber");

        chat.main_busy = None;
        chat.waiting_plan = Some(Proposal {
            goal: "g".into(),
            plan: Plan {
                branch: None,
                tasks: vec![],
            },
        });
        assert_eq!(border(&chat), Color::Magenta, "a waiting plan is magenta");
    }

    #[test]
    fn an_empty_input_box_carries_the_mode_chip_and_a_ghost_hint() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        let text = screen_text(&chat, 100, 30);

        assert!(
            text.contains(" lead · claude · opus · medium "),
            "the chip on the input frame: {text}"
        );
        assert!(text.contains("Message onerig…"), "{text}");
        assert!(text.contains("Ctrl+V pastes an image"), "{text}");
        // The frame around the input is the accent, the prompt is bold.
        let buffer = screen_buffer(&chat, 100, 30);
        let row = (0..buffer.area.height)
            .find(|&y| row_text(&buffer, y).contains("Message onerig…"))
            .expect("the input row is on screen");
        let prompt_x = column_of(&row_text(&buffer, row), "›");
        let cell = &buffer[(prompt_x, row)];
        assert_eq!(cell.fg, ACCENT);
        assert!(cell.modifier.contains(Modifier::BOLD));

        // Typing replaces the ghost hint with the text itself.
        let mut typed = Chat::new(&cfg);
        typed.input = "hi".into();
        typed.cursor = 2;
        let text = screen_text(&typed, 100, 30);
        assert!(!text.contains("Message onerig…"), "{text}");
        assert!(text.contains("› hi"), "{text}");
    }

    #[test]
    fn a_long_modal_list_keeps_the_selection_in_view_and_counts_the_rest() {
        let full = list_window(5, 2, 10);
        assert_eq!(
            full,
            ListWindow {
                start: 0,
                end: 5,
                above: 0,
                below: 0
            }
        );

        // A list cut at both sides gives a row to each `more` line.
        let middle = list_window(30, 15, 10);
        assert_eq!(middle.end - middle.start, 8);
        assert!(middle.above > 0 && middle.below > 0);
        assert!(middle.start <= 15 && 15 < middle.end);
        assert_eq!(
            middle.above + (middle.end - middle.start) + middle.below,
            30
        );

        // At the top only `below` is shown, which buys one more row.
        let top = list_window(30, 0, 10);
        assert_eq!((top.start, top.above), (0, 0));
        assert_eq!(top.end - top.start, 9);
        assert_eq!(top.below, 21);

        // The last row stays visible.
        let bottom = list_window(30, 29, 10);
        assert_eq!((bottom.end, bottom.below), (30, 0));
        assert!(bottom.start <= 29);
        assert_eq!(bottom.start, 21);
        assert_eq!(bottom.above, 21);
    }

    #[test]
    fn a_long_modal_list_draws_more_hints_and_keeps_the_selected_row_on_screen() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);
        let lines: Vec<PickerLine> = (0..30)
            .map(|i| PickerLine {
                text: format!("row {i:02}"),
                selected: i == 25,
            })
            .collect();
        let view = View {
            chat: &chat,
            bar: tab_bar(&[label("s1", false)], 0, 100).line,
            modal: Some(PickerView {
                title: " Long ".into(),
                lines,
                footer: "Enter pick".into(),
            }),
            remote: None,
        };

        let screen = screen_text_of(&view, 100, 24);

        assert!(screen.contains("row 25"), "{screen}");
        assert!(screen.contains("↑ "), "{screen}");
        assert!(screen.contains(" more"), "{screen}");
        assert!(!screen.contains("row 00"), "{screen}");
        // The modal's frame is the accent and its title the accent bold.
        let buffer = screen_buffer_of(&view, 100, 24);
        let (x, y) = position_of(&buffer, "Long");
        assert_eq!(buffer[(x, y)].fg, ACCENT);
        assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn a_mouse_selection_paints_the_cells_between_its_ends_reversed() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines(["onerig  SELECTME here".to_string()]);
        let (before, bounds) = screen_buffer_and_bounds_of(&view(&chat), 100, 30);
        let (x, y) = position_of(&before, "SELECTME");
        let rows = conversation_text_rows(&chat, usize::from(bounds.area.width));
        let row = rows
            .iter()
            .position(|row| row.contains("SELECTME"))
            .expect("the line is laid out");
        let column = x - bounds.area.left();

        // From the `L` to the `T`: "LECT".
        chat.text_selection = Some(((column + 2, row), (column + 5, row)));
        let buffer = screen_buffer(&chat, 100, 30);

        assert!(!buffer[(x + 1, y)].modifier.contains(Modifier::REVERSED));
        for column in x + 2..=x + 5 {
            assert!(
                buffer[(column, y)].modifier.contains(Modifier::REVERSED),
                "column {column}"
            );
        }
        assert!(!buffer[(x + 6, y)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_selection_stays_on_its_rows_when_the_conversation_scrolls() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.push_lines((0..80).map(|index| format!("line {index:02}")));
        let (before, bounds) = screen_buffer_and_bounds_of(&view(&chat), 100, 30);
        let area = bounds.area;
        // A numbered row near the bottom, still in view once the chat
        // scrolls 12 rows up (the first scroll loses a row to the note).
        let (y, x, needle) = (area.top() + 1..area.top() + 4)
            .find_map(|y| {
                let text = row_text(&before, y);
                let byte = text.find("line ")?;
                Some((
                    y,
                    u16::try_from(text[..byte].chars().count()).unwrap(),
                    text[byte..byte + 7].trim_end().to_string(),
                ))
            })
            .expect("a numbered row near the bottom");
        let row = bounds.start + usize::from(y - area.top());
        let column = x - area.left();
        chat.text_selection = Some(((column, row), (column + 6, row)));

        chat.scroll_from_bottom = 12;
        let (scrolled, bounds) = screen_buffer_and_bounds_of(&view(&chat), 100, 30);
        let sy = y + 11;
        assert!(sy < bounds.area.bottom(), "the row stays on screen");
        let text = row_text(&scrolled, sy);
        assert!(
            text[usize::from(x)..].starts_with(&needle),
            "the row moved down to {sy}: {text:?}"
        );
        for offset in 0..=6 {
            assert!(
                scrolled[(x + offset, sy)]
                    .modifier
                    .contains(Modifier::REVERSED),
                "column {}",
                x + offset
            );
        }
        assert!(!scrolled[(x + 7, sy)].modifier.contains(Modifier::REVERSED));
    }
}
