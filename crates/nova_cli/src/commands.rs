//! What each `nova` command does, one module per command; `main.rs` parses the command
//! line and prints what these return.

pub(crate) mod bindings;
pub(crate) mod bundle;
pub(crate) mod check;
pub(crate) mod dev;
pub(crate) mod new;
pub(crate) mod packages;
pub(crate) mod record;
pub(crate) mod render;
pub(crate) mod web;
