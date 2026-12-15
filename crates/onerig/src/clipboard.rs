//! Putting the conversation on the clipboard: the owner's ask of 2026-12-14,
//! "chatteki konuşmaları nasıl kopyalayabilirim".
//!
//! A TUI takes the mouse, so a terminal's own selection is the only other way
//! to copy, and it stops at the visible screen. `/copy` writes the text where
//! the platform's clipboard reads it: `clip` on Windows and `pbcopy` on macOS
//! (both take the text on stdin), and the OSC 52 escape everywhere else — and
//! on those two when the command is missing, since some terminals answer it.
//!
//! The other direction is pasting an image (owner's ask, 2026-12-15): a
//! terminal sends nothing for an image-only clipboard, so `image` and `text`
//! read the clipboard themselves through the platform's own tools.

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

/// Reads an image on the clipboard, if there is one. A terminal sends
/// nothing for an image-only clipboard, so onerig asks the platform
/// itself: PowerShell's clipboard image on Windows, `osascript` on macOS,
/// `wl-paste` then `xclip` on Linux. `Ok(None)` is an ordinary clipboard
/// with no picture on it; the bytes are whatever the clipboard held
/// (PowerShell and osascript save PNG, wl-paste/xclip hand over the
/// image/png target).
pub fn image() -> Result<Option<Vec<u8>>, String> {
    if cfg!(windows) {
        let temp = std::env::temp_dir().join(format!("onerig-clip-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&temp);
        let quoted = temp.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; \
             $img = [System.Windows.Forms.Clipboard]::GetImage(); \
             if ($null -eq $img) {{ exit 3 }}; \
             $img.Save('{quoted}', [System.Drawing.Imaging.ImageFormat]::Png); exit 0"
        );
        let saved = capture(
            "powershell",
            &["-NoProfile", "-STA", "-Command", script.as_str()],
        )?
        .is_some();
        let bytes = if saved {
            Some(std::fs::read(&temp).map_err(|error| format!("clipboard image: {error}"))?)
        } else {
            None
        };
        let _ = std::fs::remove_file(&temp);
        return Ok(bytes);
    }
    if cfg!(target_os = "macos") {
        let temp = std::env::temp_dir().join(format!("onerig-clip-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&temp);
        let quoted = temp.to_string_lossy().replace('"', "\\\"");
        let script = format!(
            "try\nset png to the clipboard as «class PNGf»\nset f to open for access POSIX file \"{quoted}\" with write permission\nwrite png to f\nclose access f\non error\nreturn \"none\"\nend try"
        );
        let output = capture("osascript", &["-e", script.as_str()])?;
        let saved = output.is_some_and(|stdout| {
            !String::from_utf8_lossy(&stdout)
                .trim()
                .eq_ignore_ascii_case("none")
        });
        let bytes = if saved {
            Some(std::fs::read(&temp).map_err(|error| format!("clipboard image: {error}"))?)
        } else {
            None
        };
        let _ = std::fs::remove_file(&temp);
        return Ok(bytes);
    }
    // Linux: Wayland's wl-paste first, then X11's xclip.
    let mut problems = Vec::new();
    match capture("wl-paste", &["--list-types"]) {
        Ok(Some(types)) if String::from_utf8_lossy(&types).contains("image/png") => {
            if let Some(png) = capture("wl-paste", &["--type", "image/png"])? {
                return Ok(Some(png));
            }
        }
        Ok(_) => {}
        Err(reason) => problems.push(reason),
    }
    match capture("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"]) {
        Ok(Some(targets)) if String::from_utf8_lossy(&targets).contains("image/png") => {
            if let Some(png) = capture(
                "xclip",
                &["-selection", "clipboard", "-t", "image/png", "-o"],
            )? {
                return Ok(Some(png));
            }
        }
        Ok(_) => {}
        Err(reason) => problems.push(reason),
    }
    if problems.len() == 2 {
        Err(problems.join("; "))
    } else {
        Ok(None)
    }
}

/// The clipboard's text, if it holds any: Ctrl+V's fallback when no image
/// is there (most terminals paste text themselves and never ask this).
pub fn text() -> Result<Option<String>, String> {
    if cfg!(windows) {
        let temp = std::env::temp_dir().join(format!("onerig-clip-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&temp);
        let quoted = temp.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $t = [System.Windows.Forms.Clipboard]::GetText(); \
             if ([string]::IsNullOrEmpty($t)) {{ exit 3 }}; \
             [System.IO.File]::WriteAllText('{quoted}', $t, (New-Object System.Text.UTF8Encoding($false))); exit 0"
        );
        let saved = capture(
            "powershell",
            &["-NoProfile", "-STA", "-Command", script.as_str()],
        )?
        .is_some();
        let text = if saved {
            Some(
                std::fs::read_to_string(&temp)
                    .map_err(|error| format!("clipboard text: {error}"))?,
            )
        } else {
            None
        };
        let _ = std::fs::remove_file(&temp);
        return Ok(text.filter(|text| !text.is_empty()));
    }
    if cfg!(target_os = "macos") {
        return Ok(capture("pbpaste", &[])?
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .filter(|text| !text.is_empty()));
    }
    let mut problems = Vec::new();
    for (program, args) in [
        ("wl-paste", &["--no-newline"][..]),
        ("xclip", &["-selection", "clipboard", "-o"][..]),
    ] {
        match capture(program, args) {
            Ok(Some(bytes)) => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                if !text.is_empty() {
                    return Ok(Some(text));
                }
            }
            Ok(None) => {}
            Err(reason) => problems.push(reason),
        }
    }
    if problems.len() == 2 {
        Err(problems.join("; "))
    } else {
        Ok(None)
    }
}

/// Runs a command and returns its stdout: `None` for exit code 3 (the
/// platform scripts' `nothing on the clipboard`) and an error carrying
/// the command's stderr for any other failure. The command never reads
/// stdin.
fn capture(program: &str, args: &[&str]) -> Result<Option<Vec<u8>>, String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    if output.status.code() == Some(3) {
        return Ok(None);
    }
    if output.status.success() {
        return Ok(Some(output.stdout));
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(format!(
        "{program}: {}",
        if stderr.is_empty() {
            format!("exited with {}", output.status)
        } else {
            stderr
        }
    ))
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
