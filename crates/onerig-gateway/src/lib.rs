//! The optional companion of onerig: configuration, the `check` report, the
//! token (design sections 3, 5 and 7) and the pure request pieces (sections
//! 4 and 5).

pub mod admit;
pub mod body;
pub mod check;
pub mod cli;
pub mod config;
pub mod conversation;
pub mod reply;
pub mod route;
pub mod serve;
pub mod sse;
pub mod state;
pub mod token;
pub mod upstream;
pub mod verdict;
