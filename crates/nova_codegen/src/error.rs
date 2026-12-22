//! What can stop the bindings from being generated or checked.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::REGISTRY_FILE;

/// The result of generating or checking bindings.
pub type Result<T> = std::result::Result<T, Error>;

/// Why bindings couldn't be generated, or why the checked-in ones don't stand.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// plugin.toml is missing, unreadable or invalid.
    Manifest(nova_manifest::Error),
    /// A file other than plugin.toml couldn't be read.
    Read {
        /// The file or directory.
        path: PathBuf,
        /// The system's reason.
        source: std::io::Error,
    },
    /// A generated file couldn't be written.
    Write {
        /// The file.
        path: PathBuf,
        /// The system's reason.
        source: std::io::Error,
    },
    /// `params.lock` isn't TOML of the registry's shape.
    RegistrySyntax(Box<toml::de::Error>),
    /// `params.lock` and plugin.toml disagree about a parameter's permanent ID. The
    /// message says which parameter and what to do.
    Registry(String),
    /// A factory preset file doesn't parse, or doesn't fit the parameters.
    Preset {
        /// The preset file.
        file: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// plugin.toml is valid, but two of its names become one name in the bindings (or a
    /// table refers to something the bindings can't express).
    Bindings(String),
    /// The checked-in files don't match plugin.toml ([`Mode::Check`](crate::Mode::Check)).
    Stale {
        /// The files that would change.
        files: Vec<PathBuf>,
    },
    /// A build script was run without an environment variable Cargo sets.
    Environment(&'static str),
    /// One or more plugins of a bundle failed, each with its module name.
    Bundle(Vec<(String, Error)>),
}

impl Error {
    pub(crate) fn read(path: &Path, source: std::io::Error) -> Self {
        Self::Read {
            path: path.to_path_buf(),
            source,
        }
    }

    pub(crate) fn preset(file: &Path, reason: impl fmt::Display) -> Self {
        Self::Preset {
            file: file.to_path_buf(),
            reason: reason.to_string(),
        }
    }
}

impl From<nova_manifest::Error> for Error {
    fn from(error: nova_manifest::Error) -> Self {
        Self::Manifest(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest(error) => error.fmt(f),
            Self::Read { path, source } => {
                write!(f, "failed to read {}: {source}", path.display())
            }
            Self::Write { path, source } => {
                write!(f, "failed to write {}: {source}", path.display())
            }
            Self::RegistrySyntax(error) => write!(f, "{REGISTRY_FILE}: {error}"),
            Self::Registry(message) | Self::Bindings(message) => f.write_str(message),
            Self::Preset { file, reason } => write!(f, "{}: {reason}", file.display()),
            Self::Stale { files } => {
                let files: Vec<String> = files
                    .iter()
                    .map(|file| file.display().to_string())
                    .collect();
                write!(
                    f,
                    "generated files are out of date with plugin.toml: {}. Run `nova codegen` (or `nova build`), then commit them.",
                    files.join(", ")
                )
            }
            Self::Environment(variable) => write!(f, "{variable} not set"),
            Self::Bundle(failures) => {
                for (index, (name, error)) in failures.iter().enumerate() {
                    if index > 0 {
                        f.write_str("\n")?;
                    }
                    write!(f, "{name}: {error}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Manifest(error) => Some(error),
            Self::Read { source, .. } | Self::Write { source, .. } => Some(source),
            Self::RegistrySyntax(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}
