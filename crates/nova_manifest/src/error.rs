//! What can go wrong reading a manifest.

use std::fmt;
use std::path::{Path, PathBuf};

/// The result of reading or checking a manifest.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a manifest couldn't be read or isn't valid.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// No `plugin.toml` where a plugin crate keeps it.
    Missing {
        /// Where it was looked for.
        path: PathBuf,
    },
    /// A file exists but couldn't be read.
    Read {
        /// The file.
        path: PathBuf,
        /// The system's reason.
        source: std::io::Error,
    },
    /// The text isn't TOML, or holds a key or a type the schema doesn't have.
    Parse {
        /// The file, when the text came from one.
        file: Option<PathBuf>,
        /// The parser's message, with the line and column.
        source: Box<toml::de::Error>,
    },
    /// The file parses, but a value in it isn't allowed.
    Invalid {
        /// The file, when the text came from one.
        file: Option<PathBuf>,
        /// Where the value is, in plugin.toml's own words: `plugin.name`, `ids.au_subtype`,
        /// `[audio] layouts`, `param "cutoff"`.
        key: String,
        /// What is wrong with it and, where it helps, what to write instead.
        reason: String,
    },
}

/// An [`Error::Invalid`] not yet tied to a file.
pub(crate) fn invalid(key: impl fmt::Display, reason: impl fmt::Display) -> Error {
    Error::Invalid {
        file: None,
        key: key.to_string(),
        reason: reason.to_string(),
    }
}

impl Error {
    /// The plugin.toml key an [`Error::Invalid`] is about.
    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Invalid { key, .. } => Some(key),
            _ => None,
        }
    }

    /// The file the error is about, when known.
    pub fn file(&self) -> Option<&Path> {
        match self {
            Self::Missing { path } | Self::Read { path, .. } => Some(path),
            Self::Parse { file, .. } | Self::Invalid { file, .. } => file.as_deref(),
        }
    }

    /// Names the file an error came from, unless it already names one (a bundle's error
    /// keeps the member file it was found in).
    pub(crate) fn in_file(mut self, path: &Path) -> Self {
        if let Self::Parse { file, .. } | Self::Invalid { file, .. } = &mut self {
            file.get_or_insert_with(|| path.to_path_buf());
        }
        self
    }

    pub(crate) fn read(path: &Path, source: std::io::Error) -> Self {
        Self::Read {
            path: path.to_path_buf(),
            source,
        }
    }

    pub(crate) fn parse(source: toml::de::Error) -> Self {
        Self::Parse {
            file: None,
            source: Box::new(source),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => write!(
                f,
                "plugin manifest must exist at {}, but no manifest was found there",
                path.display()
            ),
            Self::Read { path, source } => {
                write!(f, "failed to read {}: {source}", path.display())
            }
            Self::Parse { file, source } => match file {
                Some(file) => write!(f, "{}: {source}", file.display()),
                None => write!(f, "{}: {source}", crate::NOVA_MANIFEST_FILE),
            },
            Self::Invalid { file, key, reason } => {
                if let Some(file) = file {
                    write!(f, "{}: ", file.display())?;
                }
                write!(f, "{key}: {reason}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source.as_ref()),
            Self::Missing { .. } | Self::Invalid { .. } => None,
        }
    }
}
