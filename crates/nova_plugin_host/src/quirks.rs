//! Plugin behaviours the host works around, one named entry each.
//!
//! Every entry says which plugins behave so, what they do, how the host answers, where
//! the behaviour was seen or is documented, what would let the entry go, and which test
//! holds it in place. Code that works around a plugin goes through an entry here rather
//! than explaining itself in place.

use std::ffi::c_void;

use crate::events::RawEvent;

/// **Plugins built on a C++ framework's CLAP extensions from before October 2022
/// dereference the parameter cookie** in `process` (Odin 2.4.1 crashed on any parameter
/// change). CLAP lets a host send a null cookie, and hosts such as Bitwig and REAPER send
/// the real one, so those builds were never tested against null. The host hands each
/// parameter's cookie from `params.get_info` back in every parameter value and modulation
/// event.
///
/// Source: <https://github.com/free-audio/clap-juce-extensions> (the null-cookie fallback
/// added in October 2022); seen with Odin 2.4.1 in the plugin zoo
/// (`examples/plugin_zoo`). Sending the cookie is also what CLAP recommends, so this
/// stays. Test:
/// `misbehaving::parameter_events_carry_their_cookie_and_stop_processing_comes_as_the_audio_thread`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ParamCookies(Vec<(u32, usize)>);

impl ParamCookies {
    pub(crate) fn new(mut cookies: Vec<(u32, usize)>) -> Self {
        cookies.retain(|&(_, cookie)| cookie != 0);
        cookies.sort_unstable_by_key(|&(id, _)| id);
        Self(cookies)
    }

    /// Fills in the cookie of a parameter value or modulation event (no allocation).
    pub(crate) fn fill(&self, event: &mut RawEvent) {
        let (id, cookie) = match event {
            RawEvent::Param(event) => (event.param_id, &mut event.cookie),
            RawEvent::Mod(event) => (event.param_id, &mut event.cookie),
            _ => return,
        };
        if let Ok(index) = self.0.binary_search_by_key(&id, |&(id, _)| id) {
            *cookie = self.0[index].1 as *mut c_void;
        }
    }
}

/// **Plugins on clap-helpers' strictest checking abort when `stop_processing` comes from
/// a thread their thread-check extension doesn't call the audio thread** (Odin 2 did).
/// `stop_processing` is an audio-thread call, but a host stops a plugin when its
/// processor is dropped, usually on the main thread, once the audio thread is done with
/// it. The dropping thread stands in for the audio thread for the length of the call.
///
/// Source: clap-helpers' `checking-level` maximal (`ensureAudioThread`); seen with Odin 2
/// in the plugin zoo. This is the reading of CLAP's thread rules the reference hosts
/// take, so this stays. Test: as for [`ParamCookies`].
pub(crate) fn as_the_audio_thread<R>(call: impl FnOnce() -> R) -> R {
    let _audio = crate::processor::AudioScope::enter();
    call()
}

/// **Audio Units built by clap-wrapper answer state calls with
/// `kAudioUnitErr_Uninitialized` until they are initialised.** A host restoring a
/// session reads and writes state before it starts audio, so a call that fails this way
/// is made again around an `AudioUnitInitialize`.
///
/// Source: clap-wrapper's `auv2` `SaveState` / `RestoreState`
/// (<https://github.com/free-audio/clap-wrapper>). Remove once wrapped units answer
/// state calls uninitialised. Test: `au::an_au_effect_renders_with_parameters_and_state`
/// (with `NOVA_REQUIRE_WRAPPED_PLUGINS`).
#[cfg(target_os = "macos")]
pub(crate) fn wants_initialising_first(status: i32) -> bool {
    /// `kAudioUnitErr_Uninitialized`.
    const UNINITIALIZED: i32 = -10867;
    status == UNINITIALIZED
}

/// **Audio Units built by clap-wrapper send MIDI event lists only to a host that named
/// its MIDI protocol.** A unit learns the protocol the host reads from
/// `kAudioUnitProperty_HostMIDIProtocol`; a host that sets nothing gets no UMP output
/// from them. Unless the application asked for a protocol, the host names MIDI 1.0.
///
/// Source: clap-wrapper's `auv2` MIDI output (`kAudioUnitProperty_HostMIDIProtocol`).
/// Naming the protocol is what Apple's documentation asks of hosts, so this stays.
/// Test: `au::midi_an_au_sends_comes_out_as_events`
/// (its `midi_output_is_ump` check).
#[cfg(target_os = "macos")]
pub(crate) const PROTOCOL_NAMED_BY_DEFAULT: crate::au::MidiProtocol =
    crate::au::MidiProtocol::Midi1;

/// **VST3s built by clap-wrapper read through the channel pointers of a bus the host
/// switched off.** VST3 lets a host pass no buffers for an inactive bus (some do); the
/// wrapper hands those null pointers on to its CLAP plugin as a port's channels. So a
/// switched-off bus keeps its channel count and gets buffers of the host's own: silent
/// inputs flagged silent, outputs that are thrown away. The buffers live in the VST3 shim
/// (`offStore` in `vst3/shim.cpp`), made at activation when this is set.
///
/// Source: clap-wrapper's VST3 `process` (<https://github.com/free-audio/clap-wrapper>).
/// Remove once wrapped plugins skip inactive buses; the shim's other branch (no buffers
/// for such a bus, as VST3 allows) is what that leaves, and nothing runs it until then.
/// Test: `vst3::buses_are_switched_off_before_activation_and_the_processor_follows`.
#[cfg(feature = "vst3")]
pub(crate) const SWITCHED_OFF_BUSES_GET_BUFFERS: bool = true;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::IN_AUDIO;

    #[test]
    fn a_call_made_as_the_audio_thread_passes_the_thread_check_and_ends_with_the_call() {
        assert!(!IN_AUDIO.with(std::cell::Cell::get));
        assert!(as_the_audio_thread(|| IN_AUDIO.with(std::cell::Cell::get)));
        assert!(!IN_AUDIO.with(std::cell::Cell::get));
    }

    #[test]
    fn cookies_go_back_with_the_parameters_they_came_with() {
        let cookies = ParamCookies::new(vec![(7, 0x1000), (3, 0), (5, 0x2000)]);
        let mut events = nova_graph::EventBuffer::default();
        for param_id in [5, 3, 7] {
            events.push(nova_graph::Event {
                time: 0,
                kind: nova_graph::EventKind::ParamValue {
                    param_id,
                    note: nova_graph::NoteTarget::ALL,
                    value: 0.5,
                },
            });
        }
        let filled: Vec<usize> = events
            .iter()
            .map(|event| {
                let mut raw = crate::events::to_clap(&events, event).unwrap();
                cookies.fill(&mut raw);
                match raw {
                    RawEvent::Param(event) => event.cookie as usize,
                    _ => unreachable!("a parameter event"),
                }
            })
            .collect();
        assert_eq!(filled, vec![0x2000, 0, 0x1000]);
    }
}
