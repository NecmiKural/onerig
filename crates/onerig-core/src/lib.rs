//! Core library of onerig: the run state machine, lane policy and harness
//! adapters. It has no terminal or argument-parsing dependencies, so a
//! command-line tool, a terminal UI or a GUI can all be built on it.

pub mod adapter;
pub mod awake;
pub mod budget;
pub mod catalog;
pub mod cleanup;
pub mod config;
pub mod config_history;
pub mod debuglog;
pub mod fake;
pub mod gateway;
pub mod guard;
pub mod halt;
pub mod handover;
pub mod harness;
pub mod history;
pub mod kibitz;
pub mod lead;
pub mod loop_guard;
pub mod mcp;
pub mod memory;
mod nofollow;
pub mod plan;
pub mod policy;
pub mod process;
pub mod project_config;
pub mod projects;
pub mod prompt;
pub mod quota;
pub mod rewind;
pub mod run;
pub mod runner;
pub mod session;
pub mod settings;
pub mod shadow;
pub mod store;
pub mod turn;
pub mod undo;
pub mod worktree;
