//! How a remote plugin's helper process is run, and what happens when it dies.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use crate::HostError;

/// What happens when the plugin's process dies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OnCrash {
    /// Start a new process with the last state, up to this many times in the plugin's
    /// life.
    Restart {
        /// Restarts allowed over the plugin's life; past them it stays silent.
        max_restarts: u32,
    },
    /// Stay silent; every call returns [`HostError::Crashed`].
    Silence,
}

/// How a remote plugin's process is run.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RemoteOptions {
    /// The helper program (it must call [`helper_main`](crate::helper_main)).
    pub program: PathBuf,
    /// Arguments placed before [`REMOTE_ARG`](super::REMOTE_ARG).
    pub args: Vec<OsString>,
    /// Environment variables set for the helper.
    pub envs: Vec<(OsString, OsString)>,
    /// What to do when the helper dies or hangs ([`OnCrash::Restart`] up to 3 times by
    /// default).
    pub on_crash: OnCrash,
    /// How long loading may take. 30 s by default, the limit a scan gives a plugin too: a
    /// first load may read a sample library or check a licence.
    pub load_timeout: Duration,
    /// How long any other main-thread request may take before the process is stopped, and
    /// how long the process may leave a request unread. 10 s by default: generous for one
    /// request (a large state, an editor opening), because stopping a helper that was
    /// only slow costs the user the plugin; the application's main thread waits this
    /// long at worst.
    pub call_timeout: Duration,
    /// How long one block may take before the process counts as hung and is stopped. 2 s
    /// by default: a late block is a dropout, which `deadline` covers, so this only has
    /// to tell a hang from a slow block, and no block lasts 2 s. An offline render waits
    /// this long for each block.
    pub hang_timeout: Duration,
    /// How long the audio thread waits for a block, as a fraction of the block's duration
    /// (offline rendering waits up to `hang_timeout`). Loading refuses a value that isn't
    /// a positive number.
    pub deadline: f64,
    /// A block's time shared with the other out-of-process plugins of the same graph: the
    /// audio thread waits no longer than what is left of it (see [`BlockBudget`]).
    ///
    /// [`BlockBudget`]: super::BlockBudget
    pub budget: Option<std::sync::Arc<super::BlockBudget>>,
}

impl RemoteOptions {
    /// Options for running `program`, with the defaults each field documents.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            envs: Vec::new(),
            on_crash: OnCrash::Restart { max_restarts: 3 },
            load_timeout: Duration::from_secs(30),
            call_timeout: Duration::from_secs(10),
            hang_timeout: Duration::from_secs(2),
            deadline: 1.0,
            budget: None,
        }
    }

    /// Re-runs the current executable as the helper.
    ///
    /// # Errors
    ///
    /// The I/O error of [`std::env::current_exe`] when the executable's path can't be
    /// found.
    pub fn current_exe() -> std::io::Result<Self> {
        Ok(Self::new(std::env::current_exe()?))
    }

    /// Refuses options the audio thread couldn't use: it turns `deadline` into a wait.
    pub(super) fn check(&self) -> Result<(), HostError> {
        if self.deadline.is_finite() && self.deadline > 0.0 {
            Ok(())
        } else {
            Err(HostError::InvalidArgument(format!(
                "a block deadline of {} block lengths",
                self.deadline
            )))
        }
    }
}
