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
        let key = key.into();
        self.variables.retain(|(existing, _)| *existing != key);
        self.variables.push((key, value.into()));
    }

    /// The value of variable `key`, if set.
    pub fn get(&self, key: &str) -> Option<&OsStr> {
        self.variables
            .iter()
            .find(|(existing, _)| existing == OsStr::new(key))
            .map(|(_, value)| value.as_os_str())
    }

    pub(super) fn variables(&self) -> impl Iterator<Item = (&OsStr, &OsStr)> {
        self.variables
            .iter()
            .map(|(key, value)| (key.as_os_str(), value.as_os_str()))
    }
}
