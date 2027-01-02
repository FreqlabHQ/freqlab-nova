//! The host as the plugin sees it: the services it offers, and what it has told the
//! plugin about itself (track, automation mode, render mode, modulation, workgroup).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

#[cfg(any(feature = "editor", feature = "native-editor"))]
use nova_plugin_api::ProcessorFault;
use nova_plugin_api::{
    AudioWorkgroup, HostAudioPorts, HostGui, HostLifecycle, HostNotePorts, HostParams, HostState,
    ParamIndication, TrackInfo,
};
use parking_lot::Mutex;
use try_lock::TryLock;

/// Transport requests from the DSP waiting for the main thread: a request is a rare,
/// deliberate act (play, stop, locate), never one per block.
const TRANSPORT_REQUEST_CAPACITY: usize = 32;

/// The host's services, as the format backend hands them over at instance creation.
pub(crate) struct HostHandles {
    pub(crate) params: Arc<dyn HostParams>,
    pub(crate) state: Arc<dyn HostState>,
    pub(crate) lifecycle: Arc<dyn HostLifecycle>,
    /// Context menus, track info, transport requests.
    pub(crate) gui: Option<Arc<dyn HostGui>>,
    /// For the rescan after a plugin-chosen bus set.
    pub(crate) audio_ports: Option<Arc<dyn HostAudioPorts>>,
    /// For note names that follow the plugin's state (`Dsp::note_names`).
    pub(crate) note_ports: Option<Arc<dyn HostNotePorts>>,
    /// The backend's record of a processor panic, for the editor.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fault: Arc<ProcessorFault>,
}

pub(crate) struct HostServices {
    /// Tell it through [`mark_dirty`](Self::mark_dirty), which holds back runs of marks.
    pub(crate) state: Arc<dyn HostState>,
    dirty: super::dirty::DirtyMarks,
    pub(crate) lifecycle: Arc<dyn HostLifecycle>,
    pub(crate) gui: Option<Arc<dyn HostGui>>,
    pub(crate) audio_ports: Option<Arc<dyn HostAudioPorts>>,
    pub(crate) note_ports: Option<Arc<dyn HostNotePorts>>,
    /// Whether the processor panicked and the backend outputs silence until it is
    /// rebuilt, as the backend's fault latch records it: for the editor's banner.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fault: Arc<ProcessorFault>,
    pub(crate) restart_requested: AtomicBool,
    /// The host's track (name, colour), refreshed when the host says it changed.
    pub(crate) track: Mutex<Option<TrackInfo>>,
    pub(crate) track_generation: AtomicU32,
    /// Controller mappings and automation states the host reported (CLAP
    /// param-indication), by parameter index.
    pub(crate) indications: Mutex<BTreeMap<usize, ParamIndication>>,
    pub(crate) indication_generation: AtomicU32,
    /// The host's automation mode (VST3 `IAutomationState`): bit 0 read, bit 1 write.
    pub(crate) automation: AtomicU8,
    /// The mode the parameters' automation states in `indications` add up to, in the
    /// same bits.
    pub(crate) indicated_automation: AtomicU8,
    /// The host takes MIDI 2.0 packets from the plugin (asked at activation).
    pub(crate) midi2: AtomicBool,
    /// Set by the host's render mode: true while rendering offline (bounce, freeze).
    pub(crate) offline: AtomicBool,
    /// The host's promised smallest block at the last activation.
    pub(crate) min_block: AtomicU32,
    /// The host's audio workgroup (AU `RenderContextObserver`), set and read on the audio
    /// thread, and how often it changed.
    pub(crate) workgroup: TryLock<Option<AudioWorkgroup>>,
    pub(crate) workgroup_changes: AtomicU32,
    /// The host's mono modulation per parameter (host units, f64 bits), for the editor,
    /// and a generation bumped when one changes.
    pub(crate) modulation: Vec<AtomicU64>,
    pub(crate) modulation_generation: AtomicU32,
    /// Transport requests from the DSP, sent to the host on the main thread.
    pub(crate) transport_requests: nova_sync::SpscRing<crate::TransportRequest>,
}

impl HostServices {
    /// The services in `handles` (its `params` goes to the gesture queue) for a plugin
    /// with `param_count` parameters.
    pub(crate) fn new(handles: HostHandles, param_count: usize) -> (Self, Arc<dyn HostParams>) {
        let services = Self {
            state: handles.state,
            dirty: super::dirty::DirtyMarks::default(),
            lifecycle: handles.lifecycle,
            gui: handles.gui,
            audio_ports: handles.audio_ports,
            note_ports: handles.note_ports,
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: handles.fault,
            restart_requested: AtomicBool::new(false),
            track: Mutex::new(None),
            track_generation: AtomicU32::new(0),
            indications: Mutex::new(BTreeMap::new()),
            indication_generation: AtomicU32::new(0),
            automation: AtomicU8::new(0),
            indicated_automation: AtomicU8::new(0),
            midi2: AtomicBool::new(false),
            offline: AtomicBool::new(false),
            min_block: AtomicU32::new(1),
            workgroup: TryLock::new(None),
            workgroup_changes: AtomicU32::new(0),
            modulation: (0..param_count).map(|_| AtomicU64::new(0)).collect(),
            modulation_generation: AtomicU32::new(0),
            transport_requests: nova_sync::SpscRing::new(TRANSPORT_REQUEST_CAPACITY),
        };
        (services, handles.params)
    }

    /// `[main-thread]` The plugin's state changed in a way the host can't see. The host
    /// hears of it now, or, within [`MIN_INTERVAL`](super::dirty::MIN_INTERVAL) of the last
    /// time it heard, at the next [`flush_dirty`](Self::flush_dirty) after that.
    pub(crate) fn mark_dirty(&self) {
        if self.dirty.mark(std::time::Instant::now()) {
            self.state.mark_dirty();
        } else {
            // A main-thread callback to flush it in, with or without an editor ticking.
            self.lifecycle.request_callback();
        }
    }

    /// `[main-thread]` Tells the host of a held mark once its interval is over; asks for
    /// another callback while one is still held.
    pub(crate) fn flush_dirty(&self) {
        if self.dirty.flush(std::time::Instant::now()) {
            self.state.mark_dirty();
        } else if self.dirty.is_held() {
            self.lifecycle.request_callback();
        }
    }

    /// The host's automation mode, as the backend last reported it or, in CLAP, as the
    /// parameters' automation states add up to.
    pub(crate) fn automation(&self) -> crate::HostAutomation {
        let bits = self.automation.load(Ordering::Acquire)
            | self.indicated_automation.load(Ordering::Acquire);
        crate::HostAutomation {
            read: bits & 1 != 0,
            write: bits & 2 != 0,
        }
    }

    /// `[main-thread]` Sends the DSP's transport requests to the host. Returns how many
    /// the host took.
    pub(crate) fn send_transport_requests(&self) -> usize {
        let mut taken = 0;
        while let Some(request) = self.transport_requests.pop() {
            if self
                .gui
                .as_ref()
                .is_some_and(|host| host.request_transport(request))
            {
                taken += 1;
            }
        }
        taken
    }

    /// The host's audio workgroup into `current` when it changed since `seen`.
    /// `[realtime-safe]`: a reference count moves, nothing is allocated.
    pub(crate) fn take_workgroup(&self, current: &mut Option<AudioWorkgroup>, seen: &mut u32) {
        let changes = self.workgroup_changes.load(Ordering::Acquire);
        if changes == *seen {
            return;
        }
        if let Some(workgroup) = self.workgroup.try_lock() {
            current.clone_from(&workgroup);
            *seen = changes;
        }
    }

    /// `[main-thread]` Re-reads the host's track info; editors get it on their next update.
    pub(crate) fn refresh_track(&self) {
        let info = self.gui.as_ref().and_then(|gui| gui.track_info());
        let mut track = self.track.lock();
        if *track != info {
            *track = info;
            self.track_generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// `[audio-thread]` Records the host's mono modulation of parameter `index` for the
    /// editor (atomic stores only).
    pub(crate) fn set_modulation(&self, index: usize, amount: f64) {
        if let Some(slot) = self.modulation.get(index)
            && slot.swap(amount.to_bits(), Ordering::AcqRel) != amount.to_bits()
        {
            self.modulation_generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// `[any-thread]` `None` while the processor runs; once it panicked, the panic's text
    /// as the editor shows it: debug builds only (release builds keep it in the log).
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn fault(&self) -> Option<Option<String>> {
        self.fault
            .is_tripped()
            .then(|| self.fault.message().filter(|_| cfg!(debug_assertions)))
    }

    /// `[any-thread]` The editor's Reload after a processor panic: asks the host to
    /// restart the plugin, whose next activation builds a new processor and clears the
    /// fault. False, asking nothing, while the processor runs.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn reload(&self) -> bool {
        if !self.fault.is_tripped() {
            return false;
        }
        log::info!("the editor asked for a restart after the processor failed");
        self.lifecycle.request_restart();
        true
    }

    /// `[audio-thread]` Asks the host to restart once (a latency change, or the DSP's
    /// `Block::request_restart`).
    pub(crate) fn request_restart(&self) {
        if !self.restart_requested.swap(true, Ordering::AcqRel) {
            self.lifecycle.request_restart();
        }
    }
}

/// The automation mode per-parameter states add up to, in `HostServices::automation`'s
/// bits: read while any parameter's automation plays (or the user overrides it as it
/// plays), write while any records.
pub(crate) fn indicated_automation<'a>(
    indications: impl IntoIterator<Item = &'a ParamIndication>,
) -> u8 {
    use nova_plugin_api::ParamAutomation;
    indications
        .into_iter()
        .fold(0, |bits, indication| match indication.automation {
            ParamAutomation::Playing | ParamAutomation::Overriding => bits | 1,
            ParamAutomation::Recording => bits | 2,
            ParamAutomation::None | ParamAutomation::Present => bits,
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    /// Counts the marks and callback requests the host gets.
    #[derive(Default)]
    struct Counting {
        marks: AtomicUsize,
        callbacks: AtomicUsize,
    }

    impl HostParams for Counting {
        fn request_flush(&self) {}
    }

    impl HostState for Counting {
        fn mark_dirty(&self) {
            self.marks.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl HostLifecycle for Counting {
        fn request_restart(&self) {}
        fn request_process(&self) {}
        fn request_callback(&self) {
            self.callbacks.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn services(host: &Arc<Counting>) -> HostServices {
        HostServices::new(
            HostHandles {
                params: host.clone(),
                state: host.clone(),
                lifecycle: host.clone(),
                gui: None,
                audio_ports: None,
                note_ports: None,
                #[cfg(any(feature = "editor", feature = "native-editor"))]
                fault: Arc::new(ProcessorFault::new()),
            },
            0,
        )
        .0
    }

    #[test]
    fn a_run_of_dirty_marks_reaches_the_host_as_one_later() {
        let host = Arc::new(Counting::default());
        let services = services(&host);
        for _ in 0..50 {
            services.mark_dirty();
        }
        assert_eq!(host.marks.load(Ordering::Relaxed), 1, "the first, at once");
        assert!(
            host.callbacks.load(Ordering::Relaxed) > 0,
            "a callback to tell the rest in"
        );
        services.flush_dirty();
        assert_eq!(
            host.marks.load(Ordering::Relaxed),
            1,
            "held until the interval is over"
        );
        std::thread::sleep(super::super::dirty::MIN_INTERVAL);
        services.flush_dirty();
        services.flush_dirty();
        assert_eq!(host.marks.load(Ordering::Relaxed), 2, "the rest, once");
    }
}
