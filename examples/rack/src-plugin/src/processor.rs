//! The rack's audio thread: the host's audio, events and transport into the graph the
//! child runs in, and the graph's output back.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova::graph::{Event, EventBuffer, EventKind, GraphProcessor, Node, NoteTarget};
use nova::host_kit::transport::graph_transport;
use nova::plugin_api::{
    ActiveProcessor, AudioPortChannels, HostTail, InactiveProcessor, InputEvent, ParamFlushContext,
    PluginResult, ProcessContext, ProcessStatus,
};

use crate::nova_generated::param;
use crate::rack::{MapTarget, Shared};

/// Stereo in and out (plugin.toml `[audio]`).
const CHANNELS: usize = 2;

pub(crate) struct RackProcessor {
    shared: Arc<Shared>,
    graph: GraphProcessor,
    map: Option<MapTarget>,
    host_tail: Option<Box<dyn HostTail>>,
    inputs: Vec<Vec<f32>>,
    outputs: Vec<Vec<f32>>,
    events_in: EventBuffer,
    events_out: EventBuffer,
}

impl RackProcessor {
    /// `[main-thread]` Allocates everything `process` uses.
    pub(crate) fn new(
        shared: Arc<Shared>,
        graph: GraphProcessor,
        map: Option<MapTarget>,
        host_tail: Option<Box<dyn HostTail>>,
        max_block: usize,
    ) -> Self {
        Self {
            shared,
            graph,
            map,
            host_tail,
            inputs: vec![vec![0.0; max_block]; CHANNELS],
            outputs: vec![vec![0.0; max_block]; CHANNELS],
            events_in: EventBuffer::default(),
            events_out: EventBuffer::default(),
        }
    }

    /// The Macro at `time`, as a value of the child parameter it drives (an event the
    /// graph routes to the child, sample-accurate).
    fn send_macro(&mut self, time: u32) {
        if let Some(map) = self.map {
            self.events_in.push(Event {
                time,
                kind: EventKind::ParamValue {
                    param_id: map.id,
                    note: NoteTarget::ALL,
                    value: map.to_child(self.shared.macro_value.get()),
                },
            });
        }
    }
}

/// A parameter change from the host, on any thread. True for the Macro. A value that
/// isn't a number changes nothing. A bypass that changed asks for the main thread, which
/// gives it to the graph.
fn host_param(shared: &Shared, id: u32, value: f64) -> bool {
    if !value.is_finite() {
        return false;
    }
    match id {
        param::MACRO => {
            shared.macro_value.set(value.clamp(0.0, 1.0));
            true
        }
        param::BYPASS => {
            let bypass = value >= 0.5;
            if shared.bypass.swap(bypass, Ordering::AcqRel) != bypass {
                shared.request_callback();
            }
            false
        }
        _ => false,
    }
}

impl ActiveProcessor for RackProcessor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn reset(&mut self) {
        self.graph.reset();
    }

    fn process(&mut self, mut context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        let frames = (context.frames_count as usize).min(self.outputs.first().map_or(0, Vec::len));
        self.events_in.clear();
        self.events_out.clear();
        if self.shared.macro_dirty.swap(false, Ordering::AcqRel) {
            self.send_macro(0);
        }
        for event in context.events.input.iter() {
            if let InputEvent::ParamValue(change) = event
                && host_param(&self.shared, change.param_id, change.value)
            {
                self.send_macro(change.time);
            }
        }
        let transport = context.transport.map(graph_transport);

        let Some(mut pair) = context.audio.port_pair(0) else {
            return Ok(ProcessStatus::Continue);
        };
        let Ok(AudioPortChannels::F32(mut channels)) = pair.channels() else {
            // The rack's ports are 32-bit only; a host sending 64-bit buffers broke the
            // port contract. Leave them alone rather than guess.
            return Ok(ProcessStatus::Continue);
        };
        for (index, input) in self.inputs.iter_mut().enumerate() {
            let input = &mut input[..frames];
            let source = channels.channel_pair(index);
            match source.as_ref().and_then(|pair| pair.input()) {
                Some(samples) => input.copy_from_slice(&samples[..frames]),
                None => input.fill(0.0),
            }
        }
        // Debug builds check that hosting the child (graph, hosted processor, event
        // conversion) never allocates here; the child's own code has its own allocator.
        nova::alloc_check::assert_no_alloc(|| {
            self.graph.process_block(
                frames,
                &self.inputs,
                &mut self.outputs,
                (&self.events_in, &mut self.events_out),
                transport.as_ref(),
            );
        });
        for (index, output) in self.outputs.iter().enumerate() {
            if let Some(mut pair) = channels.channel_pair(index)
                && let Some(out) = pair.output_mut()
            {
                out[..frames].copy_from_slice(&output[..frames]);
            }
        }
        if self.shared.tail_dirty.swap(false, Ordering::AcqRel)
            && let Some(host_tail) = self.host_tail.as_mut()
        {
            host_tail.changed();
        }
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, context: ParamFlushContext<'_>) -> PluginResult<()> {
        for change in context.events.input.parameter_values() {
            if host_param(&self.shared, change.param_id, change.value) {
                // No block to carry it: the next one sends it.
                self.shared.macro_dirty.store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}

/// The rack while inactive: parameter flushes only.
pub(crate) struct InactiveRack(pub(crate) Arc<Shared>);

impl InactiveProcessor for InactiveRack {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, context: ParamFlushContext<'_>) -> PluginResult<()> {
        let mut macro_changed = false;
        for change in context.events.input.parameter_values() {
            macro_changed |= host_param(&self.0, change.param_id, change.value);
        }
        if macro_changed {
            self.0.macro_dirty.store(true, Ordering::Release);
            // Hosts flush inactive plugins on the main thread: set the child's parameter
            // now; otherwise (or while the main side is busy) the next callback does.
            let applied = self.0.with_main(|main, shared| {
                if shared.macro_dirty.swap(false, Ordering::AcqRel) {
                    main.apply_macro(shared.macro_value.get());
                }
            });
            if applied.is_none() {
                self.0.request_callback();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use nova::plugin_api::testing::NativeTestHost;
    use nova::plugin_api::{InputEvent, LoadedFormat, ParamValueEvent};

    use crate::nova_generated::{PLUGIN, param};

    fn set(host: &mut NativeTestHost, param_id: u32, value: f64) {
        let event = InputEvent::ParamValue(ParamValueEvent {
            time: 0,
            param_id,
            value,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        });
        host.flush_params(&[event]).expect("flush");
    }

    #[test]
    fn a_parameter_value_that_is_not_a_number_changes_nothing() {
        let mut host =
            NativeTestHost::new(&crate::ENTRY, PLUGIN.id, LoadedFormat::Clap).expect("the rack");
        let value = |host: &NativeTestHost, id| host.instance().params().get_value(id).ok();

        set(&mut host, param::MACRO, 0.25);
        set(&mut host, param::MACRO, f64::NAN);
        assert_eq!(value(&host, param::MACRO), Some(0.25));
        set(&mut host, param::MACRO, 7.0);
        assert_eq!(value(&host, param::MACRO), Some(1.0));

        set(&mut host, param::BYPASS, 1.0);
        set(&mut host, param::BYPASS, f64::NAN);
        assert_eq!(value(&host, param::BYPASS), Some(1.0));
    }

    /// A host may restore a state from a thread of its own and read the parameters straight
    /// back, before the rack's main thread has taken the rest of the state.
    #[test]
    fn a_state_restored_off_the_main_thread_sets_the_parameters_at_once() {
        let mut host =
            NativeTestHost::new(&crate::ENTRY, PLUGIN.id, LoadedFormat::Clap).expect("the rack");
        let value = |host: &NativeTestHost, id| host.instance().params().get_value(id).ok();
        let state = host.instance().state().expect("the rack has state");
        let saved = state.save_state().expect("save").state;

        set(&mut host, param::MACRO, 0.9);
        set(&mut host, param::BYPASS, 1.0);
        let restorer = state.clone();
        std::thread::spawn(move || restorer.restore_state(saved))
            .join()
            .expect("the restoring thread")
            .expect("restore");
        assert_eq!(value(&host, param::MACRO), Some(0.5));
        assert_eq!(value(&host, param::BYPASS), Some(0.0));

        // Saved before the main thread takes it: the loaded state, with the host's later
        // change of the bypass.
        set(&mut host, param::BYPASS, 1.0);
        let resaved = state.save_state().expect("save").state;
        state.restore_state(resaved).expect("restore");
        assert_eq!(value(&host, param::BYPASS), Some(1.0));
        assert_eq!(value(&host, param::MACRO), Some(0.5));
    }

    /// The main thread takes a state loaded from another thread at its next pass. The
    /// parameters took it at the load, so what the host set since is kept.
    #[test]
    fn a_parameter_set_after_an_off_main_restore_survives_the_main_thread_taking_the_state() {
        let mut host =
            NativeTestHost::new(&crate::ENTRY, PLUGIN.id, LoadedFormat::Clap).expect("the rack");
        let value = |host: &NativeTestHost, id| host.instance().params().get_value(id).ok();
        let state = host.instance().state().expect("the rack has state");
        let saved = state.save_state().expect("save").state;

        let restorer = state.clone();
        std::thread::spawn(move || restorer.restore_state(saved))
            .join()
            .expect("the restoring thread")
            .expect("restore");
        set(&mut host, param::MACRO, 0.9);
        set(&mut host, param::BYPASS, 1.0);
        assert!(host.run_main_thread(), "the restore asked for the callback");
        assert_eq!(value(&host, param::MACRO), Some(0.9));
        assert_eq!(value(&host, param::BYPASS), Some(1.0));
    }

    /// A state loaded on the main thread replaces one still waiting from another thread.
    #[test]
    fn a_main_thread_restore_replaces_a_state_still_waiting_from_another_thread() {
        use crate::state::{RackConfig, RackState};

        let mut host =
            NativeTestHost::new(&crate::ENTRY, PLUGIN.id, LoadedFormat::Clap).expect("the rack");
        let state = host.instance().state().expect("the rack has state");
        let with_map = |map_param| {
            let config = RackConfig {
                map_param,
                ..RackConfig::default()
            };
            let bytes = RackState {
                config,
                child_state: Vec::new(),
            }
            .encode()
            .expect("encode");
            nova::plugin_api::State { bytes }
        };

        let (older, restorer) = (with_map(Some(1)), state.clone());
        std::thread::spawn(move || restorer.restore_state(older))
            .join()
            .expect("the restoring thread")
            .expect("restore");
        state.restore_state(with_map(Some(2))).expect("restore");
        host.run_main_thread();
        let saved = state.save_state().expect("save").state;
        let config = RackState::decode(&saved.bytes)
            .expect("a rack state")
            .config;
        assert_eq!(config.map_param, Some(2));
    }

    #[test]
    fn a_restored_macro_outside_its_range_is_clamped() {
        use crate::state::{RackConfig, RackState};

        let host =
            NativeTestHost::new(&crate::ENTRY, PLUGIN.id, LoadedFormat::Clap).expect("the rack");
        let state = host.instance().state().expect("the rack has state");
        let config = RackConfig {
            macro_value: 7.0,
            ..RackConfig::default()
        };
        let bytes = RackState {
            config,
            child_state: Vec::new(),
        }
        .encode()
        .expect("encode");
        state
            .restore_state(nova::plugin_api::State { bytes })
            .expect("restore");
        assert_eq!(
            host.instance().params().get_value(param::MACRO).ok(),
            Some(1.0)
        );
    }

    /// A host may save from a thread of its own (AU hosts do) before the rack has ever
    /// saved on its main thread: the state holds the parameters the host set, so restoring
    /// it gives them back whatever the host set in between.
    #[test]
    fn a_state_saved_off_the_main_thread_has_the_current_parameters() {
        use crate::state::RackState;

        let mut host =
            NativeTestHost::new(&crate::ENTRY, PLUGIN.id, LoadedFormat::Clap).expect("the rack");
        let value = |host: &NativeTestHost, id| host.instance().params().get_value(id).ok();
        let state = host.instance().state().expect("the rack has state");

        set(&mut host, param::MACRO, 0.75);
        set(&mut host, param::BYPASS, 1.0);
        let saver = state.clone();
        let saved = std::thread::spawn(move || saver.save_state())
            .join()
            .expect("the saving thread")
            .expect("save")
            .state;
        let config = RackState::decode(&saved.bytes)
            .expect("a rack state")
            .config;
        assert_eq!((config.macro_value, config.bypass), (0.75, true));

        set(&mut host, param::MACRO, 0.1);
        set(&mut host, param::BYPASS, 0.0);
        state.restore_state(saved).expect("restore");
        assert_eq!(value(&host, param::MACRO), Some(0.75));
        assert_eq!(value(&host, param::BYPASS), Some(1.0));
    }
}
