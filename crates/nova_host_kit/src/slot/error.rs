//! Why a slot didn't do what it was asked.

use std::fmt;

use nova_graph::GraphError;
use nova_plugin_host::HostError;

use crate::matrix::MatrixError;

/// Why a slot didn't load a plugin, go back to a build or take a matrix. Whatever it was
/// playing keeps playing.
#[derive(Debug)]
#[non_exhaustive]
pub enum SlotError {
    /// The host's [`LoadGate`](crate::hooks::LoadGate) refused the plugin.
    Refused {
        /// The plugin's name.
        plugin: String,
        /// The gate's reason, for the user.
        reason: String,
    },
    /// The plugin couldn't be loaded. A slot with nothing in it keeps the plugin as a
    /// placeholder, with the state it was given.
    Load {
        /// The plugin's name.
        plugin: String,
        /// Why it couldn't be loaded.
        error: HostError,
    },
    /// The plugin loaded, but couldn't be started in the running graph.
    Start {
        /// The plugin's name.
        plugin: String,
        /// Why it couldn't be started.
        error: StartError,
    },
    /// No earlier build is kept to go back to.
    NoEarlierBuild,
    /// The call needs a plugin, and the slot has none.
    NoPlugin,
    /// The call is for an inactive slot: the host has it running.
    Active,
    /// A matrix that doesn't fit the slot's channels and the plugin's.
    Matrix(MatrixError),
}

impl fmt::Display for SlotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused { plugin, reason } => write!(f, "{plugin} wasn't loaded: {reason}"),
            Self::Load { plugin, error } => write!(f, "couldn't load {plugin}: {error}"),
            Self::Start { plugin, error } => write!(f, "couldn't start {plugin}: {error}"),
            Self::NoEarlierBuild => f.write_str("no earlier build to go back to"),
            Self::NoPlugin => f.write_str("no plugin loaded"),
            Self::Active => f.write_str("the slot is active"),
            Self::Matrix(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SlotError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load { error, .. } => Some(error),
            Self::Start { error, .. } => Some(error),
            Self::Matrix(error) => Some(error),
            Self::Refused { .. } | Self::NoEarlierBuild | Self::NoPlugin | Self::Active => None,
        }
    }
}

impl From<MatrixError> for SlotError {
    fn from(error: MatrixError) -> Self {
        Self::Matrix(error)
    }
}

/// Why a loaded plugin couldn't be started in the slot's graph.
#[derive(Debug)]
#[non_exhaustive]
pub enum StartError {
    /// The plugin refused to activate.
    Activate(HostError),
    /// Its node couldn't be connected.
    Graph(GraphError),
    /// No matrix maps the slot's buses to the plugin's.
    Matrix(MatrixError),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Activate(error) => error.fmt(f),
            Self::Graph(error) => error.fmt(f),
            Self::Matrix(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Activate(error) => Some(error),
            Self::Graph(error) => Some(error),
            Self::Matrix(error) => Some(error),
        }
    }
}

impl From<HostError> for StartError {
    fn from(error: HostError) -> Self {
        Self::Activate(error)
    }
}

impl From<GraphError> for StartError {
    fn from(error: GraphError) -> Self {
        Self::Graph(error)
    }
}

impl From<MatrixError> for StartError {
    fn from(error: MatrixError) -> Self {
        Self::Matrix(error)
    }
}
