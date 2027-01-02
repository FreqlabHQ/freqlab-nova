//! Activation, the processing switch, and the latency and tail the host asks for around
//! them.

use std::sync::atomic::Ordering;

use nova_format_runtime::Marked;
use nova_plugin_api::ActivateContext;

use super::Instance;
use crate::host::TailChanges;
use crate::process::Block;

impl Instance {
    pub(crate) fn set_active(&self, active: bool) -> bool {
        if active {
            self.activate()
        } else {
            self.deactivate()
        }
    }

    fn activate(&self) -> bool {
        let setup = {
            let ui = self.ui.lock();
            if ui.active {
                return false;
            }
            ui.setup
        };
        if let Some(activation) = &self.caps.audio_ports_activation {
            let states: Vec<(bool, u32, bool)> = {
                let buses = self.buses.lock();
                [true, false]
                    .into_iter()
                    .flat_map(|is_input| {
                        buses
                            .list(is_input)
                            .iter()
                            .enumerate()
                            .map(move |(index, bus)| (is_input, index as u32, bus.active))
                    })
                    .collect()
            };
            for (is_input, index, active) in states {
                activation.set_active(is_input, index, active);
            }
        }
        let context = ActivateContext {
            sample_rate: setup.sample_rate,
            // VST3 states no minimum block size, and the backend renders blocks of any
            // length down to none.
            min_frames_count: 1,
            max_frames_count: setup.max_block,
            process_mode: Some(setup.mode),
            sample_format: Some(setup.sample_format),
            host_tail: Some(Box::new(TailChanges)),
        };
        let activated = self.with_core(|core| {
            // Taken here, inside the core's turn, so a re-entered call has taken nothing.
            let inactive = match self.lock_proc().inactive.take() {
                Some(inactive) => inactive,
                // An earlier activation or deactivation failed without leaving one.
                None => core.initialize_processor()?,
            };
            core.activate(context, inactive).inspect_err(|_| {
                // `activate` consumed the processor: the next attempt needs a new one.
                match core.initialize_processor() {
                    Ok(inactive) => self.lock_proc().inactive = Some(inactive),
                    Err(error) => {
                        log::error!("vst3: no processor after the failed activation: {error}");
                    }
                }
            })
        });
        let result = match activated {
            Some(Ok(result)) => result,
            Some(Err(error)) => {
                log::warn!("vst3: activation failed: {error}");
                return false;
            }
            None => {
                log::warn!("vst3: setActive(true) arrived while the plugin was in use; refused");
                return false;
            }
        };
        let block = Block::new(self, &setup);
        self.fault.rearm();
        {
            let mut proc = self.lock_proc();
            proc.active = Some(result.processor);
            proc.block = Some(Box::new(block));
            proc.note_process_called(&self.requests, false);
            // Gestures begun in an idle flush end before the blocks', after the edits
            // already queued, as a deactivation's do.
            let open = proc.idle.take_open_gestures();
            self.ui.lock().gestures_to_end.extend(open);
        }
        // A host that activates and never calls `setProcessing` is still processed
        // (`quirks::process_implies_set_processing`).
        self.requests
            .processing_told
            .store(false, Ordering::Release);
        let latency = self.plugin_latency();
        let asked_while_inactive = {
            let mut ui = self.ui.lock();
            ui.active = true;
            ui.latency.activated(latency)
        };
        // Read once while active, so a host asking after the next deactivation has it.
        self.tail();
        if asked_while_inactive || result.notifications.latency_changed {
            crate::quirks::announce_after_set_active(&self.requests.latency_changed);
        }
        true
    }

    fn deactivate(&self) -> bool {
        // Down again even when the plugin panics in its deactivation: a mark left up
        // would defer every later port rescan for good.
        let deactivating = Marked::new(|on| self.ui.lock().deactivating = on);
        let deactivated = self.with_core(|core| {
            let (active, block) = {
                let mut proc = self.lock_proc();
                // A stop the host asked for just before reaches the processor first.
                proc.follow_host(&self.requests, &self.fault);
                proc.processing = false;
                (proc.active.take(), proc.block.take())
            };
            if let Some(block) = block {
                // Edits the plugin left open would keep the host's changes out after
                // reactivating. They end at the next idle tick, after the edits already
                // queued, so no `End` overtakes its `Begin`.
                self.ui.lock().gestures_to_end.extend(block.open_gestures());
            }
            let Some(active) = active else {
                return;
            };
            let inactive = match core.deactivate(active) {
                Ok(inactive) => Some(inactive),
                Err(error) => {
                    log::warn!("vst3: deactivation failed: {error}");
                    core.initialize_processor()
                        .inspect_err(|error| {
                            log::error!(
                                "vst3: no processor after the failed deactivation: {error}"
                            );
                        })
                        .ok()
                }
            };
            self.lock_proc().inactive = inactive;
        });
        drop(deactivating);
        if deactivated.is_none() {
            log::warn!("vst3: setActive(false) arrived while the plugin was in use; refused");
            self.apply_rescan_from_deactivation();
            return false;
        }
        self.ui.lock().active = false;
        self.requests.processing.store(false, Ordering::Release);
        self.apply_rescan_from_deactivation();
        true
    }

    /// The host's `setProcessing`. Hosts may call it on the audio thread, so it only
    /// records what was asked; [`super::ProcState::follow_host`] applies it.
    /// `[realtime-safe]`
    pub(crate) fn set_processing(&self, processing: bool) {
        self.requests.processing_told.store(true, Ordering::Release);
        let was = self.requests.processing.swap(processing, Ordering::AcqRel);
        if was && !processing {
            self.requests
                .processing_stopped
                .store(true, Ordering::Release);
        }
    }

    fn plugin_latency(&self) -> u32 {
        self.caps
            .latency
            .as_ref()
            .map_or(0, |latency| latency.latency_frames())
    }

    pub(crate) fn latency(&self) -> u32 {
        {
            let mut ui = self.ui.lock();
            if !ui.active {
                return ui.latency.while_inactive();
            }
        }
        let latency = self.plugin_latency();
        self.ui.lock().latency.while_active(latency)
    }

    /// The tail in frames (`u32::MAX` for an infinite one). While inactive, the tail of the
    /// last activation: the plugin's depends on the sample rate it was activated at, and
    /// hosts that plan a render before activating (as with the latency) would see none.
    pub(crate) fn tail(&self) -> u32 {
        {
            let ui = self.ui.lock();
            if !ui.active {
                return ui.cached_tail;
            }
        }
        let tail = match self.caps.tail.as_ref().map(|tail| tail.tail_frames()) {
            Some(frames) if frames >= i32::MAX as u32 => u32::MAX,
            Some(frames) => frames,
            None => 0,
        };
        self.ui.lock().cached_tail = tail;
        tail
    }
}
