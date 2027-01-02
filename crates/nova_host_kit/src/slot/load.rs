//! Loading a plugin into the slot and swapping it in: at once ([`Slot::load`]), or, out of
//! process, in the background ([`Slot::begin_load`]) while the host's main thread goes on,
//! swapped in by [`Slot::poll_load`] once the helper has it.

use std::time::{Duration, Instant};

use nova_plugin_host::{HostError, PluginDescription};

use super::{Current, FailedChain, Placeholder, Retiring, Slot, SlotConfig, SlotError, StartState};
use crate::diagnostics::{Level, Timings, millis};
use crate::hooks::{GateDecision, GateRequest};
use crate::plugin::{Isolation, LoadOptions, LoadedPlugin};
use crate::slot::StateOutcome;
use crate::source::Resolved;

/// A plugin loading in the background, and what swapping it in takes.
#[cfg(any(unix, windows))]
pub(super) struct Loading {
    resolved: Resolved,
    source: String,
    start: StartState,
    began: Instant,
    background: crate::plugin::BackgroundLoad,
}

impl Slot {
    /// Loads a plugin and, while active, swaps it in with a crossfade. A load in the
    /// background is abandoned first.
    ///
    /// # Errors
    ///
    /// [`SlotError::Refused`] by the load gate, [`SlotError::Load`] when the plugin
    /// couldn't be loaded and [`SlotError::Start`] when it couldn't be activated or wired
    /// into the running graph. The current plugin keeps running, and the error is logged.
    pub fn load(
        &mut self,
        resolved: &Resolved,
        source: &str,
        start: StartState,
    ) -> Result<(), SlotError> {
        self.cancel_load();
        let began = Instant::now();
        let options = self.load_options(resolved, source)?;
        let loaded = LoadedPlugin::load(&resolved.description, &options);
        self.swap_to(resolved, source, start, began, loaded)
    }

    /// As [`load`](Self::load), but a plugin out of process loads in the background: the
    /// helper starts and loads it while this returns, and [`poll_load`](Self::poll_load)
    /// swaps it in. The current plugin keeps playing meanwhile. True when it loads in the
    /// background; false when it was loaded at once (in process, where plugin formats
    /// load on the main thread) or couldn't start loading.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load), for what is known at once: the gate's refusal, and (loaded
    /// at once) the load's own errors.
    pub fn begin_load(
        &mut self,
        resolved: &Resolved,
        source: &str,
        start: StartState,
    ) -> Result<bool, SlotError> {
        #[cfg(any(unix, windows))]
        if self.options.isolation == Isolation::OutOfProcess {
            self.cancel_load();
            let began = Instant::now();
            let options = self.load_options(resolved, source)?;
            return match LoadedPlugin::load_in_background(&resolved.description, &options) {
                Ok(background) => {
                    self.log.push(
                        Level::Info,
                        format!("loading {} {}", resolved.description.name, resolved.version),
                    );
                    self.loading = Some(Loading {
                        resolved: resolved.clone(),
                        source: source.to_owned(),
                        start,
                        began,
                        background,
                    });
                    Ok(true)
                }
                Err(error) => self
                    .swap_to(resolved, source, start, began, Err(error))
                    .map(|()| false),
            };
        }
        self.load(resolved, source, start).map(|()| false)
    }

    /// Swaps in a plugin that finished loading in the background (call from the main
    /// thread now and then). `None` while none has; otherwise what [`load`](Self::load)
    /// would have returned.
    pub fn poll_load(&mut self) -> Option<Result<(), SlotError>> {
        #[cfg(any(unix, windows))]
        {
            let Loading {
                resolved,
                source,
                start,
                began,
                background,
            } = self
                .loading
                .take_if(|loading| loading.background.is_finished())?;
            let loaded = background.finish();
            Some(self.swap_to(&resolved, &source, start, began, loaded))
        }
        #[cfg(not(any(unix, windows)))]
        None
    }

    /// Abandons a load in the background: the current plugin stays. True when there was
    /// one.
    pub fn cancel_load(&mut self) -> bool {
        #[cfg(any(unix, windows))]
        if let Some(loading) = self.loading.take() {
            self.log.push(
                Level::Info,
                format!("stopped loading {}", loading.resolved.description.name),
            );
            return true;
        }
        false
    }

    /// The plugin loading in the background, and how long it has taken so far.
    pub fn loading(&self) -> Option<(&PluginDescription, Duration)> {
        #[cfg(any(unix, windows))]
        return self
            .loading
            .as_ref()
            .map(|loading| (loading.background.description(), loading.began.elapsed()));
        #[cfg(not(any(unix, windows)))]
        None
    }

    /// What a load of `resolved` is made with, once the gate allows it.
    fn load_options(
        &mut self,
        resolved: &Resolved,
        source: &str,
    ) -> Result<LoadOptions, SlotError> {
        if let Some(gate) = &self.gate
            && let GateDecision::Refuse(reason) = gate.check(&GateRequest {
                description: &resolved.description,
                version: &resolved.version,
                source,
            })
        {
            return Err(self.failed(SlotError::Refused {
                plugin: resolved.description.name.clone(),
                reason,
            }));
        }
        // A bundle this slot loaded before (a reload), or one rebuilt since another slot or
        // rack in the process loaded it, is loaded from a fresh copy: the library at its
        // path stays loaded and would come back as the old code. Otherwise it is loaded
        // from itself, sharing the library with every slot that has it, so a plugin that
        // hosts plugins shares this binary's recursion guard with its own instances.
        let path = &resolved.description.path;
        let mut options = self.options.clone();
        if !self.loaded_paths.contains(path) && !crate::copies::changed_since_loaded(path) {
            options.shadow_dir = None;
        }
        Ok(options)
    }

    /// Starts `loaded` with its state and swaps it in (or, when it didn't load, keeps its
    /// identity as the placeholder of an empty slot).
    fn swap_to(
        &mut self,
        resolved: &Resolved,
        source: &str,
        start: StartState,
        began: Instant,
        loaded: Result<LoadedPlugin, HostError>,
    ) -> Result<(), SlotError> {
        let description = &resolved.description;
        let mut carried = None;
        let state = match start {
            StartState::Fresh => None,
            StartState::Bytes(bytes) => Some(bytes).filter(|bytes| !bytes.is_empty()),
            StartState::Carry => {
                let same = self
                    .identity()
                    .is_some_and(|(d, _)| d.identifier() == description.identifier());
                same.then(|| self.plugin_state())
                    .filter(|bytes| !bytes.is_empty())
            }
            StartState::NewBuild { hint } => {
                carried = Some(self.carried(hint));
                None
            }
        };
        let mut plugin = match loaded {
            Ok(plugin) => plugin,
            Err(error) => {
                let error = SlotError::Load {
                    plugin: description.name.clone(),
                    error,
                };
                if self.current.is_none() {
                    self.placeholder = Some(Placeholder {
                        description: description.clone(),
                        version: resolved.version.clone(),
                        state: state.unwrap_or_default(),
                        reason: error.to_string(),
                    });
                }
                return Err(self.failed(error));
            }
        };
        if plugin.isolation() == Isolation::InProcess {
            self.loaded_paths.insert(description.path.clone());
            crate::copies::note_loaded_in_process(&description.path);
        }
        if !self.menu_items.is_empty() {
            plugin.hosted_mut().set_context_menu_items(&self.menu_items);
        }
        if let Some(track) = &self.track {
            plugin.set_track_info(track);
        }
        if self.offline
            && let Err(error) = plugin.set_offline(true)
        {
            log::warn!("slot: {} renders in real time: {error}", description.name);
        }
        let loaded_at = Instant::now();
        let outcome = match (&carried, &state) {
            (Some(carried), _) => self.start_new_build(&mut plugin, carried),
            (None, Some(bytes)) => match plugin.load_state(bytes) {
                Ok(()) => StateOutcome::Restored,
                Err(error) => {
                    self.log.push(
                        Level::Warning,
                        format!("{} refused the state: {error}", description.name),
                    );
                    StateOutcome::Refused
                }
            },
            (None, None) => StateOutcome::Fresh,
        };
        let state_at = Instant::now();
        let (inputs, outputs) = SlotConfig::buses(
            &description
                .ports
                .as_ref()
                .map(|p| p.audio_inputs.clone())
                .unwrap_or_default(),
            &description
                .ports
                .as_ref()
                .map(|p| p.audio_outputs.clone())
                .unwrap_or_else(|| vec![2]),
        );
        let mut current = Current {
            plugin,
            version: resolved.version.clone(),
            source: source.to_owned(),
            inputs,
            outputs,
            events: true,
            dialects_in: description.ports.as_ref().map_or(0, |p| p.note_dialects_in),
            note_ports: None,
        };
        self.configure_plugin(&mut current);
        let old = self.current.as_ref().map(|old| {
            (
                old.plugin.description().clone(),
                old.version.clone(),
                old.source.clone(),
                old.inputs.clone(),
                old.outputs.clone(),
            )
        });
        let old_crashed = self.crash.is_some();
        if let Some(mut active) = self.active.take() {
            let swapped = self.swap_in(&mut active, &mut current);
            self.active = Some(active);
            if let Err(FailedChain { error, node }) = swapped {
                // Taken out of the graph again, its node may still be on the audio
                // thread: the plugin waits for it as a replaced one does.
                self.retiring.push(Retiring {
                    _plugin: current.plugin,
                    node,
                });
                return Err(self.failed(SlotError::Start {
                    plugin: description.name.clone(),
                    error,
                }));
            }
        } else {
            self.retire_current(None);
        }
        let done = Instant::now();
        self.timings = Timings {
            load_ms: millis(loaded_at - began),
            state_ms: millis(state_at - loaded_at),
            activate_ms: millis(done - state_at),
            total_ms: millis(done - began),
        };
        self.log.push(
            Level::Info,
            format!(
                "loaded {} {} ({}, {:.0} ms)",
                description.name,
                resolved.version,
                match current.plugin.isolation() {
                    Isolation::InProcess => "in process",
                    Isolation::OutOfProcess => "out of process",
                },
                self.timings.total_ms
            ),
        );
        let old_buses = old
            .as_ref()
            .filter(|_| carried.is_some())
            .map(|(.., inputs, outputs)| (inputs.clone(), outputs.clone()));
        let rack = (self.config.inputs.clone(), self.config.outputs.clone());
        self.fit_matrices(
            old_buses.map(|plugin| (rack.clone(), plugin)),
            (&current.inputs, &current.outputs),
        );
        self.current = Some(current);
        self.push_matrices();
        self.placeholder = None;
        self.crash = None;
        self.state_outcome = outcome;
        self.last_state = state;
        let old_copy = self.current_copy.take();
        match (carried, old) {
            (Some(carried), Some((description, version, source, ..))) => {
                if outcome == StateOutcome::Restored {
                    self.last_state = Some(carried.state.clone());
                }
                self.previous_state = Some(carried.state.clone());
                self.retire_build(
                    (description, version, source),
                    old_copy,
                    carried.state,
                    old_crashed,
                );
            }
            _ => {
                // Another plugin, or a state given: no going back across it.
                self.previous_state = None;
                let last_copy = self
                    .last_good
                    .take()
                    .map(|good| good.resolved.description.path);
                self.drop_copy(last_copy);
                self.drop_copy(old_copy);
            }
        }
        self.keep_build();
        Ok(())
    }
}
