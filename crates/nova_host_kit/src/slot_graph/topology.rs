//! A chain of slots with parallel splits, and the [`Routing`] it makes.
//!
//! ```text
//! INPUT ─▶ [1] ─┬─▶ [2] ─▶ [3] ─┬─▶ [5] ─▶ OUTPUT
//!               └─▶ [4] ────────┘
//! ```
//!
//! `[Slot(1), Split([[2, 3], [4]]), Slot(5)]`. Main buses run along the chain and lanes
//! add up at unity where they meet; the graph lines them up in time. Sidechain inputs go
//! to every slot that has the bus, and every slot's extra outputs add up into the graph's.
//! A slot takes events from the nearest slots before it that send events (a MIDI effect),
//! else from the host; a slot without a main input (an instrument) starts the audio anew.
//! [`Topology::routing_with`] leaves lanes out of their splits and wires around slots (a
//! rack's solo and bypass, see [`Topology::bypassing`]).

use std::collections::BTreeSet;
use std::fmt;

use nova_plugin_host::PortShape;
use serde::{Deserialize, Serialize};

use super::{AudioLink, BusRef, EventLink, Routing, SlotGraphConfig, SlotId, Terminal};

/// One step of a [`Topology`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    /// A slot.
    Slot(SlotId),
    /// Lanes side by side, each a chain of slots: two or more, none empty.
    Split(Vec<Vec<SlotId>>),
}

/// Where [`Topology::insert`] puts a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Position {
    /// A step of its own at this index (the end: the step count).
    Step(usize),
    /// Into a split's lane at `index`; a lane one past the last is a new lane.
    Lane {
        /// The split's step index.
        split: usize,
        /// The lane.
        lane: usize,
        /// Where in the lane.
        index: usize,
    },
    /// In a lane of its own beside this slot, just after the slot's lane (making a split if
    /// it had none).
    ParallelTo(SlotId),
    /// In a lane of its own beside this slot, just before the slot's lane.
    ParallelBefore(SlotId),
}

/// Why a topology wasn't changed or isn't whole.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TopologyError {
    /// The slot is in it already (or twice).
    Present(SlotId),
    /// The slot isn't in it.
    Absent(SlotId),
    /// No such step, lane or index.
    NoSuchPlace,
    /// A split with fewer than two lanes, or an empty lane.
    Degenerate,
}

impl fmt::Display for TopologyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Present(id) => write!(f, "{id} is in the chain already"),
            Self::Absent(id) => write!(f, "{id} isn't in the chain"),
            Self::NoSuchPlace => f.write_str("no such place in the chain"),
            Self::Degenerate => f.write_str("a split needs two lanes, none empty"),
        }
    }
}

impl std::error::Error for TopologyError {}

/// What [`Topology::routing`] needs to know of each slot.
pub trait SlotFacts {
    /// The slot's input and output buses, main first.
    fn buses(&self, id: SlotId) -> Option<(&[PortShape], &[PortShape])>;
    /// Whether events (notes, MIDI) come out of it: its plugin's, or its input's while it
    /// passes that through.
    fn sends_events(&self, id: SlotId) -> bool;
}

/// Slots [`Topology::routing_with`] leaves out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skipped {
    /// A lane holding any of these is left out of its split: nothing reaches its slots and
    /// nothing of theirs comes out, extra outputs included. Slots outside a split are never
    /// muted.
    pub muted: BTreeSet<SlotId>,
    /// Audio and events go around these, as if they weren't in the chain (a bypassed slot
    /// that can't pass its input through itself).
    pub around: BTreeSet<SlotId>,
}

/// A chain of slots with parallel splits (see the module).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Topology {
    steps: Vec<Step>,
}

impl Topology {
    /// `steps`, if they are whole (see [`check`](Self::check)).
    ///
    /// # Errors
    ///
    /// As [`check`](Self::check).
    pub fn from_steps(steps: Vec<Step>) -> Result<Self, TopologyError> {
        let topology = Self { steps };
        topology.check()?;
        Ok(topology)
    }

    /// The steps.
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// Every slot, in chain order (lanes in order).
    pub fn slots(&self) -> impl Iterator<Item = SlotId> + '_ {
        self.steps.iter().flat_map(|step| {
            let (alone, lanes) = match step {
                Step::Slot(id) => (Some(*id), &[][..]),
                Step::Split(lanes) => (None, lanes.as_slice()),
            };
            alone.into_iter().chain(lanes.iter().flatten().copied())
        })
    }

    /// Whether `id` is in it.
    pub fn contains(&self, id: SlotId) -> bool {
        self.slots().any(|slot| slot == id)
    }

    /// The slots that start the chain: the first step's slot, or the first slot of each of
    /// its lanes.
    pub fn heads(&self) -> Vec<SlotId> {
        match self.steps.first() {
            None => Vec::new(),
            Some(Step::Slot(id)) => vec![*id],
            Some(Step::Split(lanes)) => lanes
                .iter()
                .filter_map(|lane| lane.first())
                .copied()
                .collect(),
        }
    }

    /// Whether every slot is in it once, every split has two lanes or more and no lane is
    /// empty: what a saved topology must be.
    ///
    /// # Errors
    ///
    /// [`TopologyError::Present`] or [`TopologyError::Degenerate`].
    pub fn check(&self) -> Result<(), TopologyError> {
        let mut seen = std::collections::BTreeSet::new();
        for id in self.slots() {
            if !seen.insert(id) {
                return Err(TopologyError::Present(id));
            }
        }
        let whole = self.steps.iter().all(|step| match step {
            Step::Slot(_) => true,
            Step::Split(lanes) => lanes.len() >= 2 && lanes.iter().all(|lane| !lane.is_empty()),
        });
        if whole {
            Ok(())
        } else {
            Err(TopologyError::Degenerate)
        }
    }

    /// Puts `id` at `at`.
    ///
    /// # Errors
    ///
    /// [`TopologyError::Present`], [`TopologyError::Absent`] (for
    /// [`Position::ParallelTo`] and [`Position::ParallelBefore`]) or
    /// [`TopologyError::NoSuchPlace`]; nothing changes.
    pub fn insert(&mut self, id: SlotId, at: Position) -> Result<(), TopologyError> {
        if self.contains(id) {
            return Err(TopologyError::Present(id));
        }
        match at {
            Position::Step(index) if index <= self.steps.len() => {
                self.steps.insert(index, Step::Slot(id));
            }
            Position::Lane { split, lane, index } => {
                let Some(Step::Split(lanes)) = self.steps.get_mut(split) else {
                    return Err(TopologyError::NoSuchPlace);
                };
                if lane == lanes.len() && index == 0 {
                    lanes.push(vec![id]);
                } else {
                    match lanes.get_mut(lane) {
                        Some(slots) if index <= slots.len() => slots.insert(index, id),
                        _ => return Err(TopologyError::NoSuchPlace),
                    }
                }
            }
            Position::ParallelTo(other) | Position::ParallelBefore(other) => {
                let after = matches!(at, Position::ParallelTo(_));
                let step = self
                    .steps
                    .iter_mut()
                    .find(|step| match step {
                        Step::Slot(slot) => *slot == other,
                        Step::Split(lanes) => lanes.iter().flatten().any(|slot| *slot == other),
                    })
                    .ok_or(TopologyError::Absent(other))?;
                match step {
                    Step::Slot(_) if after => *step = Step::Split(vec![vec![other], vec![id]]),
                    Step::Slot(_) => *step = Step::Split(vec![vec![id], vec![other]]),
                    Step::Split(lanes) => {
                        let lane = lanes
                            .iter()
                            .position(|lane| lane.contains(&other))
                            .ok_or(TopologyError::Absent(other))?;
                        lanes.insert(lane + usize::from(after), vec![id]);
                    }
                }
            }
            Position::Step(_) => return Err(TopologyError::NoSuchPlace),
        }
        Ok(())
    }

    /// Takes `id` out. A lane left empty goes, and a split left with one lane becomes
    /// that lane's steps. Returns whether it was in.
    pub fn remove(&mut self, id: SlotId) -> bool {
        let Some(index) = self.steps.iter().position(|step| match step {
            Step::Slot(slot) => *slot == id,
            Step::Split(lanes) => lanes.iter().flatten().any(|slot| *slot == id),
        }) else {
            return false;
        };
        match &mut self.steps[index] {
            Step::Slot(_) => {
                self.steps.remove(index);
            }
            Step::Split(lanes) => {
                for lane in lanes.iter_mut() {
                    lane.retain(|slot| *slot != id);
                }
                lanes.retain(|lane| !lane.is_empty());
                if lanes.len() < 2 {
                    let rest: Vec<_> = lanes.drain(..).flatten().map(Step::Slot).collect();
                    self.steps.splice(index..=index, rest);
                }
            }
        }
        true
    }

    /// Moves `id` to `at` (a place as it is once `id` is out).
    ///
    /// # Errors
    ///
    /// As [`insert`](Self::insert), or [`TopologyError::Absent`]; nothing changes.
    pub fn move_to(&mut self, id: SlotId, at: Position) -> Result<(), TopologyError> {
        let before = self.clone();
        if !self.remove(id) {
            return Err(TopologyError::Absent(id));
        }
        self.insert(id, at).inspect_err(|_| *self = before)
    }

    /// The links this chain makes in a graph of `config`'s buses.
    pub fn routing(&self, config: &SlotGraphConfig, facts: &impl SlotFacts) -> Routing {
        self.routing_with(config, facts, &Skipped::default())
    }

    /// [`routing`](Self::routing) without the lanes and slots `skipped` leaves out.
    pub fn routing_with(
        &self,
        config: &SlotGraphConfig,
        facts: &impl SlotFacts,
        skipped: &Skipped,
    ) -> Routing {
        let mut routing = Routing::default();
        let audio = if config.inputs.is_empty() {
            Vec::new()
        } else {
            vec![Terminal::Input]
        };
        let (audio, events) = flow(
            &self.steps,
            audio,
            vec![Terminal::Input],
            facts,
            skipped,
            &mut routing,
        );
        let wired = self.wired(skipped);
        if !config.outputs.is_empty() {
            for from in audio {
                routing.audio.push(main_link(from, Terminal::Output));
            }
        }
        // The host's own events come back out only from an empty chain, as through a
        // bypassed one; otherwise what the slots send does.
        if wired.is_empty() || events != [Terminal::Input] {
            for from in events {
                routing.events.push(EventLink {
                    from,
                    to: Terminal::Output,
                });
            }
        }
        for id in wired {
            let Some((inputs, outputs)) = facts.buses(id) else {
                continue;
            };
            for bus in 1..inputs.len().min(config.inputs.len()) {
                routing.audio.push(AudioLink {
                    from: BusRef {
                        at: Terminal::Input,
                        bus,
                    },
                    to: BusRef {
                        at: Terminal::Slot(id),
                        bus,
                    },
                });
            }
            for bus in 1..outputs.len().min(config.outputs.len()) {
                routing.audio.push(AudioLink {
                    from: BusRef {
                        at: Terminal::Slot(id),
                        bus,
                    },
                    to: BusRef {
                        at: Terminal::Output,
                        bus,
                    },
                });
            }
        }
        routing
    }

    /// The slots a routing wires: those outside muted lanes that nothing goes around.
    fn wired(&self, skipped: &Skipped) -> Vec<SlotId> {
        let mut wired = Vec::new();
        for step in &self.steps {
            match step {
                Step::Slot(id) => wired.push(*id),
                Step::Split(lanes) => {
                    for lane in lanes.iter().filter(|lane| !is_muted(lane, skipped)) {
                        wired.extend_from_slice(lane);
                    }
                }
            }
        }
        wired.retain(|id| !skipped.around.contains(id));
        wired
    }
}

fn is_muted(lane: &[SlotId], skipped: &Skipped) -> bool {
    lane.iter().any(|id| skipped.muted.contains(id))
}

fn main_link(from: Terminal, to: Terminal) -> AudioLink {
    AudioLink {
        from: BusRef::main(from),
        to: BusRef::main(to),
    }
}

/// Wires `steps` after `audio` (what feeds the next main input) and `events` (what feeds
/// the next event input); returns what feeds whatever comes after them.
fn flow(
    steps: &[Step],
    mut audio: Vec<Terminal>,
    mut events: Vec<Terminal>,
    facts: &impl SlotFacts,
    skipped: &Skipped,
    routing: &mut Routing,
) -> (Vec<Terminal>, Vec<Terminal>) {
    for step in steps {
        match step {
            Step::Slot(id) if skipped.around.contains(id) => {}
            Step::Slot(id) => (audio, events) = slot(*id, audio, events, facts, routing),
            Step::Split(lanes) => {
                let (mut lanes_audio, mut lanes_events) = (Vec::new(), Vec::new());
                for lane in lanes.iter().filter(|lane| !is_muted(lane, skipped)) {
                    let lane: Vec<_> = lane.iter().copied().map(Step::Slot).collect();
                    let (lane_audio, lane_events) = flow(
                        &lane,
                        audio.clone(),
                        events.clone(),
                        facts,
                        skipped,
                        routing,
                    );
                    union(&mut lanes_audio, lane_audio);
                    union(&mut lanes_events, lane_events);
                }
                (audio, events) = (lanes_audio, lanes_events);
            }
        }
    }
    (audio, events)
}

fn slot(
    id: SlotId,
    audio: Vec<Terminal>,
    events: Vec<Terminal>,
    facts: &impl SlotFacts,
    routing: &mut Routing,
) -> (Vec<Terminal>, Vec<Terminal>) {
    let at = Terminal::Slot(id);
    let (takes_audio, gives_audio) = facts.buses(id).map_or((false, false), |(inputs, outputs)| {
        (!inputs.is_empty(), !outputs.is_empty())
    });
    if takes_audio {
        for from in &audio {
            routing.audio.push(main_link(*from, at));
        }
    }
    for from in &events {
        routing.events.push(EventLink {
            from: *from,
            to: at,
        });
    }
    // A slot without a main output (a MIDI effect) leaves the audio to go around it.
    let audio = if gives_audio { vec![at] } else { audio };
    let events = if facts.sends_events(id) {
        vec![at]
    } else {
        events
    };
    (audio, events)
}

fn union(into: &mut Vec<Terminal>, from: Vec<Terminal>) {
    for terminal in from {
        if !into.contains(&terminal) {
            into.push(terminal);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use super::*;
    use crate::slot::LatencyMode;
    use crate::testing::shapes;

    #[derive(Default)]
    struct Facts {
        buses: BTreeMap<SlotId, (Vec<PortShape>, Vec<PortShape>)>,
        senders: Vec<SlotId>,
    }

    impl Facts {
        fn with(mut self, id: u32, inputs: &[u32], outputs: &[u32], sends: bool) -> Self {
            self.buses
                .insert(SlotId(id), (shapes(inputs), shapes(outputs)));
            if sends {
                self.senders.push(SlotId(id));
            }
            self
        }
    }

    impl SlotFacts for Facts {
        fn buses(&self, id: SlotId) -> Option<(&[PortShape], &[PortShape])> {
            self.buses
                .get(&id)
                .map(|(inputs, outputs)| (&inputs[..], &outputs[..]))
        }

        fn sends_events(&self, id: SlotId) -> bool {
            self.senders.contains(&id)
        }
    }

    fn config(inputs: &[u32], outputs: &[u32]) -> SlotGraphConfig {
        SlotGraphConfig {
            inputs: shapes(inputs),
            outputs: shapes(outputs),
            crossfade: Duration::ZERO,
            latency: LatencyMode::Exact,
        }
    }

    fn s(id: u32) -> SlotId {
        SlotId(id)
    }

    fn t(id: u32) -> Terminal {
        Terminal::Slot(s(id))
    }

    /// The main-bus audio links, as (from, to).
    fn mains(routing: &Routing) -> Vec<(Terminal, Terminal)> {
        let mut links: Vec<_> = routing
            .audio
            .iter()
            .filter(|link| link.from.bus == 0 && link.to.bus == 0)
            .map(|link| (link.from.at, link.to.at))
            .collect();
        links.sort();
        links
    }

    fn events(routing: &Routing) -> Vec<(Terminal, Terminal)> {
        let mut links: Vec<_> = routing.events.iter().map(|l| (l.from, l.to)).collect();
        links.sort();
        links
    }

    #[test]
    fn slots_go_in_as_steps_lanes_or_beside_one_and_come_out_leaving_it_whole() {
        let mut chain = Topology::default();
        chain.insert(s(1), Position::Step(0)).unwrap();
        chain.insert(s(3), Position::Step(1)).unwrap();
        chain.insert(s(2), Position::ParallelTo(s(1))).unwrap();
        chain
            .insert(
                s(4),
                Position::Lane {
                    split: 0,
                    lane: 1,
                    index: 1,
                },
            )
            .unwrap();
        chain.insert(s(5), Position::ParallelTo(s(1))).unwrap();
        chain.insert(s(6), Position::ParallelBefore(s(1))).unwrap();
        assert_eq!(
            chain.steps(),
            [
                Step::Split(vec![vec![s(6)], vec![s(1)], vec![s(5)], vec![s(2), s(4)]]),
                Step::Slot(s(3))
            ],
            "a lane beside a slot goes just after its lane, or just before"
        );
        chain.remove(s(6));
        chain.remove(s(5));
        chain.insert(s(5), Position::ParallelTo(s(4))).unwrap();
        assert_eq!(
            chain.steps(),
            [
                Step::Split(vec![vec![s(1)], vec![s(2), s(4)], vec![s(5)]]),
                Step::Slot(s(3))
            ]
        );
        assert_eq!(
            chain.slots().collect::<Vec<_>>(),
            [s(1), s(2), s(4), s(5), s(3)]
        );
        assert_eq!(
            chain.insert(s(3), Position::Step(0)),
            Err(TopologyError::Present(s(3)))
        );
        assert_eq!(
            chain.insert(s(9), Position::Step(7)),
            Err(TopologyError::NoSuchPlace)
        );
        // A split left with one lane becomes that lane's steps.
        assert!(chain.remove(s(5)));
        assert!(chain.remove(s(1)));
        assert_eq!(
            chain.steps(),
            [Step::Slot(s(2)), Step::Slot(s(4)), Step::Slot(s(3))]
        );
        assert!(!chain.remove(s(1)));
        // A move that can't land leaves the chain as it was.
        let before = chain.clone();
        assert_eq!(
            chain.move_to(s(2), Position::ParallelTo(s(9))),
            Err(TopologyError::Absent(s(9)))
        );
        assert_eq!(chain, before);
        chain.move_to(s(3), Position::Step(0)).unwrap();
        assert_eq!(chain.slots().collect::<Vec<_>>(), [s(3), s(2), s(4)]);
        chain.check().unwrap();
    }

    #[test]
    fn a_saved_chain_is_whole_or_refused() {
        assert_eq!(
            Topology::from_steps(vec![Step::Slot(s(1)), Step::Slot(s(1))]),
            Err(TopologyError::Present(s(1)))
        );
        assert_eq!(
            Topology::from_steps(vec![Step::Split(vec![vec![s(1)]])]),
            Err(TopologyError::Degenerate)
        );
        assert_eq!(
            Topology::from_steps(vec![Step::Split(vec![vec![s(1)], vec![]])]),
            Err(TopologyError::Degenerate)
        );
        let json = r#"[{"slot":1},{"split":[[2,3],[4]]}]"#;
        let chain: Topology = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&chain).unwrap(), json);
    }

    #[test]
    fn main_buses_run_along_the_chain_and_lanes_meet_after_a_split() {
        let facts = (1..=5).fold(Facts::default(), |facts, id| {
            facts.with(id, &[2], &[2], false)
        });
        let chain = Topology::from_steps(vec![
            Step::Slot(s(1)),
            Step::Split(vec![vec![s(2), s(3)], vec![s(4)]]),
            Step::Slot(s(5)),
        ])
        .unwrap();
        let routing = chain.routing(&config(&[2], &[2]), &facts);
        let mut want = vec![
            (Terminal::Input, t(1)),
            (t(1), t(2)),
            (t(2), t(3)),
            (t(1), t(4)),
            (t(3), t(5)),
            (t(4), t(5)),
            (t(5), Terminal::Output),
        ];
        want.sort();
        assert_eq!(mains(&routing), want);
        // No slot sends events: every one takes the host's, and none go out.
        assert_eq!(
            events(&routing),
            (1..=5)
                .map(|id| (Terminal::Input, t(id)))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_instrument_takes_a_midi_effects_notes_and_starts_the_audio() {
        // An arpeggiator (no audio), a synth (no main input), an effect.
        let facts = Facts::default()
            .with(1, &[], &[], true)
            .with(2, &[], &[2], false)
            .with(3, &[2], &[2], false);
        let chain =
            Topology::from_steps(vec![Step::Slot(s(1)), Step::Slot(s(2)), Step::Slot(s(3))])
                .unwrap();
        let routing = chain.routing(&config(&[], &[2]), &facts);
        assert_eq!(mains(&routing), [(t(2), t(3)), (t(3), Terminal::Output)]);
        let mut want = vec![
            (Terminal::Input, t(1)),
            (t(1), t(2)),
            (t(1), t(3)),
            (t(1), Terminal::Output),
        ];
        want.sort();
        assert_eq!(events(&routing), want);
    }

    #[test]
    fn sidechains_reach_every_slot_with_the_bus_and_extra_outputs_add_up() {
        let facts = Facts::default()
            .with(1, &[2, 2], &[2, 2], false)
            .with(2, &[2], &[2], false);
        let chain = Topology::from_steps(vec![Step::Slot(s(1)), Step::Slot(s(2))]).unwrap();
        let routing = chain.routing(&config(&[2, 2], &[2, 2]), &facts);
        let extra: Vec<_> = routing
            .audio
            .iter()
            .filter(|link| link.from.bus != 0 || link.to.bus != 0)
            .map(|link| (link.from, link.to))
            .collect();
        let bus = |at, bus| BusRef { at, bus };
        assert_eq!(
            extra,
            [
                (bus(Terminal::Input, 1), bus(t(1), 1)),
                (bus(t(1), 1), bus(Terminal::Output, 1)),
            ]
        );
    }

    #[test]
    fn a_muted_lane_is_left_out_of_its_split_and_slots_are_wired_around() {
        let facts = (1..=5).fold(Facts::default(), |facts, id| {
            facts.with(id, &[2, 2], &[2, 2], false)
        });
        let chain = Topology::from_steps(vec![
            Step::Slot(s(1)),
            Step::Split(vec![vec![s(2), s(3)], vec![s(4)]]),
            Step::Slot(s(5)),
        ])
        .unwrap();
        let config = config(&[2, 2], &[2, 2]);
        let muted = Skipped {
            muted: [s(4)].into(),
            ..Skipped::default()
        };
        let routing = chain.routing_with(&config, &facts, &muted);
        let mut want = vec![
            (Terminal::Input, t(1)),
            (t(1), t(2)),
            (t(2), t(3)),
            (t(3), t(5)),
            (t(5), Terminal::Output),
        ];
        want.sort();
        assert_eq!(mains(&routing), want);
        let touches_4 = |at: Terminal| at == t(4);
        assert!(
            !routing
                .audio
                .iter()
                .any(|link| touches_4(link.from.at) || touches_4(link.to.at)),
            "nothing reaches a muted lane, its extra outputs included"
        );
        assert!(!events(&routing).iter().any(|(_, to)| touches_4(*to)));

        // Muting only reaches lanes: a slot of its own keeps playing.
        let serial = Skipped {
            muted: [s(1)].into(),
            ..Skipped::default()
        };
        assert_eq!(
            chain.routing_with(&config, &facts, &serial),
            chain.routing(&config, &facts)
        );

        let around = Skipped {
            around: [s(1), s(3)].into(),
            ..Skipped::default()
        };
        let routing = chain.routing_with(&config, &facts, &around);
        let mut want = vec![
            (Terminal::Input, t(2)),
            (Terminal::Input, t(4)),
            (t(2), t(5)),
            (t(4), t(5)),
            (t(5), Terminal::Output),
        ];
        want.sort();
        assert_eq!(mains(&routing), want);
    }

    #[test]
    fn a_chain_wired_around_entirely_passes_audio_and_events_through() {
        let facts = Facts::default().with(1, &[2], &[2], false);
        let chain = Topology::from_steps(vec![Step::Slot(s(1))]).unwrap();
        let skipped = Skipped {
            around: [s(1)].into(),
            ..Skipped::default()
        };
        let routing = chain.routing_with(&config(&[2], &[2]), &facts, &skipped);
        assert_eq!(mains(&routing), [(Terminal::Input, Terminal::Output)]);
        assert_eq!(events(&routing), [(Terminal::Input, Terminal::Output)]);
    }

    #[test]
    fn the_heads_start_the_chain() {
        assert_eq!(Topology::default().heads(), []);
        let chain = Topology::from_steps(vec![
            Step::Split(vec![vec![s(1), s(2)], vec![s(3)]]),
            Step::Slot(s(4)),
        ])
        .unwrap();
        assert_eq!(chain.heads(), [s(1), s(3)]);
        let serial = Topology::from_steps(vec![Step::Slot(s(4)), Step::Slot(s(1))]).unwrap();
        assert_eq!(serial.heads(), [s(4)]);
    }

    #[test]
    fn an_empty_chain_passes_audio_and_events_through() {
        let routing = Topology::default().routing(&config(&[2], &[2]), &Facts::default());
        assert_eq!(mains(&routing), [(Terminal::Input, Terminal::Output)]);
        assert_eq!(events(&routing), [(Terminal::Input, Terminal::Output)]);
    }
}
