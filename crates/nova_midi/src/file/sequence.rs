//! Editing one track's events: sorted inserts, merging another sequence in with a time
//! offset and window, extracting and deleting a channel's messages or the SysEx, shifting,
//! searching by time, and the controller state at a time (what a player sends when it
//! starts mid-sequence). Every function keeps the events in tick order, equal ticks in the
//! order they were added.

use std::ops::Range;

use super::{TimedEvent, TrackEvent};
use crate::rpn::{Selected, Selection, parameter_number};
use crate::state::{RESET_CONTROLLERS, default_controller_7bit};

/// Inserts `event` after every event at or before its tick (so events at one tick keep
/// the order they were added in); returns its index.
pub fn insert(track: &mut Vec<TimedEvent>, event: TimedEvent) -> usize {
    let index = track.partition_point(|existing| existing.tick <= event.tick);
    track.insert(index, event);
    index
}

/// Sorts by tick, keeping the order of equal ticks.
pub fn sort(track: &mut [TimedEvent]) {
    track.sort_by_key(|event| event.tick);
}

/// Adds `other`'s events, each moved by `offset` ticks, keeping those that land in
/// `window`. Events moved before tick 0 are dropped. Returns how many were added.
pub fn merge(
    track: &mut Vec<TimedEvent>,
    other: &[TimedEvent],
    offset: i64,
    window: Range<u64>,
) -> usize {
    let before = track.len();
    for event in other {
        let Some(tick) = event.tick.checked_add_signed(offset) else {
            continue;
        };
        if window.contains(&tick) {
            track.push(TimedEvent {
                tick,
                event: event.event.clone(),
            });
        }
    }
    let added = track.len() - before;
    if added > 0 {
        sort(track);
    }
    added
}

/// Moves every event by `delta` ticks; events that would go before 0 land at 0.
pub fn shift(track: &mut [TimedEvent], delta: i64) {
    for event in track.iter_mut() {
        event.tick = event.tick.saturating_add_signed(delta);
    }
}

/// The channel (0..=15) of a channel message.
fn channel_of(event: &TrackEvent) -> Option<u8> {
    match event {
        TrackEvent::Midi([status, ..]) if (0x80..0xf0).contains(status) => Some(status & 0x0f),
        _ => None,
    }
}

fn is_meta(event: &TrackEvent) -> bool {
    !matches!(
        event,
        TrackEvent::Midi(_) | TrackEvent::SysEx(_) | TrackEvent::SysExEscape(_)
    )
}

/// The messages for `channel` (0..=15), and with `include_meta` the meta events (tempo,
/// names, markers...) too.
pub fn extract_channel(track: &[TimedEvent], channel: u8, include_meta: bool) -> Vec<TimedEvent> {
    track
        .iter()
        .filter(|event| {
            channel_of(&event.event) == Some(channel & 0x0f)
                || (include_meta && is_meta(&event.event))
        })
        .cloned()
        .collect()
}

/// The SysEx messages (F0 and F7 escape events).
pub fn extract_sysex(track: &[TimedEvent]) -> Vec<TimedEvent> {
    track
        .iter()
        .filter(|event| {
            matches!(
                event.event,
                TrackEvent::SysEx(_) | TrackEvent::SysExEscape(_)
            )
        })
        .cloned()
        .collect()
}

/// Deletes the messages for `channel` (0..=15).
pub fn remove_channel(track: &mut Vec<TimedEvent>, channel: u8) {
    track.retain(|event| channel_of(&event.event) != Some(channel & 0x0f));
}

/// Deletes the SysEx messages.
pub fn remove_sysex(track: &mut Vec<TimedEvent>) {
    track.retain(|event| {
        !matches!(
            event.event,
            TrackEvent::SysEx(_) | TrackEvent::SysExEscape(_)
        )
    });
}

/// The first event's tick.
pub fn start_tick(track: &[TimedEvent]) -> Option<u64> {
    track.first().map(|event| event.tick)
}

/// The last event's tick.
pub fn end_tick(track: &[TimedEvent]) -> Option<u64> {
    track.last().map(|event| event.tick)
}

/// The index of the first event at or after `tick` (`track.len()` when there is none).
pub fn index_at(track: &[TimedEvent], tick: u64) -> usize {
    track.partition_point(|event| event.tick < tick)
}

/// The events in `range` of ticks.
pub fn events_in(track: &[TimedEvent], range: Range<u64>) -> &[TimedEvent] {
    let start = index_at(track, range.start);
    let end = index_at(track, range.end).max(start);
    &track[start..end]
}

/// A parameter that was set, and the data entry it was left with.
struct ParameterValue {
    parameter: Selected,
    msb: u8,
    lsb: Option<u8>,
}

/// The messages that put a receiver of `channel` (0..=15) in the state the track leaves
/// it in at `tick` (events at `tick` included): pitch bend, every controller's last value,
/// bank select and program change, then each (N)RPN that was set (selection and data
/// entry, read by the [crate's (N)RPN rules](crate::rpn)) and the parameter selection as
/// it stood. Data increment and decrement (CC 96/97) and the channel mode messages
/// (CC 120..=127) aren't replayed; a Reset All Controllers the track sent is replayed as
/// what it does (RP-015): the controllers it puts back at their defaults, pitch bend
/// centred and no parameter selected.
pub fn controller_state(track: &[TimedEvent], channel: u8, tick: u64) -> Vec<[u8; 3]> {
    let channel = channel & 0x0f;
    let status = 0xb0 | channel;
    let mut controllers: [Option<u8>; 128] = [None; 128];
    let mut bend: Option<[u8; 3]> = None;
    let mut program: Option<u8> = None;
    let mut bank: [Option<u8>; 2] = [None; 2];
    let mut selection = Selection::default();
    let mut parameters: Vec<ParameterValue> = Vec::new();
    for event in &track[..index_at(track, tick.saturating_add(1))] {
        let TrackEvent::Midi(bytes) = event.event else {
            continue;
        };
        if bytes[0] & 0x0f != channel {
            continue;
        }
        match bytes[0] & 0xf0 {
            0xe0 => bend = Some(bytes),
            0xc0 => program = Some(bytes[1] & 0x7f),
            0xb0 => {
                let (controller, value) = (bytes[1] & 0x7f, bytes[2] & 0x7f);
                match controller {
                    0 => bank[0] = Some(value),
                    32 => bank[1] = Some(value),
                    98..=101 => {
                        selection.select(controller, value);
                    }
                    6 | 38 => {
                        // Data entry with nothing selected goes nowhere.
                        let Some(parameter) = selection.selected() else {
                            continue;
                        };
                        let index = parameters
                            .iter()
                            .position(|entry| entry.parameter == parameter)
                            .unwrap_or_else(|| {
                                parameters.push(ParameterValue {
                                    parameter,
                                    msb: 0,
                                    lsb: None,
                                });
                                parameters.len() - 1
                            });
                        let entry = &mut parameters[index];
                        if controller == 6 {
                            // A new MSB clears the LSB, as receivers do.
                            entry.msb = value;
                            entry.lsb = None;
                        } else {
                            entry.lsb = Some(value);
                        }
                    }
                    121 => {
                        for controller in RESET_CONTROLLERS {
                            controllers[usize::from(controller)] =
                                Some(default_controller_7bit(controller));
                        }
                        bend = Some([0xe0 | channel, 0, 0x40]);
                        selection.reset();
                    }
                    96 | 97 | 120..=127 => {}
                    _ => controllers[usize::from(controller)] = Some(value),
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    out.extend(bend);
    for (controller, value) in controllers.iter().enumerate() {
        if let Some(value) = value {
            out.push([status, controller as u8, *value]);
        }
    }
    if program.is_some() {
        if let Some(msb) = bank[0] {
            out.push([status, 0, msb]);
        }
        if let Some(lsb) = bank[1] {
            out.push([status, 32, lsb]);
        }
    }
    if let Some(program) = program {
        out.push([0xc0 | channel, program, 0]);
    }
    for entry in &parameters {
        let Selected { registered, number } = entry.parameter;
        let value = (u16::from(entry.msb) << 7) | u16::from(entry.lsb.unwrap_or(0));
        let messages = parameter_number(channel, registered, number, value);
        // The data entry LSB only if the track sent one.
        let count = if entry.lsb.is_some() { 4 } else { 3 };
        out.extend_from_slice(&messages[..count]);
    }
    // The selection the track leaves standing, unless the last parameter replayed is it.
    let standing = selection.selected();
    if standing.is_none() || standing != parameters.last().map(|entry| entry.parameter) {
        out.extend(selection.selectors(channel));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn midi(tick: u64, bytes: [u8; 3]) -> TimedEvent {
        TimedEvent {
            tick,
            event: TrackEvent::Midi(bytes),
        }
    }

    #[test]
    fn inserts_merges_and_shifts_in_order() {
        let mut track = vec![midi(0, [0x90, 60, 1]), midi(10, [0x80, 60, 0])];
        assert_eq!(
            insert(&mut track, midi(10, [0x90, 62, 1])),
            2,
            "after equals"
        );
        assert_eq!(insert(&mut track, midi(5, [0x90, 64, 1])), 1);
        let other = vec![
            midi(0, [0x91, 1, 1]),
            midi(4, [0x91, 2, 1]),
            midi(20, [0x91, 3, 1]),
        ];
        // Moved by 3: 3, 7 and 23; the window keeps 3..20.
        assert_eq!(merge(&mut track, &other, 3, 0..20), 2);
        let ticks: Vec<u64> = track.iter().map(|event| event.tick).collect();
        assert_eq!(ticks, [0, 3, 5, 7, 10, 10]);
        assert_eq!(
            merge(&mut track, &other, -2, 0..100),
            2,
            "the event moved below 0 is dropped"
        );
        shift(&mut track, -4);
        assert_eq!(start_tick(&track), Some(0));
        assert_eq!(end_tick(&track), Some(14));
        assert_eq!(
            index_at(&track, 3),
            track.iter().position(|e| e.tick >= 3).unwrap()
        );
        assert_eq!(index_at(&track, 1000), track.len());
        assert!(
            events_in(&track, 3..7)
                .iter()
                .all(|e| (3..7).contains(&e.tick))
        );
        #[expect(
            clippy::reversed_empty_ranges,
            reason = "a backwards range is the case under test"
        )]
        let backwards = 7..3;
        assert!(events_in(&track, backwards).is_empty());
    }

    #[test]
    fn channels_and_sysex_are_extracted_and_deleted() {
        let mut track = vec![
            midi(0, [0x90, 60, 1]),
            midi(0, [0x91, 60, 1]),
            TimedEvent {
                tick: 1,
                event: TrackEvent::Tempo(500_000),
            },
            TimedEvent {
                tick: 2,
                event: TrackEvent::SysEx(vec![0xf0, 0x7e, 0xf7]),
            },
            midi(3, [0xf8, 0, 0]),
        ];
        assert_eq!(extract_channel(&track, 1, false).len(), 1);
        assert_eq!(extract_channel(&track, 1, true).len(), 2, "with the tempo");
        assert_eq!(extract_sysex(&track).len(), 1);
        remove_channel(&mut track, 0);
        remove_sysex(&mut track);
        assert_eq!(track.len(), 3, "channel 2, the tempo, the clock");
        assert!(extract_channel(&track, 0, false).is_empty());
    }

    #[test]
    fn controller_state_at_a_time() {
        let track = vec![
            midi(0, [0xb2, 7, 100]),
            midi(0, [0xb2, 0, 1]),
            midi(0, [0xb2, 32, 2]),
            midi(1, [0xc2, 5, 0]),
            midi(2, [0xe2, 0, 0x50]),
            midi(3, [0xb2, 7, 90]),
            // RPN 0 (bend range) = 12 semitones, then an NRPN selection left standing.
            midi(4, [0xb2, 101, 0]),
            midi(4, [0xb2, 100, 0]),
            midi(4, [0xb2, 6, 12]),
            midi(5, [0xb2, 99, 1]),
            midi(5, [0xb2, 98, 2]),
            midi(6, [0xb3, 7, 1]), // another channel
            midi(9, [0xb2, 7, 10]),
        ];
        let state = controller_state(&track, 2, 8);
        assert_eq!(
            state,
            [
                [0xe2, 0, 0x50],
                [0xb2, 7, 90],
                [0xb2, 0, 1],
                [0xb2, 32, 2],
                [0xc2, 5, 0],
                [0xb2, 101, 0],
                [0xb2, 100, 0],
                [0xb2, 6, 12],
                [0xb2, 99, 1],
                [0xb2, 98, 2],
            ]
        );
        assert_eq!(
            controller_state(&track, 2, 0),
            [[0xb2, 7, 100]],
            "bank without a program"
        );
        assert!(controller_state(&track, 5, 100).is_empty());
        // The null function left standing is replayed; half a selection is replayed as the
        // half it is, and its data entry goes nowhere.
        let track = vec![
            midi(0, [0xb0, 101, 127]),
            midi(0, [0xb0, 100, 127]),
            midi(1, [0xb0, 6, 5]),
            midi(2, [0xb1, 99, 4]),
            midi(3, [0xb1, 6, 5]),
        ];
        assert_eq!(
            controller_state(&track, 0, 9),
            [[0xb0, 101, 127], [0xb0, 100, 127]]
        );
        assert_eq!(controller_state(&track, 1, 9), [[0xb1, 99, 4]]);
    }

    #[test]
    fn a_reset_all_controllers_is_chased_as_what_it_resets() {
        let track = vec![
            midi(0, [0xb0, 7, 90]),
            midi(0, [0xb0, 64, 127]),
            midi(0, [0xe0, 0, 0x10]),
            midi(0, [0xb0, 101, 0]),
            midi(0, [0xb0, 100, 0]),
            midi(0, [0xb0, 6, 12]),
            midi(1, [0xb0, 123, 0]),
            midi(1, [0xb0, 121, 0]),
            midi(2, [0xb0, 1, 90]),
            midi(2, [0xb0, 11, 70]),
        ];
        // The reset is not replayed as itself, nor is All Notes Off: the controllers it
        // puts back go out at their defaults (those set since, at their values), with
        // the bend centred, the pitch-bend range it leaves alone, and no parameter
        // selected. Volume is untouched.
        assert_eq!(
            controller_state(&track, 0, 9),
            [
                [0xe0, 0, 0x40],
                [0xb0, 1, 90],
                [0xb0, 2, 0],
                [0xb0, 4, 0],
                [0xb0, 5, 0],
                [0xb0, 7, 90],
                [0xb0, 11, 70],
                [0xb0, 64, 0],
                [0xb0, 65, 0],
                [0xb0, 66, 0],
                [0xb0, 67, 0],
                [0xb0, 68, 0],
                [0xb0, 69, 0],
                [0xb0, 101, 0],
                [0xb0, 100, 0],
                [0xb0, 6, 12],
                [0xb0, 101, 127],
                [0xb0, 100, 127],
            ]
        );
        // Before the reset, the track's own values stand.
        assert_eq!(
            controller_state(&track, 0, 0),
            [
                [0xe0, 0, 0x10],
                [0xb0, 7, 90],
                [0xb0, 64, 127],
                [0xb0, 101, 0],
                [0xb0, 100, 0],
                [0xb0, 6, 12],
            ]
        );
    }
}
