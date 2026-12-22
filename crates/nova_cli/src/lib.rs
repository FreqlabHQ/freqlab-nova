//! The `nova` command and the build tasks it shares with `cargo xtask`.

#![forbid(unsafe_code)]
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool: the terminal is its output"
)]

pub mod diagnostics;
pub mod doctor;
pub mod errors;
pub mod export;
pub mod inspect;
pub mod new;
pub mod process;
pub mod project;
pub mod render;
pub mod tasks;
pub mod web;
