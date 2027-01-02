//! The port indices of a Nova plugin built as LV2, worked out one way for the Turtle a
//! build writes and the binary that runs it.
//!
//! Hosts store automation by port index, so indices never move once a plugin ships:
//!
//! - five fixed ports first: the event input and output, the latency, the enabled switch
//!   (the plugin's bypass, inverted) and the free-wheeling flag;
//! - then one control port per parameter, in the order each was first released
//!   (params.lock), a removed parameter keeping its place as an unused port; the bypass
//!   parameter has none of its own, being the enabled port;
//! - then the audio ports, a channel each: every input port's channels, then every
//!   output port's.

/// The event input: MIDI, transport positions.
pub const CONTROL: u32 = 0;
/// The event output: MIDI, state changes.
pub const NOTIFY: u32 = 1;
/// The latency the plugin reports, in frames.
pub const LATENCY: u32 = 2;
/// 1 to process, 0 to bypass.
pub const ENABLED: u32 = 3;
/// 1 while the host renders faster than real time.
pub const FREE_WHEELING: u32 = 4;
/// The first parameter's port.
pub const FIRST_PARAM: u32 = 5;

/// The smallest buffer each event port asks for (`rsz:minimumSize`): the longest SysEx
/// message Nova passes, with room for the events around it.
pub const EVENT_PORT_BYTES: u32 = 64 * 1024 + 8 * 1024;

/// What a parameter in the release order is, for its port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamPort {
    /// A parameter the host sets: a control input.
    Input,
    /// A read-only parameter the plugin writes: a control output.
    Output,
    /// The bypass parameter: the enabled port, no port of its own.
    Bypass,
    /// A parameter the plugin no longer has: an unused control input.
    Retired,
}

/// Every port of one plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Each parameter in release order with its port (`None` for the bypass).
    pub params: Vec<(ParamPort, Option<u32>)>,
    /// Each audio input port's first port index and channel count.
    pub inputs: Vec<(u32, u32)>,
    /// Each audio output port's first port index and channel count.
    pub outputs: Vec<(u32, u32)>,
    /// How many ports there are.
    pub count: u32,
}

impl Layout {
    /// The layout of a plugin whose parameters, in release order, are `params`, and whose
    /// audio ports have `inputs` and `outputs` channels, in port order.
    pub fn new(
        params: impl IntoIterator<Item = ParamPort>,
        inputs: &[u32],
        outputs: &[u32],
    ) -> Self {
        let mut next = FIRST_PARAM;
        let params = params
            .into_iter()
            .map(|port| {
                if port == ParamPort::Bypass {
                    return (port, None);
                }
                let index = next;
                next += 1;
                (port, Some(index))
            })
            .collect();
        let mut audio = |channels: &[u32]| -> Vec<(u32, u32)> {
            channels
                .iter()
                .map(|&count| {
                    let first = next;
                    next += count;
                    (first, count)
                })
                .collect()
        };
        let inputs = audio(inputs);
        let outputs = audio(outputs);
        Self {
            params,
            inputs,
            outputs,
            count: next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_come_after_the_fixed_ports_and_audio_after_them() {
        let layout = Layout::new(
            [
                ParamPort::Input,
                ParamPort::Bypass,
                ParamPort::Retired,
                ParamPort::Output,
            ],
            &[2, 1],
            &[2],
        );
        assert_eq!(
            layout.params,
            [
                (ParamPort::Input, Some(5)),
                (ParamPort::Bypass, None),
                (ParamPort::Retired, Some(6)),
                (ParamPort::Output, Some(7)),
            ]
        );
        assert_eq!(layout.inputs, [(8, 2), (10, 1)]);
        assert_eq!(layout.outputs, [(11, 2)]);
        assert_eq!(layout.count, 13);
    }
}
