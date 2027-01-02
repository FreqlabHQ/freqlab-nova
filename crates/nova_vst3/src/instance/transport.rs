//! The plugin's transport requests, through the host's `ITransportControl` (SDK 3.8.1;
//! Cubase 15.0.30 and WaveLab 13 offer it), and the transport state its toggles read.
//!
//! VST3 names no start point: `Start` and `Stop` play and stop where the transport is, as
//! `Continue` and `Pause` do, and the host applies its own return-to-start setting.

use std::sync::atomic::Ordering;

use nova_plugin_api::{TransportFlags, TransportRequest};
use vst3::ComPtr;
use vst3::Steinberg::kResultOk;

use super::Instance;
use crate::sdk::transport_action::{
    CYCLE_OFF, CYCLE_ON, LOCATE, PLAYBACK_START, PLAYBACK_STOP, RECORD_OFF,
    RECORD_ON_PLAYBACK_START, SET_CYCLE_END, SET_CYCLE_START,
};
use crate::sdk::{ITransportControl, ITransportControlTrait, TransportPosition};

const PLAYING: u8 = 1;
const LOOPING: u8 = 2;
const RECORDING: u8 = 4;

/// The host's transport as the last block saw it, as bits.
pub(crate) fn transport_bits(flags: TransportFlags) -> u8 {
    [
        (TransportFlags::IS_PLAYING, PLAYING),
        (TransportFlags::IS_LOOP_ACTIVE, LOOPING),
        (TransportFlags::IS_RECORDING, RECORDING),
    ]
    .into_iter()
    .filter(|&(flag, _)| flags.contains(flag))
    .fold(0, |bits, (_, bit)| bits | bit)
}

/// An `ITransportControl` action, with its position in quarter notes when it takes one.
type Action = (i32, Option<f64>);

/// The actions that carry out `request` with the transport in `state` ([`transport_bits`]);
/// none when the transport is already as asked.
fn actions(request: TransportRequest, state: u8) -> Vec<Action> {
    let playing = state & PLAYING != 0;
    let looping = state & LOOPING != 0;
    let recording = state & RECORDING != 0;
    let play = |on: bool| (if on { PLAYBACK_START } else { PLAYBACK_STOP }, None);
    let cycle = |on: bool| (if on { CYCLE_ON } else { CYCLE_OFF }, None);
    let record = |on: bool| {
        let action = if on {
            RECORD_ON_PLAYBACK_START
        } else {
            RECORD_OFF
        };
        (action, None)
    };
    match request {
        TransportRequest::Start => vec![play(true)],
        TransportRequest::Stop => vec![play(false)],
        TransportRequest::Continue if playing => Vec::new(),
        TransportRequest::Continue => vec![play(true)],
        TransportRequest::Pause if !playing => Vec::new(),
        TransportRequest::Pause => vec![play(false)],
        TransportRequest::TogglePlay => vec![play(!playing)],
        TransportRequest::Jump(beats) => vec![(LOCATE, Some(beats))],
        TransportRequest::LoopRegion(start, length) => vec![
            (SET_CYCLE_START, Some(start)),
            (SET_CYCLE_END, Some(start + length)),
        ],
        TransportRequest::ToggleLoop => vec![cycle(!looping)],
        TransportRequest::EnableLoop(on) => vec![cycle(on)],
        TransportRequest::Record(on) => vec![record(on)],
        TransportRequest::ToggleRecord => vec![record(!recording)],
    }
}

impl Instance {
    /// Records the transport the host reported for a block, for the toggles.
    /// `[realtime-safe]`
    pub(crate) fn note_transport(&self, flags: TransportFlags) {
        let bits = transport_bits(flags);
        // Written only when it changes: the usual block leaves the line alone.
        if self.host_transport.load(Ordering::Relaxed) != bits {
            self.host_transport.store(bits, Ordering::Release);
        }
    }

    /// Asks the host's transport to do what `request` says: true when the host took every
    /// action it needs. `[main-thread]`
    pub(crate) fn request_transport(&self, request: TransportRequest) -> bool {
        let Some(control) = self.transport_control() else {
            return false;
        };
        let state = self.host_transport.load(Ordering::Acquire);
        actions(request, state).into_iter().all(|(action, beats)| {
            let mut position = beats.map(TransportPosition::quarter_notes);
            let position = position
                .as_mut()
                .map_or(std::ptr::null_mut(), std::ptr::from_mut);
            // SAFETY: the host's live interface, on the UI thread (the core's contract for
            // `HostGui::request_transport`); `position` is null or lives across the call.
            unsafe {
                control.isActionSupported(action) == kResultOk
                    && control.requestAction(action, position) == kResultOk
            }
        })
    }

    /// The host's `ITransportControl`: from the context it gave `initialize`, as the SDK's
    /// example asks, or from its component handler, which the interface extends.
    fn transport_control(&self) -> Option<ComPtr<ITransportControl>> {
        self.host_application
            .as_ref()
            .and_then(|host| host.cast::<ITransportControl>())
            .or_else(|| {
                self.handler()
                    .and_then(|handler| handler.cast::<ITransportControl>())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_become_the_actions_the_transport_needs() {
        let stopped = 0;
        let playing = PLAYING;
        assert_eq!(
            actions(TransportRequest::Start, playing),
            [(PLAYBACK_START, None)]
        );
        assert_eq!(
            actions(TransportRequest::Stop, stopped),
            [(PLAYBACK_STOP, None)]
        );
        assert!(actions(TransportRequest::Continue, playing).is_empty());
        assert_eq!(
            actions(TransportRequest::Continue, stopped),
            [(PLAYBACK_START, None)]
        );
        assert!(actions(TransportRequest::Pause, stopped).is_empty());
        assert_eq!(
            actions(TransportRequest::TogglePlay, playing),
            [(PLAYBACK_STOP, None)]
        );
        assert_eq!(
            actions(TransportRequest::Jump(8.0), stopped),
            [(LOCATE, Some(8.0))]
        );
        assert_eq!(
            actions(TransportRequest::LoopRegion(4.0, 16.0), stopped),
            [(SET_CYCLE_START, Some(4.0)), (SET_CYCLE_END, Some(20.0))]
        );
        assert_eq!(
            actions(TransportRequest::ToggleLoop, LOOPING),
            [(CYCLE_OFF, None)]
        );
        assert_eq!(
            actions(TransportRequest::EnableLoop(true), LOOPING),
            [(CYCLE_ON, None)]
        );
        assert_eq!(
            actions(TransportRequest::ToggleRecord, stopped),
            [(RECORD_ON_PLAYBACK_START, None)]
        );
        assert_eq!(
            actions(TransportRequest::Record(false), RECORDING),
            [(RECORD_OFF, None)]
        );
    }

    #[test]
    fn the_blocks_transport_reads_as_bits() {
        assert_eq!(transport_bits(TransportFlags::empty()), 0);
        assert_eq!(
            transport_bits(TransportFlags::IS_PLAYING | TransportFlags::IS_RECORDING),
            PLAYING | RECORDING
        );
        assert_eq!(transport_bits(TransportFlags::IS_LOOP_ACTIVE), LOOPING);
    }
}
