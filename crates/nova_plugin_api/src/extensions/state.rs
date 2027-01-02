use crate::{PluginResult, State};

/// The result of writing one prepared state payload to the host stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateSaveOutcome {
    /// The complete payload was accepted by the host stream.
    Written,
    /// The host stream rejected the payload or accepted only a prefix.
    StreamWriteFailed,
}

/// A per-save completion object called exactly once after the backend tried to write the
/// state to the host.
///
/// Each object belongs to one `save_state` call: don't share a "last saved" slot when
/// concurrent saves need their own completion state. It runs on the ABI caller's thread, so
/// schedule expensive work or thread-affine notifications elsewhere.
pub trait StateSaveCompletion: Send {
    /// `[non-realtime]`
    fn complete(self: Box<Self>, outcome: StateSaveOutcome);
}

/// A state payload and its optional per-save completion object.
///
/// Preparing one doesn't mean the host stored it: code that needs to know attaches a
/// completion and waits for `StateSaveOutcome::Written`.
pub struct PreparedStateSave {
    /// The bytes the backend writes to the host's stream.
    pub state: State,
    /// Told whether the host took the payload; `None` when nobody needs to know.
    pub completion: Option<Box<dyn StateSaveCompletion>>,
}

impl std::fmt::Debug for PreparedStateSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedStateSave")
            .field("bytes", &self.state.bytes.len())
            .field("completion", &self.completion.is_some())
            .finish()
    }
}

impl PreparedStateSave {
    /// A payload without a completion.
    pub fn new(state: State) -> Self {
        Self {
            state,
            completion: None,
        }
    }

    /// A payload whose `completion` hears the outcome of the write.
    pub fn with_completion(state: State, completion: Box<dyn StateSaveCompletion>) -> Self {
        Self {
            state,
            completion: Some(completion),
        }
    }
}

/// What a host said about a state it hands over (CLAP state-context, VST3
/// `IStreamAttributes`). Every field is optional: most hosts say nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateContext {
    /// Whether the state is a project's or a preset's.
    pub kind: Option<StateKind>,
    /// The preset's name, when the host loads one from a file (VST3 `kName`).
    pub preset_name: Option<String>,
    /// The preset file's path (VST3 `kFilePathStringType`).
    pub preset_path: Option<std::path::PathBuf>,
}

/// Where a state comes from (CLAP state-context, VST3 `kStateType`). CLAP's duplicated
/// instance arrives as [`Project`](Self::Project): it takes everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateKind {
    /// The host's project or session.
    Project,
    /// The host's default for new instances.
    Default,
    /// A preset file the user picked in the host.
    Preset,
}

/// Saving and restoring the plugin's state. The bytes are the same in every format (CLAP
/// `state`, the VST3 component and controller streams, the AU `ClassInfo` dictionary), so a
/// session moves between formats and between a wrapper build and a native one.
pub trait PluginStateExtension: Send + Sync + 'static {
    /// The plugin's state as bytes, with an optional completion that hears whether the
    /// host took them.
    /// `[non-realtime & thread-safe]`
    ///
    /// # Errors
    ///
    /// When the state can't be serialised. The backend logs it and fails the host's save
    /// (CLAP `state.save` returns false); nothing is written.
    fn save_state(&self) -> PluginResult<PreparedStateSave>;

    /// AU hosts restore before `Initialize`. `[non-realtime]`
    ///
    /// Hosts may call this while the audio thread is processing an active instance, so
    /// implementations must not assume that `process` is paused during restore.
    ///
    /// # Errors
    ///
    /// When the bytes aren't a state this plugin can read (corrupt, or from a version it
    /// can't migrate); the plugin should then keep the state it had. The backend logs it,
    /// fails the host's load and doesn't tell the host the parameter values changed.
    fn restore_state(&self, state: State) -> PluginResult<()>;

    /// [`restore_state`](Self::restore_state) with what the host said about the state:
    /// a preset it loads from a file may be restored as one (the plugin's bypass and editor
    /// stay) and its name shown. `[non-realtime]`
    ///
    /// # Errors
    ///
    /// As [`restore_state`](Self::restore_state).
    fn restore_state_in_context(&self, state: State, _context: &StateContext) -> PluginResult<()> {
        self.restore_state(state)
    }
}
