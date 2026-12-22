//! The processor's lifecycle: activation, deactivation, restarts and resets, and the
//! parameter flushes that run beside them.

use std::sync::atomic::Ordering;

use nova_format_runtime::Outcome;
use nova_plugin_api::{
    ActivateContext, EventLists, InputEvents, OutputEvents, ParamFlushContext, PluginRenderMode,
    ProcessMode, SampleFormat,
};

use super::{Announce, Edit, Engine, IdleFlush, Kernel, ProcState, TailFlag, kernel};

/// The longest render a host may set a unit up for: far above what any host renders, and
/// small enough that the buses' buffers can always be allocated.
pub const MAX_FRAMES_LIMIT: u32 = 1 << 20;

/// How the front end's formats ask the plugin to activate.
#[derive(Debug)]
pub struct Activation {
    /// The stream formats' sample rate, in Hz.
    pub sample_rate: f64,
    /// The shortest block the host will render, in samples.
    pub min_frames: u32,
    /// The longest block the host will render (`MaximumFramesPerSlice`), in samples.
    pub max_frames: u32,
    /// The host renders offline (faster or slower than real time).
    pub offline: bool,
    /// The ports' samples are Float64, else Float32.
    pub double: bool,
}

/// Why the plugin did not activate.
#[derive(Debug)]
pub enum ActivationError {
    /// An activation or a main-thread callback is running further up this thread's stack.
    Reentered,
    /// The front end's formats can't be rendered, whatever the plugin says.
    Formats(&'static str),
    /// The plugin refused.
    Refused(nova_plugin_api::PluginError),
}

impl std::fmt::Display for ActivationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reentered => f.write_str("the plugin is in use further up this thread's stack"),
            Self::Formats(why) => f.write_str(why),
            Self::Refused(error) => write!(f, "{error}"),
        }
    }
}

impl<R> Engine<R> {
    /// Activates the plugin, delivering the parameter values the host set while it was
    /// inactive first; `kernel` builds the render kernel once the plugin is up. A failure
    /// is the caller's to log ([`log_activation_failure`](Self::log_activation_failure)).
    /// `[front end's host lock]`
    ///
    /// # Errors
    ///
    /// - [`ActivationError::Reentered`] when the core is in use further up this thread's
    ///   stack, or already destroyed.
    /// - [`ActivationError::Refused`] when the plugin can't make a processor or refuses to
    ///   activate.
    pub fn activate(
        &self,
        activation: &Activation,
        kernel: impl FnOnce() -> Kernel,
        announce: &impl Announce,
    ) -> Result<(), ActivationError> {
        let label = self.label;
        self.apply_render_mode(activation.offline);
        // A host sets parameters (bypass among them) on an inactive unit and activates it
        // right behind: the plugin activates already holding the values.
        self.flush_inactive(announce);
        let context = ActivateContext {
            sample_rate: activation.sample_rate,
            min_frames_count: activation.min_frames,
            max_frames_count: activation.max_frames,
            process_mode: Some(if activation.offline {
                ProcessMode::Offline
            } else {
                ProcessMode::Realtime
            }),
            sample_format: Some(if activation.double {
                SampleFormat::F64
            } else {
                SampleFormat::F32
            }),
            host_tail: Some(Box::new(TailFlag(self.tail_changed.clone()))),
        };
        let result = self.with_core(|core| {
            // Taken here, inside the core's turn, so a re-entered call has taken nothing.
            let inactive = match self.lock_proc().inactive.take() {
                Some(inactive) => inactive,
                // An earlier activation or deactivation ended without leaving one.
                None => core.initialize_processor()?,
            };
            core.activate(context, inactive).inspect_err(|_| {
                // `activate` consumed the processor: the next attempt needs a new one.
                match core.initialize_processor() {
                    Ok(inactive) => self.lock_proc().inactive = Some(inactive),
                    Err(error) => {
                        log::warn!("{label}: no processor after the failed activation: {error}");
                    }
                }
            })
        });
        let result = match result {
            Some(Ok(result)) => result,
            Some(Err(error)) => return Err(ActivationError::Refused(error)),
            None => return Err(ActivationError::Reentered),
        };
        let kernel = Box::new(kernel());
        self.silence.reserve(activation.max_frames as usize);
        self.flush_clock
            .lock()
            .set_wait(activation.max_frames, activation.sample_rate);
        // A new processor: whatever an old one did is behind it.
        self.fault.rearm();
        self.reset_pending.store(false, Ordering::Release);
        {
            let mut proc = self.lock_proc();
            proc.active = Some(result.processor);
            proc.kernel = Some(kernel);
            proc.rendering = true;
            // The renders keep their own gestures: those begun in an idle flush end here,
            // after the edits already queued.
            for _ in 0..proc
                .idle
                .gestures
                .end_all(|id| self.push_edit(Edit::End(id)))
            {
                self.gesture_closed();
            }
        }
        if result.notifications.latency_changed {
            announce.latency_changed();
        }
        Ok(())
    }

    /// Warns that an activation failed for good.
    pub fn log_activation_failure(&self, error: &ActivationError) {
        log::warn!("{}: activation failed: {error}", self.label);
    }

    /// Takes the plugin down; parameter values the host set since the last render stay
    /// queued for the inactive processor. `[front end's host lock]`
    pub fn deactivate(&self) {
        let (active, mut kernel) = {
            let mut proc = self.lock_proc();
            proc.rendering = false;
            (proc.active.take(), proc.kernel.take())
        };
        // A gesture the plugin left open would keep the host's automation lane touched.
        if let Some(kernel) = kernel.as_mut() {
            for id in kernel.take_unfinished_gestures() {
                self.push_edit(Edit::End(id));
            }
        }
        // Dropped here, not under the processor lock: it frees the render's buffers.
        drop(kernel);
        self.free_replaced_params();
        self.open_gestures.store(0, Ordering::Release);
        if let Some(active) = active {
            let label = self.label;
            let inactive = self.with_core(|core| match core.deactivate(active) {
                Ok(inactive) => Some(inactive),
                Err(error) => {
                    log::warn!("{label}: deactivation failed: {error}");
                    match core.initialize_processor() {
                        Ok(inactive) => Some(inactive),
                        Err(error) => {
                            log::warn!("{label}: no processor after it: {error}");
                            None
                        }
                    }
                }
            });
            self.lock_proc().inactive = inactive.flatten();
        }
        if self.pending.lock().has_params() {
            self.requests.flush.store(true, Ordering::Release);
        }
    }

    /// Restarts the plugin underneath standing render resources (its `request_restart`):
    /// renders in between output silence. `resources_stand` is the front end's "initialized"
    /// or "allocated"; `activate` is its own activation. `[main-thread, host lock]`
    pub fn restart(
        &self,
        resources_stand: bool,
        activate: impl FnOnce() -> bool,
        announce: &impl Announce,
    ) {
        let was_rendering = std::mem::replace(&mut self.lock_proc().rendering, false);
        if !was_rendering || !resources_stand {
            return;
        }
        let latency_before = self.latency_frames();
        self.deactivate();
        if !activate() {
            log::info!("{}: restart: the plugin did not activate again", self.label);
            return;
        }
        if self.latency_frames() != latency_before {
            announce.latency_changed();
        }
    }

    /// Tells the plugin whether the host renders offline; a plugin with a hard real-time
    /// requirement is kept realtime. A refusal is logged.
    pub fn apply_render_mode(&self, offline: bool) {
        let Some(render) = self.caps.render.as_ref() else {
            return;
        };
        let mode = if offline && !render.has_hard_realtime_requirement() {
            PluginRenderMode::Offline
        } else {
            PluginRenderMode::Realtime
        };
        if let Err(error) = render.set_render_mode(mode) {
            log::info!(
                "{}: the plugin refused render mode {mode:?}: {error}",
                self.label
            );
        }
    }

    /// A host's reset: MIDI in flight is dropped and the plugin clears its state (delay
    /// lines, voices). Hosts call it from any thread, the render's included, so it never
    /// waits for the processor: when another thread is inside, the next render resets it.
    /// It does wait for the event queue's spin lock
    /// ([`SpinLock::lock`](crate::spin::SpinLock::lock)), which is held only to copy events.
    pub fn reset(&self) {
        self.pending.lock().drop_midi();
        self.render_time_reset.store(true, Ordering::Release);
        match self.proc.try_lock() {
            Some(mut proc) => self.reset_processor(&mut proc),
            None => self.reset_pending.store(true, Ordering::Release),
        }
    }

    fn reset_processor(&self, proc: &mut ProcState<R>) {
        if proc.rendering
            && let Some(active) = proc.active.as_mut()
        {
            let _ = self.fault.run(self.label, || active.reset());
        }
    }

    // Flushes.

    /// Hands the inactive plugin the values the host set while it was inactive.
    /// `[front end's host lock]`
    pub(super) fn flush_inactive(&self, announce: &impl Announce) {
        let mut proc = self.lock_proc();
        if !proc.rendering {
            self.flush_inactive_locked(&mut proc, announce);
        }
    }

    /// A parameter flush while the host isn't rendering: the host's values in, the
    /// plugin's edits out. `[main-thread]`
    pub fn flush_idle(&self, announce: &impl Announce) {
        let mut proc = self.lock_proc();
        let state = &mut *proc;
        match (
            state.rendering,
            state.active.as_mut(),
            state.kernel.as_mut(),
        ) {
            (true, Some(active), Some(kernel)) => kernel.flush(self, active.as_mut(), announce),
            _ => self.flush_inactive_locked(state, announce),
        }
    }

    fn flush_inactive_locked(&self, proc: &mut ProcState<R>, announce: &impl Announce) {
        let Some(inactive) = proc.inactive.as_mut() else {
            return;
        };
        let IdleFlush {
            taken,
            queue,
            output,
            gestures,
        } = &mut proc.idle;
        self.pending.lock().take_params(taken);
        let mut events = queue.begin();
        for event in &taken.events {
            crate::midi::translate(event, 1, self.dialect, taken, |event| {
                events.push(event);
            });
        }
        output.clear();
        let lists = EventLists {
            input: InputEvents::from_slice(events.events()),
            output: OutputEvents::from_buffer(output),
        };
        match self.fault.run(self.label, || {
            inactive.flush_params(ParamFlushContext::new(lists))
        }) {
            Outcome::Ran(Ok(())) => {}
            Outcome::Ran(Err(error)) => {
                log::warn!("{}: the inactive flush failed: {error}", self.label);
            }
            // What a processor that panicked left in the buffer is not passed on.
            Outcome::Panicked | Outcome::Latched => return,
        }
        let params = self.table();
        gestures.retry_owed_ends(|id| self.push_edit(Edit::End(id)));
        // A gesture stays open from one flush to the next, as an editor's drag spans
        // several idle flushes, until the plugin ends it or activates.
        for event in output.iter() {
            kernel::handle_edit(self, &params, gestures, &event, announce);
        }
    }
}
