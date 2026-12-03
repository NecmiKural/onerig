//! The token shared with onerig (design section 5).

use std::io::Write;
use std::path::Path;

/// Returns the token in `<data home>/onerig/gateway/token`, making it on the
/// first call.
pub fn ensure_token(data_home: &Path) -> std::io::Result<String> {
    let folder = onerig_core::gateway::dir(data_home);
    create_private_folder(&folder)?;
    let path = onerig_core::gateway::token_path(data_home);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let token = text.trim();
            if token.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "the gateway token file {} is empty; delete it to make a new one",
                        path.display()
                    ),
                ));
            }
            Ok(token.to_string())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut bytes = [0u8; 32];
            if let Err(error) = getrandom::fill(&mut bytes) {
                return Err(std::io::Error::other(error.to_string()));
            }
            let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&path)?;
            file.write_all(token.as_bytes())?;
            Ok(token)
        }
        Err(error) => Err(error),
    }
}

fn create_private_folder(folder: &Path) -> std::io::Result<()> {
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_hex64(token: &str) -> bool {
        token.len() == 64
            && token
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }

    #[test]
    fn a_first_call_makes_a_64_hex_token_and_a_second_returns_it() {
        let home = tempfile::tempdir().unwrap();

        let first = ensure_token(home.path()).unwrap();
        let second = ensure_token(home.path()).unwrap();

        assert!(is_hex64(&first), "{first}");
        assert_eq!(first, second);
    }

    #[test]
    fn an_empty_token_file_says_to_delete_it() {
        let home = tempfile::tempdir().unwrap();
        let path = onerig_core::gateway::token_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "  \n").unwrap();

        let error = ensure_token(home.path()).unwrap_err();

        assert!(error.to_string().contains("delete"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn the_token_is_0600_and_its_folder_0700() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        ensure_token(home.path()).unwrap();

        let token = onerig_core::gateway::token_path(home.path());
        let folder = Path::new(&token).parent().unwrap();
        assert_eq!(
            std::fs::metadata(&token).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(folder).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}
