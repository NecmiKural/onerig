//! Binding the screen's side of the link: the Unix socket file in
//! `<data home>/onerig/sockets`, its stale-file check, and the loopback TCP
//! fallback where `std` has no Unix sockets.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use sha2::{Digest, Sha256};
#[cfg(not(unix))]
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::UnixListener;

#[cfg(unix)]
use super::refused;
use super::{Endpoint, LinkError, ListenerInner, Transport, VERSION, io_error};

pub(super) fn bind_transport(
    session_dir: &Path,
    data_home: &Path,
    session_id: &str,
    pid: u32,
    token: String,
) -> Result<(ListenerInner, Endpoint), LinkError> {
    #[cfg(unix)]
    {
        let socket_path = socket_path(session_dir, data_home)?;
        clear_stale_socket(&socket_path)?;

        let listener = UnixListener::bind(&socket_path)
            .map_err(|error| io_error(format!("cannot bind {}", socket_path.display()), error))?;
        if let Err(error) =
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
        {
            drop(listener);
            let _ = std::fs::remove_file(&socket_path);
            return Err(io_error(
                format!("cannot make {} private", socket_path.display()),
                error,
            ));
        }

        let endpoint = Endpoint {
            v: VERSION,
            session: session_id.to_string(),
            pid,
            transport: Transport::Unix,
            path: socket_path,
            port: 0,
            token,
        };
        Ok((listener, endpoint))
    }
    #[cfg(not(unix))]
    {
        let _ = session_dir;
        let _ = data_home;
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|error| io_error("cannot bind a loopback port", error))?;
        let port = listener
            .local_addr()
            .map_err(|error| io_error("cannot read the bound loopback port", error))?
            .port();

        let endpoint = Endpoint {
            v: VERSION,
            session: session_id.to_string(),
            pid,
            transport: Transport::Tcp,
            path: PathBuf::new(),
            port,
            token,
        };
        Ok((listener, endpoint))
    }
}

/// The directory that holds the socket files, under the data home: created
/// `0700` (with any missing parent) and refused when a symlink or another
/// user's directory stands there.
#[cfg(unix)]
pub(super) fn private_socket_dir(dir: &Path) -> Result<PathBuf, LinkError> {
    create_dir_0700(dir)?;
    check_own_private_dir(dir)?;
    Ok(dir.to_path_buf())
}

/// Creates the directory and any missing parent (the data home may not exist
/// yet); an existing path is left for [`check_own_private_dir`] to judge.
#[cfg(unix)]
fn create_dir_0700(dir: &Path) -> Result<(), LinkError> {
    match std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
    {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            Err(io_error(format!("cannot create {}", dir.display()), error))
        }
        _ => Ok(()),
    }
}

/// A real directory (not a symlink), owned by this user, closed to group and
/// others; a looser mode on our own directory is tightened to `0700`.
#[cfg(unix)]
fn check_own_private_dir(dir: &Path) -> Result<(), LinkError> {
    let metadata = std::fs::symlink_metadata(dir)
        .map_err(|error| io_error(format!("cannot look at {}", dir.display()), error))?;
    if !metadata.is_dir() {
        return Err(refused(dir, "it is not a directory"));
    }
    // SAFETY: geteuid takes no arguments, cannot fail, and only reads this
    // process's effective user id.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(refused(dir, "it is owned by another user"));
    }
    if metadata.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| io_error(format!("cannot make {} private", dir.display()), error))?;
    }
    Ok(())
}

/// The socket file for a session: a hash of its directory, in
/// `<data home>/onerig/sockets`, not the temporary directory, where the
/// system may delete a socket left idle for days.
#[cfg(unix)]
pub(super) fn socket_path(session_dir: &Path, data_home: &Path) -> Result<PathBuf, LinkError> {
    let digest = Sha256::digest(session_dir.as_os_str().as_encoded_bytes());
    let name = super::hex(&digest[..8]);
    Ok(private_socket_dir(&data_home.join("onerig").join("sockets"))?.join(format!("{name}.sock")))
}

/// Removes a socket file left by a dead listener. Nothing answered on it (the
/// caller checked) and the directory is this user's own `0700` one, so it is
/// this session's own leftover; anything else at the path is refused.
#[cfg(unix)]
pub(super) fn clear_stale_socket(path: &Path) -> Result<(), LinkError> {
    use std::os::unix::fs::FileTypeExt;

    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(path).map_err(|error| {
                io_error(format!("cannot remove the stale {}", path.display()), error)
            })
        }
        Ok(_) => Err(refused(
            path,
            "the path is taken by something that is not a socket",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(
            format!("cannot look at {}", path.display()),
            error,
        )),
    }
}
