//! The command line of `onerig-gateway`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::{check, serve, status};

/// Optional companion of onerig: a gateway on this computer that moves one
/// lane's requests between API keys.
#[derive(Parser)]
#[command(name = "onerig-gateway", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the gateway until Ctrl-C.
    Serve {
        /// Configuration file; default $XDG_CONFIG_HOME/onerig/gateway.toml.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Read and check gateway.toml, then print the lanes to paste into
    /// onerig's configuration.
    Check {
        /// Configuration file; default $XDG_CONFIG_HOME/onerig/gateway.toml.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print the state of the running gateway as a table.
    Status,
}

/// Runs one subcommand and gives its exit code.
pub fn run(command: Command) -> u8 {
    match command {
        Command::Serve { config } => serve::command(config),
        Command::Check { config } => check::command(config),
        Command::Status => status::command(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_valid_check_returns_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.toml");
        std::fs::write(
            &path,
            r#"[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"

[groups.g]
api = "messages"
members = [{ upstream = "a", model = "m" }]
"#,
        )
        .unwrap();

        assert_eq!(run(Command::Check { config: Some(path) }), 0);
    }
}
