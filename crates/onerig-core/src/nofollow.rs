//! Opening, reading and removing files a worker can write: a link, a directory,
//! a FIFO or a huge file left at one of onerig's paths must never be followed,
//! waited on or trusted.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

/// Opens `path` through `options` and refuses anything but a regular file. On
/// Unix the open itself does not follow a link or wait on a FIFO; elsewhere a
/// link or special file is refused before the open.
pub(crate) fn open_regular(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.is_file() => return Err(not_regular()),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

/// The whole content of `path`, or an error when it is not a regular file or is
/// longer than `limit` bytes; a worker's file cannot make onerig read on.
pub(crate) fn read_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    let file = open_regular(path, &mut options)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large(limit));
    }
    Ok(bytes)
}

/// Removes a directory, a file or a symbolic link without following a link;
/// NotFound is fine, so a clear can run twice.
pub(crate) fn remove_any(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Replaces whatever is at `path` with `bytes`: a link or a directory there is
/// removed, never followed, so a worker cannot make onerig write outside.
pub(crate) fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    remove_any(path)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = open_regular(path, &mut options)?;
    file.write_all(bytes)
}

fn not_regular() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")
}

fn too_large(limit: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("larger than {limit} bytes"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn read_options() -> OpenOptions {
        let mut options = OpenOptions::new();
        options.read(true);
        options
    }

    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a valid C string and the call only creates a FIFO.
        let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
        assert_eq!(made, 0, "mkfifo: {}", io::Error::last_os_error());
    }

    #[cfg(unix)]
    #[test]
    fn replace_file_leaves_the_target_of_a_symbolic_link_alone() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("outside.md");
        std::fs::write(&target, "outside\n").unwrap();
        let path = dir.path().join("handover.md");
        symlink(&target, &path).unwrap();

        replace_file(&path, b"new\n").unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert!(metadata.is_file() && !metadata.file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    }

    #[test]
    fn replace_file_replaces_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handover.md");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("old.txt"), "old\n").unwrap();

        replace_file(&path, b"new\n").unwrap();

        assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_refuses_a_symbolic_link() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.md");
        std::fs::write(&target, "x\n").unwrap();
        let link = dir.path().join("link.md");
        symlink(&target, &link).unwrap();

        assert!(open_regular(&link, &mut read_options()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_refuses_a_fifo_without_waiting_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        make_fifo(&fifo);

        assert!(open_regular(&fifo, &mut read_options()).is_err());
    }

    #[test]
    fn read_regular_refuses_a_file_one_byte_over_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let file = File::create(&path).unwrap();
        file.set_len(17).unwrap();
        drop(file);

        let error = read_regular(&path, 16).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error.to_string().contains("larger than 16 bytes"),
            "{error}"
        );
    }

    #[test]
    fn read_regular_allows_a_file_exactly_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let file = File::create(&path).unwrap();
        file.set_len(16).unwrap();
        drop(file);

        assert_eq!(read_regular(&path, 16).unwrap().len(), 16);
    }
}
