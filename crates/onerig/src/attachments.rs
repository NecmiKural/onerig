//! Images attached to a chat message (the TUI half of step 44, owner's ask
//! of 2026-12-15: "resim kopyalandıysa panomda yapıştırabilmem lazım referans
//! olarak").
//!
//! The bytes are the truth: an image's kind is read from its own signature,
//! never from a file name, and only PNG, JPEG, GIF and WebP are taken. A
//! paste is saved with the session's other `.onerig/` state (never committed)
//! and the message names the file, so every harness can open it as a
//! reference with its own file reader.

use std::path::{Path, PathBuf};

/// The largest image onerig takes from the clipboard or a pasted path.
pub const LIMIT: usize = 10 * 1024 * 1024;

/// Where a session keeps the images its messages attach: in the repository's
/// `.onerig/` (never committed).
pub fn dir(repo: &Path, session: &str) -> PathBuf {
    repo.join(".onerig").join("attachments").join(session)
}

/// The message with its attached files named after it, so the agent opens
/// them as a reference (an image-only message still says something).
pub fn message(text: &str, images: &[(String, PathBuf)]) -> String {
    let text = text.trim();
    let mut body = if text.is_empty() {
        "See the attached image(s) for reference.".to_string()
    } else {
        text.to_string()
    };
    body.push_str("\n\nAttached image(s) for reference (open them with your file reader):");
    for (label, path) in images {
        body.push_str(&format!("\n- {label}: {}", path.display()));
    }
    body
}

/// The file extension of an image's own bytes, or `None` for anything else.
pub fn extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// Saves `bytes` into `dir` under a fresh `img-<millis>-<n>.<ext>` name and
/// returns the path; the directory is made when missing. Refuses anything
/// that is not an image onerig knows or that is over `LIMIT` bytes.
pub fn save(dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let ext = extension(bytes).ok_or_else(|| "not a PNG, JPEG, GIF or WebP image".to_string())?;
    if bytes.len() > LIMIT {
        return Err(format!(
            "the image is {} bytes, over the {LIMIT} byte limit",
            bytes.len()
        ));
    }
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let mut step = 1;
    loop {
        let path = dir.join(format!("img-{millis}-{step}.{ext}"));
        if path.exists() {
            step += 1;
            continue;
        }
        std::fs::write(&path, bytes).map_err(|error| format!("{}: {error}", path.display()))?;
        return Ok(path);
    }
}

/// Saves a copy of the image file at `source` into `dir` (a path pasted or
/// dragged into the terminal) and returns the copy's path.
pub fn save_file(dir: &Path, source: &Path) -> Result<PathBuf, String> {
    let bytes = std::fs::read(source).map_err(|error| format!("{}: {error}", source.display()))?;
    save(dir, &bytes)
}

/// A pasted text that names an image file: the whole text is one path (quotes
/// around it allowed), the file exists and its extension is one onerig
/// takes. A terminal reports a file dragged into it as just its path.
pub fn image_from_text(text: &str) -> Option<PathBuf> {
    let trimmed = text.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let path = PathBuf::from(trimmed);
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return None;
    }
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_images_kind_is_read_from_its_bytes_not_its_name() {
        assert_eq!(extension(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(extension(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
        assert_eq!(extension(b"GIF89a...."), Some("gif"));
        assert_eq!(extension(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(extension(b"hello world"), None);
        assert_eq!(extension(b""), None);
    }

    #[test]
    fn a_pasted_image_is_saved_under_a_fresh_name_and_a_non_image_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let png = b"\x89PNG\r\n\x1a\nfake";

        let first = save(dir.path(), png).unwrap();
        let second = save(dir.path(), png).unwrap();

        assert_eq!(first.extension().unwrap(), "png");
        assert_ne!(first, second, "two pastes never share a file");
        assert_eq!(std::fs::read(&first).unwrap(), png);
        assert_eq!(
            save(dir.path(), b"not an image"),
            Err("not a PNG, JPEG, GIF or WebP image".to_string())
        );
    }

    #[test]
    fn a_pasted_path_attaches_only_an_existing_image_file() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("shot.png");
        std::fs::write(&image, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let text_file = dir.path().join("notes.txt");
        std::fs::write(&text_file, b"plain").unwrap();

        assert_eq!(
            image_from_text(&format!("\"{}\"", image.display())),
            Some(image.clone()),
            "a dragged file's quoted path"
        );
        assert_eq!(
            image_from_text(&format!(" {}", image.display())),
            Some(image.clone())
        );
        assert_eq!(image_from_text(&text_file.display().to_string()), None);
        assert_eq!(
            image_from_text(&dir.path().join("missing.png").display().to_string()),
            None
        );
        assert_eq!(image_from_text("two\nlines.png"), None);

        let copy = save_file(dir.path(), &dir.path().join("shot.png")).unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), std::fs::read(&image).unwrap());
    }
}
