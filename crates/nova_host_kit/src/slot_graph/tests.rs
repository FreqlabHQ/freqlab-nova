//! Slot graphs: latency compensation across serial and parallel slots, parameter changes
//! that reach one slot only, slots added and removed while running, a fixed latency, and
//! routings refused.

use std::time::Duration;

use nova_graph::EventBuffer;
use nova_plugin_host::PluginDescription;

use super::*;
use crate::plugin::{Isolation, LoadOptions};
use crate::slot::{SlotConfig, StartState};
use crate::source::Resolved;
use crate::testing::{GAIN, PROBE, example, helper, scratch, shapes};

const BLOCK: usize = 256;
/// Nova Gain's `gain`. Its CLAP value runs 0..1 over its taper.
const GAIN_DB: u32 = 0x1b54_26fe;
/// Nova Latency Probe's `latency_frames`.
const PROBE_LATENCY: u32 = 0x4f4c_0eb0;

fn resolved(description: &PluginDescription) -> Resolved {
    Resolved {
        description: description.clone(),
        version: description.version.clone(),
    }
}

fn config(latency: LatencyMode) -> SlotGraphConfig {
    SlotGraphConfig {
        inputs: shapes(&[2]),
        outputs: shapes(&[2]),
        crossfade: Duration::from_millis(5),
        latency,
    }
}

/// A stereo effect slot with `plugin` loaded (the probe `late` samples late).
fn slot(plugin: &PluginDescription, late: Option<f64>) -> Slot {
    let mut slot = Slot::new(
        SlotConfig {
            inputs: shapes(&[2]),
            outputs: shapes(&[2]),
            crossfade: Duration::from_millis(5),
            latency: LatencyMode::Exact,
        },
        LoadOptions {
            isolation: Isolation::InProcess,
            helper: Ok(helper()),
            ..LoadOptions::default()
        },
    );
    slot.load(&resolved(plugin), "test", StartState::Fresh)
        .unwrap();
    if let Some(late) = late {
        slot.plugin_mut()
            .unwrap()
            .set_param(PROBE_LATENCY, late)
            .unwrap();
    }
    slot
}

fn link(from: Terminal, to: Terminal) -> AudioLink {
    AudioLink {
        from: BusRef::main(from),
        to: BusRef::main(to),
    }
}

fn chain(slots: &[SlotId]) -> Routing {
    let mut ends = vec![Terminal::Input];
    ends.extend(slots.iter().map(|id| Terminal::Slot(*id)));
    ends.push(Terminal::Output);
    Routing {
        audio: ends.windows(2).map(|pair| link(pair[0], pair[1])).collect(),
        events: Vec::new(),
    }
}

fn parallel(slots: &[SlotId]) -> Routing {
    Routing {
        audio: slots
            .iter()
            .flat_map(|id| {
                [
                    link(Terminal::Input, Terminal::Slot(*id)),
                    link(Terminal::Slot(*id), Terminal::Output),
                ]
            })
            .collect(),
        events: Vec::new(),
    }
}

/// Runs `blocks` blocks with an impulse on the left input at `at` (`usize::MAX`: none),
/// polling between them; returns the left output.
fn impulse(
    graph: &mut SlotGraph,
    processor: &mut SlotGraphProcessor,
    blocks: usize,
    at: usize,
) -> Vec<f32> {
    let mut left = Vec::new();
    let mut outputs = vec![vec![0.0; BLOCK]; 2];
    for block in 0..blocks {
        let mut inputs = vec![vec![0.0; BLOCK]; 2];
        if at / BLOCK == block {
            inputs[0][at % BLOCK] = 1.0;
        }
        let mut events = EventBuffer::default();
        processor.process_block(
            BLOCK,
            &inputs,
            &mut outputs,
            (&EventBuffer::default(), &mut events),
            None,
        );
        left.extend_from_slice(&outputs[0]);
        graph.poll();
    }
    left
}

/// The non-silent samples, rounded.
fn heard(out: &[f32]) -> Vec<(usize, f32)> {
    out.iter()
        .enumerate()
        .filter(|(_, x)| x.abs() > 1e-4)
        .map(|(i, x)| (i, (x * 1000.0).round() / 1000.0))
        .collect()
}

#[test]
fn parallel_slots_arrive_together_and_serial_ones_add_up() {
    let dir = scratch("graph-latency");
    let (gain, probe) = (example(&dir, &GAIN), example(&dir, &PROBE));
    let mut graph = SlotGraph::new(config(LatencyMode::Exact));
    let late = graph.insert(slot(&probe, Some(64.0))).unwrap();
    let plain = graph.insert(slot(&gain, None)).unwrap();
    graph.set_routing(parallel(&[late, plain])).unwrap();
    let (mut processor, latency) = graph.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 64, "the later lane");
    let at = 4 * BLOCK;
    assert_eq!(
        heard(&impulse(&mut graph, &mut processor, 8, at)),
        [(at + 64, 2.0)],
        "the plain lane waited for the late one"
    );
    // In a chain, the two add up (and the gain adds none).
    let again = graph.insert(slot(&probe, Some(32.0))).unwrap();
    graph.set_routing(chain(&[late, again, plain])).unwrap();
    impulse(&mut graph, &mut processor, 8, usize::MAX);
    assert_eq!(graph.latency(), 96);
    assert_eq!(
        heard(&impulse(&mut graph, &mut processor, 8, at)),
        [(at + 96, 1.0)]
    );
    // Announced at a poll (`impulse` polls between blocks), once.
    assert_eq!(
        graph.active.as_ref().and_then(|active| active.announced),
        Some(96),
        "the host heard of the new latency"
    );
    assert!(graph.poll().is_empty());
}

#[test]
fn a_parameter_change_reaches_only_its_slot() {
    let dir = scratch("graph-params");
    let gain = example(&dir, &GAIN);
    let mut graph = SlotGraph::new(config(LatencyMode::Exact));
    let first = graph.insert(slot(&gain, None)).unwrap();
    let second = graph.insert(slot(&gain, None)).unwrap();
    graph.set_routing(chain(&[first, second])).unwrap();
    let (mut processor, _) = graph.activate(48_000.0, BLOCK as u32);
    let default = graph
        .slot(second)
        .unwrap()
        .plugin()
        .unwrap()
        .param_value(GAIN_DB);
    let target = graph.param_target(first).unwrap();
    assert_eq!(target.slot(), first);
    assert!(processor.set_param(target, 10, GAIN_DB, 0.25));
    impulse(&mut graph, &mut processor, 4, usize::MAX);
    let value = |id| {
        graph
            .slot(id)
            .unwrap()
            .plugin()
            .unwrap()
            .param_value(GAIN_DB)
    };
    assert_eq!(value(first), Some(0.25));
    assert_eq!(
        value(second),
        default,
        "the same ID in another slot's plugin"
    );
}

#[test]
fn a_slot_added_or_removed_while_running_fades_in_or_out_and_goes_once_done() {
    let dir = scratch("graph-remove");
    let gain = example(&dir, &GAIN);
    let mut graph = SlotGraph::new(config(LatencyMode::Exact));
    let first = graph.insert(slot(&gain, None)).unwrap();
    graph.set_routing(chain(&[first])).unwrap();
    let (mut processor, _) = graph.activate(48_000.0, BLOCK as u32);
    impulse(&mut graph, &mut processor, 4, usize::MAX);
    let second = graph.insert(slot(&gain, None)).unwrap();
    assert!(graph.slot(second).unwrap().is_active());
    graph.set_routing(parallel(&[first, second])).unwrap();
    let at = 4 * BLOCK;
    assert_eq!(
        heard(&impulse(&mut graph, &mut processor, 8, at)),
        [(at, 2.0)]
    );
    graph.remove(first).unwrap();
    assert_eq!(graph.ids().collect::<Vec<_>>(), [second]);
    assert_eq!(
        graph.routing(),
        &parallel(&[second]),
        "its links went with it"
    );
    assert_eq!(graph.leaving.len(), 1, "still fading out");
    assert_eq!(
        heard(&impulse(&mut graph, &mut processor, 8, at)),
        [(at, 1.0)]
    );
    assert!(
        graph.leaving.is_empty(),
        "dropped once the audio thread let it go"
    );
    // Its lane is free again; the next slot takes it, and hears nothing meant for the
    // removed one.
    let stale = ParamTarget {
        slot: first,
        lane: 0,
    };
    let third = graph.insert(slot(&gain, None)).unwrap();
    assert_eq!(graph.param_target(third).unwrap().lane, 0);
    let default = graph
        .slot(third)
        .unwrap()
        .plugin()
        .unwrap()
        .param_value(GAIN_DB);
    processor.set_param(stale, 0, GAIN_DB, 0.25);
    impulse(&mut graph, &mut processor, 2, usize::MAX);
    assert_eq!(
        graph
            .slot(third)
            .unwrap()
            .plugin()
            .unwrap()
            .param_value(GAIN_DB),
        default
    );
}

#[test]
fn a_fixed_latency_pads_up_to_the_budget_and_rises_past_it() {
    let dir = scratch("graph-fixed");
    let (gain, probe) = (example(&dir, &GAIN), example(&dir, &PROBE));
    let mut graph = SlotGraph::new(config(LatencyMode::Fixed { samples: 128 }));
    let plain = graph.insert(slot(&gain, None)).unwrap();
    graph.set_routing(chain(&[plain])).unwrap();
    let (mut processor, latency) = graph.activate(48_000.0, BLOCK as u32);
    assert_eq!(latency, 128);
    let at = 4 * BLOCK;
    assert_eq!(
        heard(&impulse(&mut graph, &mut processor, 8, at)),
        [(at + 128, 1.0)]
    );
    let late = graph.insert(slot(&probe, Some(200.0))).unwrap();
    graph.set_routing(chain(&[plain, late])).unwrap();
    assert_eq!(graph.latency(), 200, "past the budget: no pad");
    assert!(graph.poll().contains(&SlotGraphEvent::LatencyChanged(200)));
}

#[test]
fn routings_with_loops_unknown_slots_or_buses_or_wrong_ends_are_refused() {
    let dir = scratch("graph-refused");
    let gain = example(&dir, &GAIN);
    let mut graph = SlotGraph::new(config(LatencyMode::Exact));
    let a = graph.insert(slot(&gain, None)).unwrap();
    let b = graph.insert(slot(&gain, None)).unwrap();
    let kept = chain(&[a, b]);
    graph.set_routing(kept.clone()).unwrap();
    let mut looped = chain(&[a, b]);
    looped
        .audio
        .push(link(Terminal::Slot(b), Terminal::Slot(a)));
    assert!(matches!(
        graph.set_routing(looped),
        Err(SlotGraphError::Cycle)
    ));
    let mut events_loop = chain(&[a, b]);
    events_loop.events.push(EventLink {
        from: Terminal::Slot(a),
        to: Terminal::Slot(a),
    });
    assert!(matches!(
        graph.set_routing(events_loop),
        Err(SlotGraphError::Cycle)
    ));
    assert!(matches!(
        graph.set_routing(chain(&[a, SlotId(99)])),
        Err(SlotGraphError::UnknownSlot(SlotId(99)))
    ));
    let mut no_bus = chain(&[a]);
    no_bus.audio[0].to.bus = 1;
    assert!(matches!(
        graph.set_routing(no_bus),
        Err(SlotGraphError::NoSuchBus(_))
    ));
    assert!(matches!(
        graph.set_routing(Routing {
            audio: vec![link(Terminal::Output, Terminal::Slot(a))],
            events: Vec::new(),
        }),
        Err(SlotGraphError::WrongEnd(Terminal::Output))
    ));
    assert_eq!(graph.routing(), &kept);
    let fixed = Slot::new(
        SlotConfig {
            inputs: shapes(&[2]),
            outputs: shapes(&[2]),
            crossfade: Duration::ZERO,
            latency: LatencyMode::Fixed { samples: 64 },
        },
        LoadOptions::default(),
    );
    assert!(matches!(
        graph.insert(fixed),
        Err(SlotGraphError::FixedLatency)
    ));
}

#[test]
fn a_saved_slot_keeps_its_id_and_later_ones_come_after_it() {
    let empty = || {
        Slot::new(
            SlotConfig {
                inputs: shapes(&[2]),
                outputs: shapes(&[2]),
                crossfade: Duration::ZERO,
                latency: LatencyMode::Exact,
            },
            LoadOptions::default(),
        )
    };
    let mut graph = SlotGraph::new(config(LatencyMode::Exact));
    graph.insert_as(SlotId(5), empty()).unwrap();
    assert!(matches!(
        graph.insert_as(SlotId(5), empty()),
        Err(SlotGraphError::Taken(SlotId(5)))
    ));
    graph.insert_as(SlotId(2), empty()).unwrap();
    assert_eq!(graph.insert(empty()).unwrap(), SlotId(6));
    assert_eq!(
        graph.ids().collect::<Vec<_>>(),
        [SlotId(2), SlotId(5), SlotId(6)]
    );
}
