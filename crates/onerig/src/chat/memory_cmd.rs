//! The `/memory` commands: show the file, append a note, or open it in the
//! owner's editor (build step 16).

use std::path::Path;
use std::process::Command;

use onerig_core::memory::{self, EntryKind};

use super::Tab;

/// `/memory`: the file's path, size, lesson count and last entry.
pub(super) fn show(tab: &mut Tab) {
    let path = memory::path(&tab.main_repo);
    match memory::read_text(&tab.main_repo) {
        Ok(text) => {
            tab.chat.push_system(&format!(
                "memory: {} ({} bytes)",
                path.display(),
                text.len()
            ));
            tab.chat.push_system(&memory::lessons_line(&text));
            match memory::last_entry(&text) {
                Some(entry) => {
                    tab.chat.push_system("last entry:");
                    tab.chat
                        .push_lines(entry.lines().map(|line| format!("  {line}")));
                }
                None => tab.chat.push_system("no entries yet"),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tab.chat
                .push_system(&format!("memory: {} (not created yet)", path.display()));
        }
        Err(error) => tab
            .chat
            .push_system(&format!("cannot read {}: {error}", path.display())),
    }
}

/// `/memory add <text>` or `/memory lesson <text>`: one entry of its own.
pub(super) fn add(tab: &mut Tab, kind: EntryKind, text: &str) {
    let path = memory::path(&tab.main_repo);
    match memory::append(&tab.main_repo, &memory::entry(kind, text)) {
        Ok(()) => tab
            .chat
            .push_system(&format!("{} added to {}", kind.noun(), path.display())),
        Err(error) => tab
            .chat
            .push_system(&format!("cannot add the {}: {error}", kind.noun())),
    }
}

/// `$VISUAL` before `$EDITOR`, split into words the way a shell would.
pub(super) fn editor_parts(visual: Option<&str>, editor: Option<&str>) -> Option<Vec<String>> {
    let chosen = [visual, editor]
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())?;
    let parts = split_words(chosen);
    (!parts.is_empty()).then_some(parts)
}

/// A small shell-like split: whitespace separates words, single and double
/// quotes group them, and a backslash outside single quotes escapes the next
/// character. `code --wait` therefore becomes two words.
fn split_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in text.chars() {
        if escaped {
            word.push(character);
            escaped = false;
            continue;
        }
        match quote {
            Some('\'') => {
                if character == '\'' {
                    quote = None;
                } else {
                    word.push(character);
                }
            }
            Some(_) => match character {
                '"' => quote = None,
                '\\' => escaped = true,
                other => word.push(other),
            },
            None => match character {
                '\\' => escaped = true,
                '\'' | '"' => quote = Some(character),
                other if other.is_whitespace() => {
                    if !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                    }
                }
                other => word.push(other),
            },
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Runs the editor on the memory file and returns its exit code.
pub(super) fn run_editor(parts: &[String], path: &Path) -> Result<i32, String> {
    let (program, args) = parts.split_first().ok_or("the editor is empty")?;
    let status = Command::new(program)
        .args(args)
        .arg(path)
        .status()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_wins_over_editor_and_words_split_like_a_shell() {
        assert_eq!(
            editor_parts(Some("code --wait"), Some("vim")),
            Some(vec!["code".into(), "--wait".into()])
        );
        assert_eq!(
            editor_parts(None, Some("code --wait")),
            Some(vec!["code".into(), "--wait".into()])
        );
        assert_eq!(
            editor_parts(Some("  "), Some("vim -f")),
            Some(vec!["vim".into(), "-f".into()])
        );
        assert_eq!(editor_parts(None, None), None);
        assert_eq!(editor_parts(Some("  "), Some("")), None);
    }

    #[test]
    fn quoted_words_stay_together() {
        assert_eq!(
            split_words(r#"code --wait "my editor" 'a b'"#),
            ["code", "--wait", "my editor", "a b"]
        );
        assert_eq!(split_words(r"my\ editor -f"), ["my editor", "-f"]);
    }
}
