//! The optional companion of onerig: configuration, the `check` report, the
//! token (design sections 3, 5 and 7), the pure request pieces (sections 4
//! and 5) and the status file and its table (sections 6 and 7).

pub mod admit;
pub mod body;
pub mod check;
pub mod cli;
pub mod config;
pub mod conversation;
pub mod log;
pub mod reply;
pub mod route;
pub mod serve;
pub mod sse;
pub mod state;
pub mod status;
pub mod token;
pub mod upstream;
pub mod verdict;
