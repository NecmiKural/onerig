//! Draws the window: three columns of panes with their titles on the border,
//! the look of the web page and the terminal (docs/designs/village.md, "The
//! look").

use rune::tok::{Family, TextStyle};
use rune::{Color, Cx, El, GrowthSpec, ScrollSpec, Tx, col, el, row, spacer, text, text_input};

use crate::state::{Agent, Diff, DiffLine, Lamp, PROMPT, Stage, State, Tab, line_tab};

const MONO: TextStyle = TextStyle::new(13.0, 400.0)
    .family(Family::SystemMono)
    .lh(19.0);
const BOLD: TextStyle = TextStyle::new(13.0, 700.0)
    .family(Family::SystemMono)
    .lh(19.0);
const SMALL: TextStyle = TextStyle::new(12.0, 400.0)
    .family(Family::SystemMono)
    .lh(17.0);
const GAP: f32 = 14.0;

fn rgb(hex: u32) -> Color {
    let [_, r, g, b] = hex.to_be_bytes();
    Color::srgb_u8(r, g, b)
}

// The page's colours, by the names they have there (remote/app.css).
fn ink() -> Color {
    rgb(0x0d1117)
}
fn raise() -> Color {
    rgb(0x17202a)
}
fn line() -> Color {
    rgb(0x303c49)
}
fn bright() -> Color {
    rgb(0xe6edf3)
}
fn muted() -> Color {
    rgb(0x93a1af)
}
fn sail() -> Color {
    rgb(0x3ccfc4)
}
fn red() -> Color {
    rgb(0xff7a6b)
}
fn amber() -> Color {
    rgb(0xffb13b)
}

fn glow(lamp: Lamp) -> Color {
    match lamp {
        Lamp::Working => rgb(0x46d65a),
        Lamp::Waiting => amber(),
        Lamp::Failed => red(),
        Lamp::Sleeping => rgb(0x93a7dd),
        Lamp::Idle => muted(),
    }
}

fn small(words: impl Into<String>) -> El {
    text(words.into()).font(SMALL).color(muted())
}

fn wrapped(words: impl Into<String>) -> El {
    text(words.into()).font(MONO).color(bright()).wrap()
}

fn lamp(of: Lamp) -> El {
    el().size(8.0, 8.0).fill(glow(of)).self_center()
}

/// A pane with its title on the border. The border takes the sail's colour
/// while the focus is inside.
fn pane(key: &'static str, title: String, body: El) -> El {
    let title = text(title)
        .font(SMALL)
        .color(muted())
        .role("heading")
        .fill(ink())
        .px(7.0)
        .absolute(10.0, -9.0);
    col()
        .key(key)
        .min_h(0.0)
        .padding(12.0)
        .pt(16.0)
        .radius(4.0)
        .border(1.0, line())
        .focus_within_ring(1.0, -1.0, sail())
        .child(body)
        .child(title)
}

fn keycap(key: &str, color: Color) -> El {
    text(key.to_string())
        .font(SMALL)
        .color(color)
        .px(5.0)
        .radius(3.0)
        .border(1.0, line())
        .a11y_hidden()
}

/// A button, with the key that presses it when it has one.
fn button(
    label: &str,
    key: Option<&str>,
    color: Color,
    press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut button = row()
        .key(format!("do-{label}"))
        .role("button")
        .label(label)
        .focusable(true)
        .h(28.0)
        .px(11.0)
        .gap(8.0)
        .center()
        .radius(3.0)
        .border(1.0, line())
        .hover_border(sail())
        .on_press(press);
    if let Some(key) = key {
        button = button.child(keycap(key, sail()));
    }
    button.child(
        text(label.to_string())
            .font(MONO)
            .color(color)
            .a11y_hidden(),
    )
}

/// The logo's mast and sail, one square per pixel of the original.
fn logo() -> El {
    const SAIL: [f32; 8] = [1.0, 3.0, 4.0, 5.0, 6.0, 6.0, 7.0, 7.0];
    let dot = 2.0;
    let mast = el().size(dot, 9.0 * dot).fill(bright()).absolute(0.0, 0.0);
    let rows = SAIL.iter().enumerate().map(|(y, width)| {
        el().size(width * dot, dot)
            .fill(sail())
            .absolute(2.0 * dot, y as f32 * dot)
    });
    el().size(9.0 * dot, 9.0 * dot)
        .child(mast)
        .children(rows)
        .a11y_hidden()
}

fn header(state: &State) -> El {
    let (light, word) = match state.stage {
        Stage::Live => (Lamp::Working, "live"),
        Stage::Connecting => (Lamp::Waiting, "connecting"),
        Stage::Pairing => (Lamp::Idle, "not paired"),
    };
    let count = |of: fn(&Tab) -> bool| state.tabs.iter().filter(|tab| of(tab)).count();
    let waiting = count(Tab::needs_owner);
    let working = count(|tab| tab.activity().0 == Lamp::Working);
    let mut header = row()
        .items_center()
        .gap(10.0)
        .child(logo())
        .child(text("onerig").font(BOLD).color(bright()))
        .child(spacer());
    if state.stage == Stage::Live {
        let tally = |of, words: String| row().gap(7.0).child(lamp(of)).child(small(words));
        header = header
            .child(tally(Lamp::Working, format!("{working} working")))
            .child(tally(
                Lamp::Waiting,
                format!(
                    "{waiting} {}",
                    if waiting == 1 {
                        "needs you"
                    } else {
                        "need you"
                    }
                ),
            ))
            .child(tally(
                Lamp::Idle,
                format!("{} resting", state.tabs.len() - working - waiting),
            ))
            .child(small("│"));
    }
    header
        .child(lamp(light))
        .child(small(format!("{word} {}", state.address)))
}

fn session(number: usize, tab: &Tab, selected: bool) -> El {
    let (light, word) = tab.activity();
    let id = tab.id.clone();
    let number = if number > 9 {
        " ".to_string()
    } else {
        number.to_string()
    };
    let name = row()
        .gap(9.0)
        .child(text(number).font(MONO).color(sail()))
        .child(text(tab.name()).font(MONO).color(bright()).truncate());
    let target = if tab.target { "▸ target" } else { "" };
    let state = row()
        .gap(9.0)
        .pl(17.0)
        .child(lamp(light))
        .child(small(word).color(glow(light)))
        .child(spacer())
        .child(small(target).color(sail()));
    col()
        .key(format!("session-{}", tab.id))
        .role("listitem")
        .label(tab.name())
        .focusable(true)
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .radius(3.0)
        .fill(if selected { raise() } else { ink() })
        .hover(raise())
        .on_press(move |state: &mut State| state.select(id.clone()))
        .child(name)
        .child(state)
}

fn sessions(state: &State) -> El {
    let rows = state
        .tabs
        .iter()
        .enumerate()
        .map(|(index, tab)| session(index + 1, tab, tab.id == state.selected));
    let list = col()
        .key("session-list")
        .scroll(ScrollSpec::default())
        .grow(1.0)
        .min_h(0.0)
        .child(col().gap(4.0).children(rows));
    let new = button("New", Some("n"), bright(), |state, tx| {
        state.write("/new ", tx)
    });
    let body = col().grow(1.0).min_h(0.0).gap(10.0).child(list).child(new);
    pane("sessions", "sessions".into(), body).w(256.0)
}

/// A feed line; one of another session steps back.
fn feed_line(line: &str, current: usize) -> El {
    let other = line_tab(line).is_some_and(|tab| tab != current);
    let color = if other { muted() } else { bright() };
    wrapped(line).color(color).selectable(true)
}

fn feed(state: &State) -> El {
    let current = state.current_number();
    let lines = state.feed.iter().map(|line| feed_line(line, current));
    let body = col()
        .key("feed-lines")
        .scroll(ScrollSpec { stick_bottom: true })
        .grow(1.0)
        .min_h(0.0)
        .child(col().gap(5.0).children(lines));
    pane("feed", "feed".into(), body).grow(1.0)
}

fn diff_line(line: &DiffLine) -> El {
    let (fill, color) = match line.kind.as_str() {
        "added" => (rgb(0x0e2f1d), rgb(0xb6f2c4)),
        "removed" => (rgb(0x3a161a), rgb(0xffbdb5)),
        "hunk" => (ink(), sail()),
        "file" => (raise(), bright()),
        "context" => (ink(), bright()),
        _ => (ink(), muted()),
    };
    let number = line.number.map_or(String::new(), |n| n.to_string());
    row()
        .fill(fill)
        .gap(10.0)
        .child(small(format!("{number:>5}")).font(SMALL.lh(19.0)))
        .child(
            wrapped(line.text.as_str())
                .color(color)
                .grow(1.0)
                .selectable(true),
        )
}

fn diff(diff: &Diff) -> El {
    let lines = col()
        .key("diff-rows")
        .growth(GrowthSpec::default())
        .virtual_rows(
            diff.lines.len(),
            19.0,
            |_: &State, index| format!("line-{index}").into(),
            |state: &State, index| {
                let line = state.diff.as_ref().and_then(|diff| diff.lines.get(index));
                line.map_or_else(el, diff_line)
            },
        );
    let scroll = col()
        .key("diff-lines")
        .scroll(ScrollSpec::default())
        .grow(1.0)
        .min_h(0.0)
        .child(lines);
    let keys = row()
        .gap(8.0)
        .items_center()
        .child(keycap("[", sail()))
        .child(keycap("]", sail()))
        .child(small("task before or after"))
        .child(spacer())
        .child(button("Close", Some("d"), bright(), |state, _| {
            state.toggle_diff()
        }));
    let body = col()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .child(scroll)
        .child(keys);
    pane("diff", diff.title.clone(), body).grow(1.0)
}

fn prompt(state: &State) -> El {
    let title = state
        .tabs
        .iter()
        .find(|tab| tab.target)
        .map_or(String::new(), |tab| format!("send to {}", tab.name()));
    let body = if state.can_write() {
        text_input(&state.prompt, MONO)
            .key(PROMPT)
            .label("Message or command")
            .placeholder("message or /command", muted())
            .color(bright())
            .caret_color(sail())
            .grow(1.0)
            .on_edit(|state: &mut State| &mut state.prompt)
            .on_submit(|state: &mut State, _| state.submit())
    } else {
        text("this session is not the target; t makes it the target")
            .font(MONO)
            .color(muted())
            .truncate()
    };
    let field = row()
        .gap(9.0)
        .child(text("❯").font(MONO).color(sail()).a11y_hidden())
        .child(body);
    pane("send", title, field)
}

fn agent(agent: &Agent, last: bool) -> El {
    let (light, word) = agent.activity();
    // The tree's branch: down to this agent's lamp, and on to the next one.
    let rest = if last { 0.0 } else { 1.0 };
    let rail = col()
        .w(12.0)
        .child(el().h(12.0).border_sides([0.0, 0.0, 1.0, 1.0], line()))
        .child(el().grow(1.0).border_sides([0.0, 0.0, 0.0, rest], line()));
    let head = row()
        .gap(8.0)
        .child(lamp(light))
        .child(text(agent.name()).font(MONO).color(bright()).truncate())
        .child(spacer())
        .child(small(word).color(glow(light)));
    let notes = [&agent.task, &agent.quota].into_iter().flatten();
    let notes = notes.map(|note| small(note.as_str()).truncate().pl(16.0));
    let words = col()
        .grow(1.0)
        .min_w(0.0)
        .py(3.0)
        .child(head)
        .children(notes);
    row().gap(8.0).child(rail).child(words)
}

/// One cell for each task, or twenty for a longer plan.
fn progress(done: usize, total: usize) -> String {
    let cells = total.min(20);
    let full = (done.min(total) * cells).checked_div(total).unwrap_or(0);
    format!(
        "{}{} {done}/{total}",
        "■".repeat(full),
        "□".repeat(cells - full)
    )
}

fn fact(name: &str, value: &str) -> El {
    row()
        .gap(10.0)
        .child(small(name).w(56.0))
        .child(small(value).color(bright()).wrap().grow(1.0))
}

/// What the owner is asked: a question, or the plan to approve.
fn asked(state: &State, tab: &Tab) -> Option<El> {
    let words = tab.question.as_ref().or(tab.proposal.as_ref())?;
    let words = wrapped(words.as_str()).selectable(true);
    let mut card = col()
        .key("asked")
        .gap(10.0)
        .padding(10.0)
        .radius(3.0)
        .border(1.0, amber())
        .child(words);
    if state.approvable().is_some() {
        let approve = button("Approve plan", None, sail(), |state, _| state.approve());
        card = card.child(approve);
    }
    Some(card)
}

fn inspector(state: &State, tab: &Tab) -> El {
    let (light, word) = tab.activity();
    let mut facts = col()
        .gap(9.0)
        .child(text(tab.name()).font(BOLD).color(bright()).wrap())
        .child(
            row()
                .gap(8.0)
                .child(lamp(light))
                .child(small(word).color(glow(light))),
        );
    if tab.total > 0 {
        let bar = text(progress(tab.done, tab.total)).font(MONO).color(sail());
        facts = facts.child(bar);
    }
    if let Some(task) = &tab.task {
        facts = facts.child(wrapped(task.as_str()));
    }
    facts = facts.children(asked(state, tab));
    let last = tab.agents.len().saturating_sub(1);
    let agents = tab.agents.iter().enumerate();
    let crew = agents.map(|(index, one)| agent(one, index == last));
    let used = [("run", &tab.run_usage), ("session", &tab.session_usage)];
    let used = used
        .into_iter()
        .filter_map(|(name, usage)| Some(fact(name, usage.as_ref()?)));
    facts = facts
        .child(col().children(crew))
        .child(col().gap(3.0).children(used));
    let scroll = col()
        .key("inspector-facts")
        .scroll(ScrollSpec::default())
        .grow(1.0)
        .min_h(0.0)
        .child(facts);
    let body = col()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .child(scroll)
        .child(actions(state, tab));
    let title = format!("{} · {}", state.current_number(), tab.mode);
    pane("inspector", title, body).w(330.0)
}

fn actions(state: &State, tab: &Tab) -> El {
    let mut actions = row().gap(8.0);
    if !tab.target {
        actions = actions.child(button("Target", Some("t"), bright(), |state, _| {
            state.make_target()
        }));
    }
    actions = actions.child(button("Diff", Some("d"), bright(), |state, _| {
        state.toggle_diff()
    }));
    if tab.target {
        actions = actions.child(button("Status", None, bright(), |state, _| {
            state.send("/status")
        }));
    }
    if state.can_stop() {
        let label = if state.stopping {
            "Really stop"
        } else {
            "Stop"
        };
        actions = actions.child(button(label, None, red(), |state, _| state.stop()));
    }
    actions
}

fn footer(state: &State) -> El {
    const KEYS: [(&str, &str); 7] = [
        ("1-9", "session"),
        ("j k", "next, previous"),
        ("m", "message"),
        ("/", "command"),
        ("s", "setting"),
        ("d", "diff"),
        ("esc", "leave"),
    ];
    let keys = KEYS.iter().map(|(key, what)| {
        row()
            .gap(7.0)
            .child(keycap(key, sail()))
            .child(small(*what))
    });
    row()
        .items_center()
        .gap(14.0)
        .children(keys)
        .child(spacer())
        .child(small(state.note.as_str()).color(amber()).role("status"))
}

fn pairing(state: &State) -> El {
    let code = text_input(&state.code, MONO)
        .key("code")
        .label("Pairing code")
        .placeholder("six digits", muted())
        .color(bright())
        .caret_color(sail())
        .single_line()
        .grow(1.0)
        .on_edit(|state: &mut State| &mut state.code)
        .on_submit(|state: &mut State, _| state.submit_code());
    let field = row()
        .gap(9.0)
        .child(text("❯").font(MONO).color(sail()).a11y_hidden())
        .child(code);
    let body = col()
        .gap(14.0)
        .child(wrapped(
            "Type /remote pair web in onerig, then its code here.",
        ))
        .child(field)
        .child(small(state.note.as_str()).color(amber()).role("status"));
    let form = pane("pairing", "pair this window".into(), body).w(460.0);
    col().key("pairing-screen").grow(1.0).center().child(form)
}

fn connecting(state: &State) -> El {
    col()
        .key("connecting-screen")
        .grow(1.0)
        .center()
        .gap(6.0)
        .child(small(format!("looking for onerig at {}", state.address)))
        .child(small(state.note.as_str()).color(amber()))
}

fn workspace(state: &State, tab: &Tab) -> El {
    let middle = match &state.diff {
        Some(open) => diff(open),
        None => feed(state),
    };
    row()
        .key("workspace")
        .grow(1.0)
        .min_h(0.0)
        .gap(GAP)
        .child(sessions(state))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .gap(GAP)
                .child(middle)
                .child(prompt(state)),
        )
        .child(inspector(state, tab))
}

pub fn view(state: &State, _: &mut Cx<State>) -> El {
    let window = col()
        .w_full()
        .h_full()
        .padding(GAP)
        .gap(GAP)
        .fill(ink())
        .child(header(state));
    match state.current() {
        _ if state.stage == Stage::Pairing => window.child(pairing(state)),
        Some(tab) => window
            .child(workspace(state, tab))
            .child(footer(state).key("footer")),
        None => window.child(connecting(state)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_has_a_cell_for_each_task_and_at_most_twenty() {
        assert_eq!(progress(2, 5), "■■□□□ 2/5");
        assert_eq!(progress(40, 40), format!("{} 40/40", "■".repeat(20)));
        assert_eq!(progress(0, 0), " 0/0");
    }
}
