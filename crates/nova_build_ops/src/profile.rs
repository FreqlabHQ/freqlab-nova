//! Debug or release: the cargo profile and CMake configuration a build uses.

/// The profile a build uses, which also names its output folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildProfile {
    /// cargo's `dev` profile and CMake's `Debug` configuration.
    Debug,
    /// cargo's `--release` and CMake's `Release` configuration.
    Release,
}

impl BuildProfile {
    /// [`Release`](Self::Release) when `release` is set, else [`Debug`](Self::Debug).
    pub fn from_release(release: bool) -> Self {
        if release { Self::Release } else { Self::Debug }
    }

    pub(crate) fn cargo_flag(self) -> Option<&'static str> {
        match self {
            Self::Debug => None,
            Self::Release => Some("--release"),
        }
    }

    pub(crate) fn cargo_dir(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
        }
    }

    pub(crate) fn artifact_dir(self) -> &'static str {
        self.cargo_dir()
    }

    pub(crate) fn cmake_config(self) -> &'static str {
        match self {
            Self::Debug => "Debug",
            Self::Release => "Release",
        }
    }

    pub(crate) fn cmake_suffix(self) -> &'static str {
        self.cargo_dir()
    }
}
