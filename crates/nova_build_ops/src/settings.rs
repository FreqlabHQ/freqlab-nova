//! Machine-local settings: the environment, and the project's `.env` for the few keys that
//! are paths on this machine.
//!
//! A project's `.env` is read as data and never applied to the process environment, so a
//! key in it can't redirect a program the tools start (`CARGO`, `RUSTC_WRAPPER`, `PATH`):
//! running a command on someone else's project reads their `.env` too.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{OpsError, Result};

/// The keys read from `.env`. Every other setting comes from the
/// environment only.
pub const DOTENV_KEYS: [&str; 9] = [
    "NOVA_AAX_SDK",
    "AAX_SDK_ROOT",
    "AAX_VALIDATOR_DSH_ARCHIVE",
    "AAX_VALIDATOR_TIMEOUT_SECS",
    "NOVA_CLAP_DIR",
    "NOVA_VST3_DIR",
    "NOVA_AU_DIR",
    "NOVA_AAX_DIR",
    "NOVA_LV2_DIR",
];

/// What `.env` at the project root sets, for [`DOTENV_KEYS`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    dotenv: BTreeMap<String, String>,
    /// `NOVA_` keys the file sets that aren't read from it, for a note to the user.
    ignored: Vec<String>,
}

impl Settings {
    /// Reads `<root>/.env`; no file is no settings.
    ///
    /// # Errors
    ///
    /// `.env` exists but can't be read, or doesn't parse.
    pub fn load(root: &Path) -> Result<Self> {
        let path = root.join(".env");
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(&path)?;
        Self::parse(&content)
            .map_err(|error| OpsError::message(format!("{}: {error}", path.display())))
    }

    fn parse(content: &str) -> std::result::Result<Self, nova_log::dotenv::DotenvError> {
        let mut settings = Self::default();
        for (key, value) in nova_log::dotenv::parse(content)? {
            if DOTENV_KEYS.contains(&key.as_str()) {
                settings.dotenv.insert(key, value);
            } else if key.starts_with("NOVA_") && !settings.ignored.contains(&key) {
                settings.ignored.push(key);
            }
        }
        Ok(settings)
    }

    /// `NOVA_` keys `.env` sets that only the environment can set.
    pub fn ignored_keys(&self) -> &[String] {
        &self.ignored
    }

    /// The value of `key`: the environment's if it is set there, else `.env`'s.
    pub fn get(&self, key: &str) -> Option<OsString> {
        std::env::var_os(key).or_else(|| self.dotenv.get(key).map(OsString::from))
    }

    /// `key` as a path, with a relative one taken from `root` (where `.env` is, and where
    /// CI runs the build). Unset or empty is `None`.
    pub fn path(&self, key: &str, root: &Path) -> Option<PathBuf> {
        let value = self.get(key).filter(|value| !value.is_empty())?;
        let path = PathBuf::from(value);
        Some(if path.is_absolute() {
            path
        } else {
            root.join(path)
        })
    }
}

/// The default macOS deployment target for plugin bundles. Xcode 27 refuses targets below
/// 12.0 at configure time. Must match the default in
/// vendor/clap_wrapper_builder/CMakeLists.txt.
const DEFAULT_MACOS_DEPLOYMENT_TARGET: &str = "12.0";

/// The macOS deployment target, `MACOSX_DEPLOYMENT_TARGET` if set. Every bundle reads it
/// here so they can't disagree on the minimum OS.
pub(crate) fn macos_deployment_target() -> String {
    std::env::var("MACOSX_DEPLOYMENT_TARGET")
        .unwrap_or_else(|_| DEFAULT_MACOS_DEPLOYMENT_TARGET.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_documented_keys_are_read_from_dotenv() {
        let settings = Settings::parse(
            "AAX_SDK_ROOT=sdk\nCARGO=./x.sh\nRUSTC_WRAPPER=./y.sh\nNOVA_WINDOWS_SIGN_COMMAND=z\nRUST_LOG=debug\n",
        )
        .unwrap();
        assert_eq!(
            settings.dotenv,
            BTreeMap::from([("AAX_SDK_ROOT".to_string(), "sdk".to_string())])
        );
        assert_eq!(settings.ignored_keys(), ["NOVA_WINDOWS_SIGN_COMMAND"]);
    }

    #[test]
    fn a_relative_path_is_taken_from_the_root() {
        // A key no environment sets: the test reads `.env`'s value.
        let mut settings = Settings::default();
        settings.dotenv.insert(
            "AAX_VALIDATOR_DSH_ARCHIVE".into(),
            "tools/dsh.tar.gz".into(),
        );
        if std::env::var_os("AAX_VALIDATOR_DSH_ARCHIVE").is_none() {
            assert_eq!(
                settings.path("AAX_VALIDATOR_DSH_ARCHIVE", Path::new("/project")),
                Some(PathBuf::from("/project/tools/dsh.tar.gz"))
            );
        }
        assert_eq!(
            settings.path("NOVA_TEST_UNSET_SETTING_7c1e", Path::new("/project")),
            None
        );
    }

    #[test]
    fn a_line_that_is_not_an_assignment_is_an_error() {
        assert!(Settings::parse("AAX_SDK_ROOT\n").is_err());
    }
}
