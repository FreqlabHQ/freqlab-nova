//! The host's transport as the plug-in sees it at a block's start.
//!
//! Positions come from where the plug-in's output is heard, not where the host's playhead
//! is: while playing, the beat position is the host's tick position at the block's
//! timeline sample (`GetCustomTickPosition`), which delay compensation has moved; the
//! current tick position (`GetCurrentTickPosition`) hasn't been, so it runs early by the
//! compensation. While stopped, the position is the edit selection's start, where
//! playback will begin.

use nova_plugin_api::{TransportEvent, TransportFlags};

use crate::com::HostPtr;
use crate::sys::{AAX_IACFTransport_V2Vtbl, AAX_IACFTransportVtbl, AAX_SUCCESS};

/// What the plug-in reads of a transport; `None` where the host can't say.
pub(crate) trait TransportReads {
    fn tempo(&self) -> Option<f64>;
    fn meter(&self) -> Option<(i32, i32)>;
    fn is_playing(&self) -> bool;
    fn ticks_per_quarter(&self) -> Option<u32>;
    /// The playhead in ticks, as the host's playhead has it.
    fn current_ticks(&self) -> Option<i64>;
    /// The position in ticks of timeline sample `sample`.
    fn ticks_at(&self, sample: i64) -> Option<i64>;
    /// The loop in ticks, when looping.
    fn loop_ticks(&self) -> Option<(i64, i64)>;
    /// The block's sample on the timeline.
    fn native_sample(&self) -> Option<i64>;
    /// Where the edit selection starts, in samples.
    fn selection_start(&self) -> Option<i64>;
}

/// The transport at a block's start.
pub(crate) fn transport_event(
    host: &impl TransportReads,
    sample_rate: f64,
    recording: bool,
) -> TransportEvent {
    let mut event = TransportEvent::default();
    if let Some(tempo) = host.tempo().filter(|&tempo| tempo > 0.0) {
        event.tempo = tempo;
        event.flags |= TransportFlags::HAS_TEMPO;
    }
    if let Some((numerator, denominator)) = host.meter()
        && numerator > 0
        && denominator > 0
    {
        event.tsig_num = u16::try_from(numerator).unwrap_or(u16::MAX);
        event.tsig_denom = u16::try_from(denominator).unwrap_or(u16::MAX);
        event.flags |= TransportFlags::HAS_TIME_SIGNATURE;
    }
    let playing = host.is_playing();
    if playing {
        event.flags |= TransportFlags::IS_PLAYING;
    }
    // The transport interface doesn't say; the host's notifications do.
    if recording {
        event.flags |= TransportFlags::IS_RECORDING;
    }
    let sample =
        crate::quirks::timeline_sample(playing, || host.native_sample(), || host.selection_start());
    if let Some(per_quarter) = host.ticks_per_quarter().filter(|&ticks| ticks > 0) {
        let ticks = sample
            .and_then(|sample| host.ticks_at(sample))
            .or_else(|| host.current_ticks());
        if let Some(ticks) = ticks {
            let per_quarter = f64::from(per_quarter);
            event.song_position_beats = ticks as f64 / per_quarter;
            event.flags |= TransportFlags::HAS_BEATS_TIMELINE;
            if let Some((start, end)) = host.loop_ticks() {
                event.loop_start_beats = start as f64 / per_quarter;
                event.loop_end_beats = end as f64 / per_quarter;
                event.flags |= TransportFlags::IS_LOOP_ACTIVE;
            }
        }
    }
    if let Some(sample) = sample
        && sample_rate > 0.0
    {
        event.song_position_seconds = sample as f64 / sample_rate;
        event.flags |= TransportFlags::HAS_SECONDS_TIMELINE;
    }
    event
}

/// The host's transport: the first version, and the second when the host has it (the
/// edit selection).
pub(crate) struct HostTransport {
    pub(crate) v1: HostPtr<AAX_IACFTransportVtbl>,
    pub(crate) v2: Option<HostPtr<AAX_IACFTransport_V2Vtbl>>,
}

/// Reads one value through `call`, which gets an out pointer; `None` unless it succeeds.
fn read<T: Default>(call: impl FnOnce(*mut T) -> i32) -> Option<T> {
    let mut value = T::default();
    (call(&mut value) == AAX_SUCCESS).then_some(value)
}

// Every call below is on a live host object `HostPtr` keeps alive, with out pointers to
// locals valid for the call; AAX transports answer these from the algorithm's thread.
impl TransportReads for HostTransport {
    fn tempo(&self) -> Option<f64> {
        // SAFETY: as above.
        read(|out| unsafe { (self.v1.vtbl().GetCurrentTempo)(self.v1.as_ptr(), out) })
    }

    fn meter(&self) -> Option<(i32, i32)> {
        let (mut numerator, mut denominator) = (0, 0);
        // SAFETY: as above.
        let result = unsafe {
            (self.v1.vtbl().GetCurrentMeter)(self.v1.as_ptr(), &mut numerator, &mut denominator)
        };
        (result == AAX_SUCCESS).then_some((numerator, denominator))
    }

    fn is_playing(&self) -> bool {
        // SAFETY: as above.
        read(|out| unsafe { (self.v1.vtbl().IsTransportPlaying)(self.v1.as_ptr(), out) })
            .unwrap_or(false)
    }

    fn ticks_per_quarter(&self) -> Option<u32> {
        // SAFETY: as above.
        read(|out| unsafe { (self.v1.vtbl().GetTicksPerQuarter)(self.v1.as_ptr(), out) })
    }

    fn current_ticks(&self) -> Option<i64> {
        // SAFETY: as above.
        read(|out| unsafe { (self.v1.vtbl().GetCurrentTickPosition)(self.v1.as_ptr(), out) })
    }

    fn ticks_at(&self, sample: i64) -> Option<i64> {
        // SAFETY: as above.
        read(|out| unsafe { (self.v1.vtbl().GetCustomTickPosition)(self.v1.as_ptr(), out, sample) })
    }

    fn loop_ticks(&self) -> Option<(i64, i64)> {
        let (mut looping, mut start, mut end) = (false, 0, 0);
        // SAFETY: as above.
        let result = unsafe {
            (self.v1.vtbl().GetCurrentLoopPosition)(
                self.v1.as_ptr(),
                &mut looping,
                &mut start,
                &mut end,
            )
        };
        (result == AAX_SUCCESS && looping).then_some((start, end))
    }

    fn native_sample(&self) -> Option<i64> {
        // SAFETY: as above.
        read(|out| unsafe {
            (self.v1.vtbl().GetCurrentNativeSampleLocation)(self.v1.as_ptr(), out)
        })
    }

    fn selection_start(&self) -> Option<i64> {
        let v2 = self.v2.as_ref()?;
        // SAFETY: as above.
        read(|out| unsafe { (v2.vtbl().GetTimelineSelectionStartPosition)(v2.as_ptr(), out) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transport at 120 BPM in 4/4, 960 ticks a quarter, 48 kHz: one quarter is 24000
    /// samples. Its own playhead runs `early` samples ahead of the compensated position.
    struct Fake {
        playing: bool,
        sample: i64,
        early: i64,
        selection: Option<i64>,
        custom_ticks: bool,
    }

    const SAMPLES_PER_QUARTER: i64 = 24_000;

    impl TransportReads for Fake {
        fn tempo(&self) -> Option<f64> {
            Some(120.0)
        }
        fn meter(&self) -> Option<(i32, i32)> {
            Some((4, 4))
        }
        fn is_playing(&self) -> bool {
            self.playing
        }
        fn ticks_per_quarter(&self) -> Option<u32> {
            Some(960)
        }
        fn current_ticks(&self) -> Option<i64> {
            Some((self.sample + self.early) * 960 / SAMPLES_PER_QUARTER)
        }
        fn ticks_at(&self, sample: i64) -> Option<i64> {
            self.custom_ticks
                .then_some(sample * 960 / SAMPLES_PER_QUARTER)
        }
        fn loop_ticks(&self) -> Option<(i64, i64)> {
            None
        }
        fn native_sample(&self) -> Option<i64> {
            Some(self.sample)
        }
        fn selection_start(&self) -> Option<i64> {
            self.selection
        }
    }

    #[test]
    fn while_playing_the_beat_position_is_the_compensated_one() {
        let host = Fake {
            playing: true,
            sample: 2 * SAMPLES_PER_QUARTER,
            early: 4800,
            selection: Some(0),
            custom_ticks: true,
        };
        let event = transport_event(&host, 48_000.0, false);
        assert!(event.flags.contains(TransportFlags::IS_PLAYING));
        assert_eq!(event.song_position_beats, 2.0, "not the early playhead");
        assert_eq!(event.song_position_seconds, 1.0);
    }

    #[test]
    fn while_stopped_the_position_is_the_selection_start() {
        let host = Fake {
            playing: false,
            sample: 5 * SAMPLES_PER_QUARTER,
            early: 0,
            selection: Some(SAMPLES_PER_QUARTER),
            custom_ticks: true,
        };
        let event = transport_event(&host, 48_000.0, true);
        assert!(!event.flags.contains(TransportFlags::IS_PLAYING));
        assert!(event.flags.contains(TransportFlags::IS_RECORDING));
        assert_eq!(event.song_position_beats, 1.0);
        assert_eq!(event.song_position_seconds, 0.5);
    }

    #[test]
    fn a_host_without_the_compensated_position_falls_back_to_its_playhead() {
        let host = Fake {
            playing: true,
            sample: SAMPLES_PER_QUARTER,
            early: 0,
            selection: None,
            custom_ticks: false,
        };
        let event = transport_event(&host, 48_000.0, false);
        assert_eq!(event.song_position_beats, 1.0);
        assert!(event.flags.contains(TransportFlags::HAS_TIME_SIGNATURE));
        assert_eq!((event.tsig_num, event.tsig_denom), (4, 4));
    }
}
