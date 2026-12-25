//! The environment a helper starts in: the host's, cleaned by the entries in
//! `quirks::helper_environment`.

use std::ffi::{OsStr, OsString};

pub use crate::quirks::helper_environment::HelperWindowSystem;
use crate::quirks::helper_environment::{self, Variables};

/// A helper's environment variables.
#[derive(Debug, Clone)]
pub struct HelperEnvironment {
    variables: Variables,
}

impl HelperEnvironment {
    /// The host's environment, cleaned for a GTK helper whose window lives in
    /// `window_system`. What changed is logged.
    pub fn from_host(window_system: HelperWindowSystem) -> Self {
        let mut variables: Variables = std::env::vars_os().collect();
        helper_environment::clean(&mut variables, window_system);
        Self { variables }
    }

    /// Sets (or replaces) one variable.
    pub fn set(&mut self, key: impl Into<OsString>, value: impl Into<OsString>) {
        helper_environment::set(&mut self.variables, key, value);
    }

    pub(super) fn variables(&self) -> impl Iterator<Item = (&OsStr, &OsStr)> {
        self.variables
            .iter()
            .map(|(key, value)| (key.as_os_str(), value.as_os_str()))
    }
}
