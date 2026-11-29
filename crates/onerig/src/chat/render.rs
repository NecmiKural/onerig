//! Ratatui rendering for the interactive chat screen and `/model` modal.

use onerig_core::turn::TaskMark;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

use crate::chat::picker::ModelPicker;
use crate::chat::state::{Chat, SlashCommand};

const PANEL_WIDTH: u16 = 36;
const MIN_PANEL_COLS: u16 = 80;

const OUROBOROS: [&str; 5] = [
    "  ╭──────╮ ",
    "╭─╯╭────╮╰╮",
    "│  │    ◈▸│",
    "╰─╮╰────╯╭╯",
    "  ╰──────╯ ",
];

pub fn render(chat: &Chat, frame: &mut Frame) {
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
    let status = match (&chat.main_busy, chat.side_busy) {
        (Some(main), true) => format!(" [{main} + btw]"),
        (Some(main), false) => format!(" [{main}]"),
        (None, true) => " [btw]".to_string(),
        (None, false) => String::new(),
    };
    let text = format!(" ◈ onerig v{}{status}", env!("CARGO_PKG_VERSION"));
    frame.render_widget(Paragraph::new(text), area);
}

fn render_conversation(chat: &Chat, frame: &mut Frame, area: Rect) {
    let block = Block::bordered().title(" Conversation ");
    let inner_width = usize::from(area.width.saturating_sub(2)).max(1);
    let inner_height = usize::from(area.height.saturating_sub(2)).max(1);
    let mut wrapped: Vec<Line<'static>> = welcome_banner(chat, inner_width);
    for line in &chat.lines {
        wrapped.extend(wrap_text(line, inner_width).into_iter().map(Line::from));
    }
    let total = wrapped.len();
    let end = total.saturating_sub(chat.scroll_from_bottom);
    let start = end.saturating_sub(inner_height);
    frame.render_widget(
        Paragraph::new(wrapped[start..end].to_vec()).block(block),
        area,
    );
}

fn welcome_banner(chat: &Chat, width: usize) -> Vec<Line<'static>> {
    let ver = env!("CARGO_PKG_VERSION");
    if width < 54 {
        return vec![
            Line::styled(
                format!("◈▸ o n e r i g  v{ver}"),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                "type / for commands · /model",
                Style::default().fg(Color::DarkGray),
            ),
            Line::from(""),
        ];
    }
    let info = [
        format!("  o n e r i g  v{ver}"),
        "  one rig for every agent harness".into(),
        format!("  {}", chat.role_summary[0]),
        format!("  {}", chat.role_summary[2]),
        "  type / for commands · /model to configure".into(),
    ];
    let ring_style = Style::default().fg(Color::Cyan);
    let mut lines: Vec<Line<'static>> = OUROBOROS
        .iter()
        .zip(info)
        .enumerate()
        .map(|(i, (ring, text))| {
            let info_style = if i == 0 {
                Style::default().add_modifier(Modifier::BOLD)
            } else if i == 1 || i == 4 {
                Style::default().fg(Color::DarkGray)
            } else {
                Style::default()
            };
            Line::from(vec![
                Span::styled(*ring, ring_style),
                Span::styled(text, info_style),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines
}

fn render_panel(chat: &Chat, frame: &mut Frame, area: Rect) {
    let desired = u16::try_from(chat.lanes.len() + chat.role_summary.len() + 3).unwrap_or(10);
    let lanes_len = desired.min(area.height.saturating_sub(4));
    let [tasks_area, lanes_area] =
        Layout::vertical([Constraint::Min(4), Constraint::Length(lanes_len)]).areas(area);

    let task_lines = panel_task_lines(chat);
    let task_title = match chat.active_run.as_ref().and_then(|r| r.lane.as_deref()) {
        Some(lane) => format!(" Tasks ({lane}) "),
        None if chat.waiting_plan.is_some() => " Tasks (proposed) ".to_string(),
        None => " Tasks ".to_string(),
    };
    frame.render_widget(
        Paragraph::new(task_lines).block(Block::bordered().title(task_title)),
        tasks_area,
    );

    let mut lane_lines: Vec<Line<'_>> = chat
        .role_summary
        .iter()
        .map(|s| Line::from(format!(" {s}")))
        .collect();
    lane_lines.push(Line::from(""));
    for lane in &chat.lanes {
        lane_lines.push(Line::from(format!(
            " {:<10} {:<6} {}",
            lane.name, lane.harness, lane.status
        )));
    }
    frame.render_widget(
        Paragraph::new(lane_lines).block(Block::bordered().title(" Roles & Lanes ")),
        lanes_area,
    );
}

fn panel_task_lines(chat: &Chat) -> Vec<Line<'_>> {
    if let Some(run) = &chat.active_run {
        return run
            .tasks
            .iter()
            .enumerate()
            .map(|(i, (title, mark))| {
                let icon = match mark {
                    TaskMark::Done => "✓",
                    TaskMark::Current => "▸",
                    TaskMark::Waiting => "·",
                };
                Line::from(format!(" {icon} t{} {title}", i + 1))
            })
            .collect();
    }
    if let Some(waiting) = &chat.waiting_plan {
        return waiting
            .plan
            .tasks
            .iter()
            .enumerate()
            .map(|(i, t)| Line::from(format!(" · t{} {}", i + 1, t.title)))
            .collect();
    }
    vec![Line::from(" (no active plan)")]
}

fn render_input(chat: &Chat, frame: &mut Frame, area: Rect) {
    let line = format!("> {}", chat.input);
    frame.render_widget(
        Paragraph::new(line).block(Block::bordered().title(" Message ")),
        area,
    );
    if chat.picker.is_none() && area.width > 4 && area.height > 2 {
        let prefix = 2u16;
        let offset = u16::try_from(chat.cursor).unwrap_or(u16::MAX);
        let max_x = area.x + area.width.saturating_sub(2);
        let x = (area.x + 1 + prefix + offset).min(max_x);
        frame.set_cursor_position((x, area.y + 1));
    }
}

fn render_footer(chat: &Chat, frame: &mut Frame, area: Rect) {
    let text = if chat.main_busy.is_some() {
        " /btw <q> ask meanwhile  /stop cancel  /quit exit  PgUp/PgDn scroll"
    } else if chat.waiting_plan.is_some() {
        " /go approve plan  /model providers  @lane <task>  /quit exit"
    } else {
        " Enter send  /model providers  @lane <task>  PgUp/PgDn scroll  /quit exit"
    };
    frame.render_widget(Paragraph::new(text), area);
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
        .block(Block::bordered().title(view.title))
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
    let block = Block::bordered().title(" Commands (Tab fill · Enter run) ");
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

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        if count >= width {
            out.push(std::mem::take(&mut current));
            count = 0;
        }
        current.push(ch);
        count += 1;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config::{EXAMPLE, parse};
    use onerig_core::plan::{Plan, Task};
    use onerig_core::session::TranscriptEntry;
    use onerig_core::turn::Proposal;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen_text(chat: &Chat, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(chat, frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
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

        assert!(wide.contains("Tasks (proposed)"));
        assert!(wide.contains("Roles & Lanes"));
        assert!(wide.contains("t1 Add subtract"));
        assert!(!narrow.contains("Roles & Lanes"));
        assert!(narrow.contains("owner → planner: add sub"));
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
    fn renders_ouroboros_banner_slash_popup_and_adapts_on_resize() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut chat = Chat::new(&cfg);

        let startup_wide = screen_text(&chat, 100, 24);
        assert!(startup_wide.contains("◈▸"));
        assert!(startup_wide.contains("o n e r i g"));

        chat.input = "/".into();
        chat.cursor = 1;
        let with_slash = screen_text(&chat, 100, 24);
        assert!(with_slash.contains("Commands"));
        assert!(with_slash.contains("/model"));
        assert!(with_slash.contains("/btw <question>"));

        // Narrow & tiny resize never panics and stays responsive.
        let narrow = screen_text(&chat, 48, 14);
        assert!(narrow.contains("o n e r i g"));
        chat.open_picker(&cfg);
        let tiny_picker = screen_text(&chat, 24, 9);
        assert!(tiny_picker.contains("Models"));
    }
}
