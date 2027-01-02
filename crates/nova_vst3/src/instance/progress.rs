//! Long operations the host shows progress for (`IProgress`, SDK 3.7.0): a state load whose
//! data is prepared in the background, and work the user started from the editor.
//!
//! The core reports progress from any thread ([`HostState::progress`]); it waits in
//! [`Requests::progress`] and the idle tick makes the host's calls on the UI thread.
//!
//! [`HostState::progress`]: nova_plugin_api::HostState::progress
//! [`Requests::progress`]: super::Requests::progress

use std::sync::atomic::{AtomicU64, Ordering};

use nova_plugin_api::ProgressKind;
use vst3::Steinberg::Vst::IProgress_::ProgressType_::{AsyncStateRestoration, UIBackgroundTask};
use vst3::Steinberg::Vst::{IProgress, IProgressTrait};
use vst3::Steinberg::kResultOk;

use super::Instance;

/// No operation of that kind runs: not the bits of any fraction 0..=1.
pub(crate) const NO_PROGRESS: u64 = u64::MAX;

/// The kinds in [`Requests::progress`](super::Requests::progress) order.
const KINDS: [ProgressKind; 2] = [ProgressKind::StateLoad, ProgressKind::Task];

/// Where `kind` waits in [`Requests::progress`](super::Requests::progress).
pub(crate) fn slot(kind: ProgressKind) -> usize {
    match kind {
        ProgressKind::StateLoad => 0,
        ProgressKind::Task => 1,
    }
}

/// `fraction` as [`Requests::progress`](super::Requests::progress) holds it.
pub(crate) fn encode(fraction: Option<f64>) -> u64 {
    fraction.map_or(NO_PROGRESS, |fraction| {
        let fraction = if fraction.is_nan() { 0.0 } else { fraction };
        fraction.clamp(0.0, 1.0).to_bits()
    })
}

/// One operation the host is showing: its ID, and the fraction it was last given.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Shown {
    id: u64,
    fraction: u64,
}

impl Instance {
    /// Starts, moves on or finishes the host's progress for each kind, as the core last
    /// reported it. `[main-thread]`
    pub(crate) fn sync_progress(&self) {
        let progress = self
            .handler()
            .and_then(|handler| handler.cast::<IProgress>());
        for kind in KINDS {
            let wanted = self.requests.progress[slot(kind)].load(Ordering::Acquire);
            let shown = self.ui.lock().progress[slot(kind)];
            let next = match (&progress, shown, wanted) {
                (_, None, NO_PROGRESS) => None,
                (Some(host), None, fraction) => start(host, kind, fraction),
                (Some(host), Some(shown), NO_PROGRESS) => {
                    // SAFETY: the host's live handler, on the UI thread.
                    unsafe { host.finish(shown.id) };
                    None
                }
                (Some(host), Some(shown), fraction) => {
                    if shown.fraction != fraction {
                        // SAFETY: as above.
                        unsafe { host.update(shown.id, f64::from_bits(fraction)) };
                    }
                    Some(Shown { fraction, ..shown })
                }
                // The handler went (the controller was terminated): nothing to finish.
                (None, _, _) => None,
            };
            self.ui.lock().progress[slot(kind)] = next;
        }
    }
}

fn start(host: &vst3::ComPtr<IProgress>, kind: ProgressKind, fraction: u64) -> Option<Shown> {
    let kind = match kind {
        ProgressKind::StateLoad => AsyncStateRestoration,
        ProgressKind::Task => UIBackgroundTask,
    };
    let mut id = 0;
    // SAFETY: the host's live handler, on the UI thread; no description; `id` is a local
    // the host writes during the call.
    if unsafe { host.start(kind, std::ptr::null(), &mut id) } != kResultOk {
        return None;
    }
    if fraction != 0.0_f64.to_bits() {
        // SAFETY: as above, for the operation the host just started.
        unsafe { host.update(id, f64::from_bits(fraction)) };
    }
    Some(Shown { id, fraction })
}

/// A fresh [`Requests::progress`](super::Requests::progress): nothing running.
pub(crate) fn idle() -> [AtomicU64; 2] {
    [AtomicU64::new(NO_PROGRESS), AtomicU64::new(NO_PROGRESS)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractions_are_kept_between_0_and_1() {
        assert_eq!(encode(None), NO_PROGRESS);
        assert_eq!(encode(Some(0.5)), 0.5_f64.to_bits());
        assert_eq!(encode(Some(3.0)), 1.0_f64.to_bits());
        assert_eq!(encode(Some(f64::NAN)), 0.0_f64.to_bits());
        assert_ne!(encode(Some(1.0)), NO_PROGRESS);
    }
}
