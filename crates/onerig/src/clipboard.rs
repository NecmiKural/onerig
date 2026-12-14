//! Putting the conversation on the clipboard: the owner's ask of 2026-12-14,
//! "chatteki konuşmaları nasıl kopyalayabilirim".
//!
//! A TUI takes the mouse, so a terminal's own selection is the only other way
//! to copy, and it stops at the visible screen. `/copy` writes the text where
//! the platform's clipboard reads it: `clip` on Windows and `pbcopy` on macOS
//! (both take the text on stdin), and the OSC 52 escape everywhere else — and
//! on those two when the command is missing, since some terminals answer it.

use std::io::Write;
use std::process::{Command, Stdio};

/// Copies `text`, reporting what went wrong when nothing accepted it.
pub fn copy(text: &str) -> Result<(), String> {
    let mut problems: Vec<String> = Vec::new();
    for program in platform_programs() {
        match pipe_to(program, text) {
            Ok(()) => return Ok(()),
            Err(reason) => problems.push(reason),
        }
    }
    match osc52(text) {
        Ok(()) => Ok(()),
        Err(reason) => {
            problems.push(reason);
            Err(problems.join("; "))
        }
    }
}

/// The clipboard commands of this platform, in the order they are tried.
fn platform_programs() -> &'static [&'static str] {
    if cfg!(windows) {
        &["clip"]
    } else if cfg!(target_os = "macos") {
        &["pbcopy"]
    } else {
        &[]
    }
}

/// Runs `program` with `text` on its stdin.
fn pipe_to(program: &str, text: &str) -> Result<(), String> {
    let mut child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| format!("{program}: no stdin"))?
        .write_all(text.as_bytes())
        .map_err(|error| format!("{program}: {error}"))?;
    let status = child
        .wait()
        .map_err(|error| format!("{program}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with {status}"))
    }
}

/// The OSC 52 sequence a terminal answers by setting the clipboard. Its size
/// is capped by most terminals, so a long transcript goes through the
/// platform's own command instead.
fn osc52(text: &str) -> Result<(), String> {
    const LIMIT: usize = 100_000;
    if text.len() > LIMIT {
        return Err(format!("over {LIMIT} bytes for a terminal's clipboard"));
    }
    let sequence = format!("\x1b]52;c;{}\x1b\\", base64(text.as_bytes()));
    let mut out = std::io::stdout();
    out.write_all(sequence.as_bytes())
        .map_err(|error| error.to_string())?;
    out.flush().map_err(|error| error.to_string())
}

/// Standard base64, padded: what OSC 52 takes.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let triple = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for shift in [18, 12, 6, 0] {
            out.push(ALPHABET[((triple >> shift) & 0x3f) as usize] as char);
        }
        let missing = 3 - chunk.len();
        out.truncate(out.len() - missing);
        out.push_str(&"=".repeat(missing));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads_to_four_characters_per_three_bytes() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"hello\n"), "aGVsbG8K");
        // Bytes over 127, as a UTF-8 conversation has.
        assert_eq!(base64("ok…".as_bytes()), "b2vigKY=");
    }

    #[test]
    fn a_transcript_over_the_terminal_limit_is_refused() {
        let long = "x".repeat(100_001);

        assert!(osc52(&long).is_err());
    }
}
