//! Ratatui rendering for the interactive chat screen and `/model` modal.

use onerig_core::turn::TaskMark;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

use crate::chat::picker::ModelPicker;
use crate::chat::state::{Chat, SlashCommand};
use crate::chat::style::{self, *};

const PANEL_WIDTH: u16 = 36;
const MIN_PANEL_COLS: u16 = 80;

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

/// What a frame draws: the active tab's conversation and the strip's labels.
/// The tab strip itself is part B, so `titles` and `active` are carried but
/// not drawn yet.
pub struct View<'a> {
    pub chat: &'a Chat,
    #[allow(dead_code)]
    pub titles: Vec<String>,
    #[allow(dead_code)]
    pub active: usize,
}

pub fn render(view: &View, frame: &mut Frame) {
    let chat = view.chat;
    let full = frame.area();
    let [title, body, input, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .areas(full);

    render_title(chat, frame, title);
    if body.width >= MIN_PANEL_COLS && body.height >= 8 {
        let [left, right] =
            Layout::horizontal([Constraint::Min(20), Constraint::Length(PANEL_WIDTH)]).areas(body);
        render_conversation(chat, frame, left);
        render_panel(chat, frame, right);
    } else {
        render_conversation(chat, frame, body);
    }
    render_input(chat, frame, input);
    render_footer(chat, frame, footer);

    if let Some(picker) = &chat.picker {
        render_picker(picker, frame, full);
    } else {
        render_slash_popup(chat, frame, input, full);
    }
}

fn render_title(chat: &Chat, frame: &mut Frame, area: Rect) {
    let left = Line::from(vec![
        Span::styled(
            " ◈ onerig",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" v{}", env!("CARGO_PKG_VERSION")),
            Style::new().fg(MUTED),
        ),
    ]);
    frame.render_widget(Paragraph::new(left), area);

    let mut spans = status_spans(chat);
    spans.push(Span::raw(" "));
    let right = Paragraph::new(Line::from(spans)).alignment(Alignment::Right);
    frame.render_widget(right, area);
}

fn status_spans(chat: &Chat) -> Vec<Span<'static>> {
    let (text, color) = match (&chat.main_busy, chat.side_busy) {
        (Some(main), true) => (format!("● {main} + btw"), Color::Yellow),
        (Some(main), false) => (format!("● {main}"), Color::Yellow),
        (None, true) => ("● btw".to_string(), Color::Yellow),
        (None, false) if chat.waiting_plan.is_some() => {
            ("◇ plan waiting · /go".to_string(), Color::Magenta)
        }
        (None, false) => ("○ ready".to_string(), MUTED),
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
    spans
}

fn render_conversation(chat: &Chat, frame: &mut Frame, area: Rect) {
    let area = Rect {
        x: area.x.saturating_add(1),
        // One column of margin on the left, one before the panel.
        width: area.width.saturating_sub(2),
        ..area
    };
    let width = usize::from(area.width).max(1);
    let mut rows = welcome_banner(chat, width);
    rows.extend(conversation_rows(&chat.lines, &chat.lanes, width));

    let scrolled = chat.scroll_from_bottom > 0 && area.height > 0;
    let text_area = Rect {
        height: if scrolled {
            area.height - 1
        } else {
            area.height
        },
        ..area
    };
    let visible = visible_rows(rows, usize::from(text_area.height), chat.scroll_from_bottom);
    frame.render_widget(Paragraph::new(visible), text_area);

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
}

fn visible_rows(
    rows: Vec<Line<'static>>,
    height: usize,
    scroll_from_bottom: usize,
) -> Vec<Line<'static>> {
    let end = rows.len().saturating_sub(scroll_from_bottom);
    let start = end.saturating_sub(height);
    rows[start..end].to_vec()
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
    let desired = u16::try_from(chat.lanes.len() + chat.role_summary.len() + 3).unwrap_or(10);
    let lanes_len = desired.min(area.height.saturating_sub(4));
    let [tasks_area, lanes_area] =
        Layout::vertical([Constraint::Min(4), Constraint::Length(lanes_len)]).areas(area);

    let tasks = Paragraph::new(panel_task_lines(chat, tasks_area)).block(tasks_block(chat));
    frame.render_widget(tasks, tasks_area);

    let lanes = Paragraph::new(panel_lane_lines(chat, lanes_area))
        .block(style::frame().title(Line::from(" Lanes ").bold()));
    frame.render_widget(lanes, lanes_area);
}

fn tasks_block(chat: &Chat) -> Block<'static> {
    let block = style::frame().title(Line::from(" Tasks ").bold());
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
        return run
            .tasks
            .iter()
            .enumerate()
            .map(|(i, (title, mark))| task_row(i + 1, title, mark, width))
            .collect();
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
    lines.push(Line::default());
    for lane in &chat.lanes {
        let row = lane_row(lane, who_color(&lane.name, &chat.lanes), width);
        let mut spans = vec![Span::raw(" ")];
        spans.extend(row.spans);
        lines.push(Line::from(spans));
    }
    lines
}

fn render_input(chat: &Chat, frame: &mut Frame, area: Rect) {
    let line = Line::from(vec![
        Span::styled("› ", Style::new().fg(ACCENT)),
        Span::raw(chat.input.clone()),
    ]);
    frame.render_widget(Paragraph::new(line).block(style::frame()), area);
    if chat.picker.is_none() && area.width > 4 && area.height > 2 {
        let prefix = 2u16;
        let offset = u16::try_from(chat.cursor).unwrap_or(u16::MAX);
        let max_x = area.x + area.width.saturating_sub(2);
        let x = (area.x + 1 + prefix + offset).min(max_x);
        frame.set_cursor_position((x, area.y + 1));
    }
}

fn render_footer(chat: &Chat, frame: &mut Frame, area: Rect) {
    let hints: &[(&str, &str)] = if chat.main_busy.is_some() {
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
    frame.render_widget(Paragraph::new(Line::from(hint_spans(hints))), area);
}

fn hint_spans(hints: &[(&str, &str)]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, (key, description)) in hints.iter().enumerate() {
        let gap = if i == 0 { " " } else { "   " };
        spans.push(Span::raw(format!("{gap}{key}")));
        spans.push(Span::styled(
            format!(" {description}"),
            Style::new().fg(MUTED),
        ));
    }
    spans
}

fn render_picker(picker: &ModelPicker, frame: &mut Frame, area: Rect) {
    if area.width < 12 || area.height < 5 {
        return;
    }
    let view = picker.view();
    let max_w = area.width.min(74);
    let width = area.width.saturating_sub(6).clamp(12, max_w);
    let max_h = area.height.saturating_sub(2).max(5);
    let height = u16::try_from(view.lines.len() + 4)
        .unwrap_or(14)
        .clamp(5, max_h);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line<'_>> = view
        .lines
        .iter()
        .map(|item| {
            let prefix = if item.selected { " ▸ " } else { "   " };
            let style = if item.selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            Line::styled(format!("{prefix}{}", item.text), style)
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(format!(" {}", view.footer)));

    let widget = Paragraph::new(lines)
        .block(style::frame().title(view.title))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

fn render_slash_popup(chat: &Chat, frame: &mut Frame, input: Rect, full: Rect) {
    let matches = chat.slash_matches();
    if matches.is_empty() || input.y <= full.y + 3 || full.width < 20 {
        return;
    }
    let selected = chat.slash_selected.min(matches.len() - 1);
    let max_h = input.y.saturating_sub(full.y);
    let height = u16::try_from(matches.len() + 2).unwrap_or(7).min(max_h);
    let width = full.width.saturating_sub(4).clamp(20, 68);
    let popup = Rect {
        x: full.x + 1,
        y: input.y.saturating_sub(height),
        width: width.min(full.width.saturating_sub(1)),
        height,
    };
    frame.render_widget(Clear, popup);
    let lines = slash_popup_lines(&matches, selected);
    let block = style::frame().title(" Commands (Tab fill · Enter run) ");
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn slash_popup_lines<'a>(matches: &[&'static SlashCommand], selected: usize) -> Vec<Line<'a>> {
    matches
        .iter()
        .enumerate()
        .map(|(i, cmd)| {
            let prefix = if i == selected { " ▸ " } else { "   " };
            let style = if i == selected {
                Style::default().add_modifier(Modifier::REVERSED)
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
    use crate::chat::state::RunPanel;
    use onerig_core::config::{EXAMPLE, parse};
    use onerig_core::plan::{Plan, Task};
    use onerig_core::session::TranscriptEntry;
    use onerig_core::turn::Proposal;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;

    fn view(chat: &Chat) -> View<'_> {
        View {
            chat,
            titles: vec!["s1".into()],
            active: 0,
        }
    }

    fn screen_buffer(chat: &Chat, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(&view(chat), frame)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// The column where `needle` starts in a row, counted in characters.
    fn column_of(row: &str, needle: &str) -> u16 {
        let byte = row.find(needle).expect("the needle is in the row");
        u16::try_from(row[..byte].chars().count()).expect("the column fits")
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol().to_string())
            .collect()
    }

    fn screen_text(chat: &Chat, width: u16, height: u16) -> String {
        let buffer = screen_buffer(chat, width, height);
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
        });
        chat.apply_transcript(&TranscriptEntry::Planner {
            text: "Proposed.".into(),
            plan: Some(Proposal {
                goal: "Add sub".into(),
                plan: Plan {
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
        assert!(narrow.contains("owner → planner: add sub"));
    }

    #[test]
    fn the_screen_has_rounded_frames_a_status_chip_and_coloured_bars() {
        for width in [80u16, 120] {
            let cfg = parse(EXAMPLE, false).unwrap();
            let mut chat = Chat::new(&cfg);
            chat.apply_transcript(&TranscriptEntry::Owner {
                text: "add sub".into(),
                btw: false,
            });
            chat.main_busy = Some("run".into());

            let buffer = screen_buffer(&chat, width, 30);
            let screen = (0..buffer.area.height)
                .map(|y| row_text(&buffer, y))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(screen.contains('╭'));
            assert!(screen.contains("● run"));
            assert!(!screen.contains("○ ready"));

            let y = (0..buffer.area.height)
                .find(|&y| row_text(&buffer, y).contains("owner → planner"))
                .expect("the owner message is on screen");
            let x = (0..buffer.area.width)
                .find(|&x| buffer[(x, y)].symbol() == "┃")
                .expect("the message has a bar");
            assert_eq!(buffer[(x, y)].fg, Color::Green);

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
    fn the_panel_ends_long_role_lines_with_an_ellipsis() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        assert!(chat.role_summary[0].chars().count() > 33);
        let expected = fit(&chat.role_summary[0], 33);
        assert!(expected.ends_with('…'));
        assert!(screen_text(&chat, 80, 30).contains(&expected));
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

        // Narrow & tiny resize never panics and stays responsive.
        let narrow = screen_text(&chat, 48, 14);
        assert!(narrow.contains("▌▙ onerig"));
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
    fn the_panel_needs_80_columns_and_8_body_rows() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let chat = Chat::new(&cfg);

        assert!(screen_text(&chat, 80, 30).contains("Lanes"));
        assert!(!screen_text(&chat, 79, 30).contains("Lanes"));
        assert!(screen_text(&chat, 100, 13).contains("Lanes"));
        assert!(!screen_text(&chat, 100, 12).contains("Lanes"));
    }

    #[test]
    fn a_waiting_plan_shows_in_the_status_bar() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.apply_transcript(&TranscriptEntry::Owner {
            text: "add sub".into(),
            btw: false,
        });
        chat.apply_transcript(&TranscriptEntry::Planner {
            text: "Proposed.".into(),
            plan: Some(Proposal {
                goal: "Add sub".into(),
                plan: Plan {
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
        assert!(screen.contains("send   /model providers"));
    }

    #[test]
    fn the_input_cursor_sits_after_the_prompt() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);
        chat.input = "ab".into();
        chat.cursor = 2;

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| render(&view(&chat), frame)).unwrap();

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
    fn a_newer_version_adds_the_update_note_to_the_banner() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);

        assert!(!screen_text(&chat, 100, 24).contains("/update to install"));

        chat.update_note = Some("9.9.9".into());
        assert!(screen_text(&chat, 100, 24).contains("/update to install v9.9.9"));
        assert!(screen_text(&chat, 48, 14).contains("/update to install v9.9.9"));
    }
}
