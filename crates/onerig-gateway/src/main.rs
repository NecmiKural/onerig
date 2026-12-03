//! The `onerig-gateway` command.

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    ExitCode::from(onerig_gateway::cli::run(
        onerig_gateway::cli::Cli::parse().command,
    ))
}
