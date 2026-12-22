//! CLAP's threading rules for the callbacks a plugin makes into its host, checked in debug
//! builds.
//!
//! Every host callback that isn't `[thread-safe]` names the threads it belongs to. A
//! plugin that breaks the rule usually gets away with it in one host and crashes another,
//! so a debug build counts each violation per instance and callback (atomics only: the
//! audio thread may be the one breaking the rule) and [`ClapInstance::poll`] logs new ones
//! on the main thread. The host's own calls into the plugin are checked with
//! `debug_assert!`s where they're made (main-thread calls in `ClapInstance`, audio-thread
//! calls in `ClapProcessor`). Release builds compile the checks out.
//!
//! [`ClapInstance::poll`]: crate::ClapInstance::poll

use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};

use clap_sys::host::clap_host;

use crate::host::{HostShared, IN_AUDIO, shared};

/// Which thread a CLAP call belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThreadRule {
    /// `[main-thread]`: the thread that created the instance, outside `process`.
    Main,
    /// `[audio-thread]`: inside the plugin's `process` call.
    Audio,
    /// `[thread-safe, !audio-thread]`.
    NotAudio,
    /// `[main-thread & being-activated]`: on the main thread, during `activate`.
    MainWhileActivating,
}

impl ThreadRule {
    fn describe(self) -> &'static str {
        match self {
            Self::Main => "the main thread",
            Self::Audio => "the audio thread",
            Self::NotAudio => "a thread other than the audio thread",
            Self::MainWhileActivating => "the main thread during activate",
        }
    }
}

impl std::fmt::Display for ThreadRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.describe())
    }
}

/// A callback a plugin made from the wrong thread, and how often
/// ([`ClapInstance::thread_violations`](crate::ClapInstance::thread_violations)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadViolation {
    /// The host function, as CLAP names it (`"latency.changed"`).
    pub call: &'static str,
    /// The thread rule the callback broke.
    pub rule: ThreadRule,
    /// How many times it was called from the wrong thread.
    pub count: u32,
}

/// The host callbacks with a thread rule, one counter each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Callback {
    LatencyChanged,
    TailChanged,
    ParamsRescan,
    ParamsClear,
    ParamsRequestFlush,
    StateMarkDirty,
    AudioPortsFlagSupported,
    AudioPortsRescan,
    NotePortsDialects,
    NotePortsRescan,
    TimerRegister,
    TimerUnregister,
    FdRegister,
    FdModify,
    FdUnregister,
    PortsConfigRescan,
    SurroundChanged,
    AmbisonicChanged,
    PresetError,
    PresetLoaded,
    RemoteControlsChanged,
    RemoteControlsSuggest,
    NoteNamesChanged,
    VoiceInfoChanged,
    TrackInfoGet,
    TransportControl,
    ContextMenuPopulate,
    ContextMenuPerform,
    ContextMenuCanPopup,
    ContextMenuPopup,
    ThreadPoolExec,
    EventRegistryQuery,
}

pub(crate) const CALLBACKS: usize = Callback::EventRegistryQuery as usize + 1;

impl Callback {
    const ALL: [Self; CALLBACKS] = [
        Self::LatencyChanged,
        Self::TailChanged,
        Self::ParamsRescan,
        Self::ParamsClear,
        Self::ParamsRequestFlush,
        Self::StateMarkDirty,
        Self::AudioPortsFlagSupported,
        Self::AudioPortsRescan,
        Self::NotePortsDialects,
        Self::NotePortsRescan,
        Self::TimerRegister,
        Self::TimerUnregister,
        Self::FdRegister,
        Self::FdModify,
        Self::FdUnregister,
        Self::PortsConfigRescan,
        Self::SurroundChanged,
        Self::AmbisonicChanged,
        Self::PresetError,
        Self::PresetLoaded,
        Self::RemoteControlsChanged,
        Self::RemoteControlsSuggest,
        Self::NoteNamesChanged,
        Self::VoiceInfoChanged,
        Self::TrackInfoGet,
        Self::TransportControl,
        Self::ContextMenuPopulate,
        Self::ContextMenuPerform,
        Self::ContextMenuCanPopup,
        Self::ContextMenuPopup,
        Self::ThreadPoolExec,
        Self::EventRegistryQuery,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::LatencyChanged => "latency.changed",
            Self::TailChanged => "tail.changed",
            Self::ParamsRescan => "params.rescan",
            Self::ParamsClear => "params.clear",
            Self::ParamsRequestFlush => "params.request_flush",
            Self::StateMarkDirty => "state.mark_dirty",
            Self::AudioPortsFlagSupported => "audio_ports.is_rescan_flag_supported",
            Self::AudioPortsRescan => "audio_ports.rescan",
            Self::NotePortsDialects => "note_ports.supported_dialects",
            Self::NotePortsRescan => "note_ports.rescan",
            Self::TimerRegister => "timer_support.register_timer",
            Self::TimerUnregister => "timer_support.unregister_timer",
            Self::FdRegister => "posix_fd_support.register_fd",
            Self::FdModify => "posix_fd_support.modify_fd",
            Self::FdUnregister => "posix_fd_support.unregister_fd",
            Self::PortsConfigRescan => "audio_ports_config.rescan",
            Self::SurroundChanged => "surround.changed",
            Self::AmbisonicChanged => "ambisonic.changed",
            Self::PresetError => "preset_load.on_error",
            Self::PresetLoaded => "preset_load.loaded",
            Self::RemoteControlsChanged => "remote_controls.changed",
            Self::RemoteControlsSuggest => "remote_controls.suggest_page",
            Self::NoteNamesChanged => "note_name.changed",
            Self::VoiceInfoChanged => "voice_info.changed",
            Self::TrackInfoGet => "track_info.get",
            Self::TransportControl => "transport_control",
            Self::ContextMenuPopulate => "context_menu.populate",
            Self::ContextMenuPerform => "context_menu.perform",
            Self::ContextMenuCanPopup => "context_menu.can_popup",
            Self::ContextMenuPopup => "context_menu.popup",
            Self::ThreadPoolExec => "thread_pool.request_exec",
            Self::EventRegistryQuery => "event_registry.query",
        }
    }

    /// The rule from the CLAP 1.2 headers.
    pub(crate) fn rule(self) -> ThreadRule {
        match self {
            Self::LatencyChanged => ThreadRule::MainWhileActivating,
            Self::TailChanged | Self::ThreadPoolExec => ThreadRule::Audio,
            Self::ParamsRequestFlush => ThreadRule::NotAudio,
            _ => ThreadRule::Main,
        }
    }
}

/// The thread a plugin's instance was made on: its main thread, for the formats whose
/// host state doesn't already record it.
#[cfg(any(feature = "vst3", target_os = "macos"))]
pub(crate) struct MainThread(std::thread::ThreadId);

#[cfg(any(feature = "vst3", target_os = "macos"))]
impl MainThread {
    pub(crate) fn here() -> Self {
        Self(std::thread::current().id())
    }

    pub(crate) fn is_current(&self) -> bool {
        std::thread::current().id() == self.0
    }
}

thread_local! {
    /// Set while the host is inside the plugin's `activate` on this thread.
    pub(crate) static ACTIVATING: Cell<bool> = const { Cell::new(false) };
}

/// Per-instance violation counters, written by any thread, read on the main thread.
pub(crate) struct Violations {
    counts: [AtomicU32; CALLBACKS],
    /// What `poll` has logged already (main thread only).
    logged: [AtomicU32; CALLBACKS],
}

impl Violations {
    pub(crate) fn new() -> Self {
        Self {
            counts: std::array::from_fn(|_| AtomicU32::new(0)),
            logged: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    fn record(&self, call: Callback) {
        self.counts[call as usize].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn list(&self) -> Vec<ThreadViolation> {
        Callback::ALL
            .iter()
            .filter_map(|&call| {
                let count = self.counts[call as usize].load(Ordering::Relaxed);
                (count > 0).then_some(ThreadViolation {
                    call: call.name(),
                    rule: call.rule(),
                    count,
                })
            })
            .collect()
    }

    /// Logs the violations counted since the last call, naming the plugin.
    pub(crate) fn log_new(&self, plugin: &str) {
        for call in Callback::ALL {
            let count = self.counts[call as usize].load(Ordering::Relaxed);
            let logged = self.logged[call as usize].swap(count, Ordering::Relaxed);
            if count > logged {
                log::warn!(
                    target: "nova_plugin_host::threads",
                    "{plugin} called {} off {} ({} time{})",
                    call.name(),
                    call.rule(),
                    count - logged,
                    if count - logged == 1 { "" } else { "s" }
                );
            }
        }
    }
}

/// Whether the calling thread obeys `rule` for this instance.
pub(crate) fn obeys(shared: &HostShared, rule: ThreadRule) -> bool {
    let audio = IN_AUDIO.with(Cell::get);
    match rule {
        ThreadRule::Main => shared.is_main_thread() && !audio,
        ThreadRule::Audio => audio,
        ThreadRule::NotAudio => !audio,
        ThreadRule::MainWhileActivating => {
            shared.is_main_thread() && !audio && ACTIVATING.with(Cell::get)
        }
    }
}

/// Counts a violation if the plugin made `call` from a thread its rule doesn't allow
/// (debug builds only). Allocation-free: it may run on the audio thread.
#[inline]
pub(crate) fn check(host: *const clap_host, call: Callback) {
    if cfg!(debug_assertions)
        && let Some(shared) = shared(host)
        && !obeys(shared, call.rule())
    {
        shared.violations.record(call);
    }
}

/// Marks this thread as inside `activate` while it lives.
pub(crate) struct Activating(bool);

impl Activating {
    pub(crate) fn enter() -> Self {
        Self(ACTIVATING.with(|flag| flag.replace(true)))
    }
}

impl Drop for Activating {
    fn drop(&mut self) {
        let previous = self.0;
        ACTIVATING.with(|flag| flag.set(previous));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_callback_has_its_own_counter_and_name() {
        for (index, call) in Callback::ALL.iter().enumerate() {
            assert_eq!(*call as usize, index);
        }
        let mut names: Vec<_> = Callback::ALL.iter().map(|call| call.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), CALLBACKS);
    }

    #[test]
    fn rules_follow_the_calling_thread() {
        let shared = HostShared::new();
        assert!(obeys(&shared, ThreadRule::Main));
        assert!(!obeys(&shared, ThreadRule::Audio));
        assert!(!obeys(&shared, ThreadRule::MainWhileActivating));
        {
            let _activating = Activating::enter();
            assert!(obeys(&shared, ThreadRule::MainWhileActivating));
        }
        IN_AUDIO.with(|flag| flag.set(true));
        assert!(
            !obeys(&shared, ThreadRule::Main),
            "main thread, inside process"
        );
        assert!(obeys(&shared, ThreadRule::Audio));
        assert!(!obeys(&shared, ThreadRule::NotAudio));
        IN_AUDIO.with(|flag| flag.set(false));
        let address = &shared as *const HostShared as usize;
        let elsewhere = std::thread::spawn(move || {
            // SAFETY: `shared` outlives the joined thread.
            let shared = unsafe { &*(address as *const HostShared) };
            (
                obeys(shared, ThreadRule::Main),
                obeys(shared, ThreadRule::NotAudio),
            )
        })
        .join()
        .unwrap();
        assert_eq!(elsewhere, (false, true));
    }
}
