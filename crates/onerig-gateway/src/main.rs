//! The `onerig-gateway` command: checks `gateway.toml` for now; `serve` and
//! `status` come in later slices.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use onerig_gateway::check;

/// Optional companion of onerig: a gateway on this computer that moves one
/// lane's requests between API keys.
#[derive(Parser)]
#[command(name = "onerig-gateway", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read and check gateway.toml, then print the lanes to paste into
    /// onerig's configuration.
    Check {
        /// Configuration file; default $XDG_CONFIG_HOME/onerig/gateway.toml.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Check { config } => ExitCode::from(check::command(config)),
    }
}
