//! Ctrl-K: one overlay over every command (owner's ask, 2026-12-14, from
//! `docs/designs/inspirations/practical-ux.md` section 3.4).
//!
//! The `/` popup filters command names by their prefix while the owner types;
//! this one is a place to look things up — it searches the descriptions too,
//! and Enter runs what is highlighted. It holds no state of its own beyond the
//! query, so nothing on disk or in the chat changes while it is open.

use ratatui::crossterm::event::{KeyCode, KeyEvent};

use super::picker::{PickerLine, PickerView};
use super::state::{SlashCommand, slash_commands};

/// What the screen should do after a key in the palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PaletteAction {
    None,
    Close,
    Run(&'static SlashCommand),
}

pub(super) struct Palette {
    query: String,
    selected: usize,
}

impl Palette {
    pub(super) fn new() -> Palette {
        Palette {
            query: String::new(),
            selected: 0,
        }
    }

    /// The commands the query keeps, in the table's order.
    fn matches(&self) -> Vec<&'static SlashCommand> {
        let needle = self.query.trim().to_lowercase();
        slash_commands()
            .iter()
            .filter(|command| {
                needle.is_empty()
                    || command.usage.to_lowercase().contains(&needle)
                    || command.description.to_lowercase().contains(&needle)
            })
            .collect()
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> PaletteAction {
        let matches = self.matches();
        match key.code {
            KeyCode::Esc => PaletteAction::Close,
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                PaletteAction::None
            }
            KeyCode::Down => {
                if self.selected + 1 < matches.len() {
                    self.selected += 1;
                }
                PaletteAction::None
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                PaletteAction::None
            }
            KeyCode::Enter => match matches.get(self.selected) {
                Some(command) => PaletteAction::Run(command),
                None => PaletteAction::None,
            },
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .contains(ratatui::crossterm::event::KeyModifiers::CONTROL) =>
            {
                self.query.push(ch);
                self.selected = 0;
                PaletteAction::None
            }
            _ => PaletteAction::None,
        }
    }

    pub(super) fn view(&self) -> PickerView {
        let matches = self.matches();
        let lines = if matches.is_empty() {
            vec![PickerLine {
                text: format!("nothing matches {}", self.query.trim()),
                selected: false,
            }]
        } else {
            matches
                .iter()
                .enumerate()
                .map(|(index, command)| PickerLine {
                    text: format!("{:<22} {}", command.usage, command.description),
                    selected: index == self.selected.min(matches.len() - 1),
                })
                .collect()
        };
        PickerView {
            title: match self.query.is_empty() {
                true => " Commands ".to_string(),
                false => format!(" Commands · {} ", self.query),
            },
            lines,
            footer: "type to search · Enter run · Esc close".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(palette: &mut Palette, text: &str) {
        for ch in text.chars() {
            palette.handle_key(key(KeyCode::Char(ch)));
        }
    }

    fn rows(palette: &Palette) -> Vec<String> {
        palette
            .view()
            .lines
            .iter()
            .map(|line| line.text.clone())
            .collect()
    }

    #[test]
    fn the_palette_lists_every_command_until_it_is_typed_into() {
        let mut palette = Palette::new();
        let all = rows(&palette);
        assert_eq!(all.len(), slash_commands().len());
        assert!(all.iter().any(|row| row.starts_with("/copy")), "{all:?}");

        type_text(&mut palette, "clipboard");

        let found = rows(&palette);
        assert!(
            found.iter().any(|row| row.contains("/copy")),
            "found by its description: {found:?}"
        );
        assert!(found.len() < all.len(), "and only the matching ones");
    }

    #[test]
    fn a_query_that_matches_nothing_says_so() {
        let mut palette = Palette::new();

        type_text(&mut palette, "zzz");

        assert_eq!(rows(&palette), vec!["nothing matches zzz"]);
        assert_eq!(palette.handle_key(key(KeyCode::Enter)), PaletteAction::None);
    }

    /// The name of the command an action would run.
    fn run(action: PaletteAction) -> &'static str {
        match action {
            PaletteAction::Run(command) => command.name,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn enter_runs_the_highlighted_command() {
        let mut palette = Palette::new();
        type_text(&mut palette, "copy");

        assert_eq!(run(palette.handle_key(key(KeyCode::Enter))), "/copy");
    }

    #[test]
    fn the_arrows_move_the_choice_and_stop_at_the_ends() {
        let mut palette = Palette::new();
        type_text(&mut palette, "lane");
        let listed = rows(&palette);
        assert!(listed.len() >= 2, "{listed:?}");
        let second = listed[1]
            .split_whitespace()
            .next()
            .expect("a usage")
            .to_string();

        palette.handle_key(key(KeyCode::Down));
        assert_eq!(run(palette.handle_key(key(KeyCode::Enter))), second);

        // Up from the first row stays there, Down from the last too.
        let mut top = Palette::new();
        type_text(&mut top, "lane");
        top.handle_key(key(KeyCode::Up));
        assert_eq!(
            run(top.handle_key(key(KeyCode::Enter))),
            listed[0].split_whitespace().next().unwrap()
        );
        for _ in 0..listed.len() + 3 {
            palette.handle_key(key(KeyCode::Down));
        }
        let last = listed.last().unwrap().split_whitespace().next().unwrap();
        assert_eq!(run(palette.handle_key(key(KeyCode::Enter))), last);
    }

    #[test]
    fn escape_closes_the_palette() {
        let mut palette = Palette::new();

        assert_eq!(palette.handle_key(key(KeyCode::Esc)), PaletteAction::Close);
    }

    #[test]
    fn backspace_widens_the_search_again() {
        let mut palette = Palette::new();
        type_text(&mut palette, "copy");
        let narrow = rows(&palette).len();

        palette.handle_key(key(KeyCode::Backspace));
        palette.handle_key(key(KeyCode::Backspace));

        assert!(rows(&palette).len() > narrow);
    }
}
