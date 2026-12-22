use std::any::Any;
#[cfg(feature = "raw-forwarding")]
use std::{ffi::c_void, marker::PhantomData, rc::Rc};

use super::events::{EventLists, TransportEvent};
use super::process_buffer::AudioProcessBuffer;
use crate::PluginResult;

/// The processor while the plugin is active (between `activate` and `deactivate`).
///
/// State passed in must be either an immutable snapshot copied at activate time, or
/// atomic/lock-free shared state the audio thread never waits on.
pub trait ActiveProcessor: Send {
    /// Converts to `Any` so `deactivate` can recover owned state. `[non-realtime]`
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;

    /// Clears delay lines, voices and other running state (CLAP `reset`, AU
    /// `AudioUnitReset`, VST3 `setProcessing(false)`). Some AU hosts call it on the render
    /// thread. `[realtime-safe]`
    fn reset(&mut self) {}

    /// Processing pauses (CLAP `stop_processing`, VST3 `setProcessing(false)`). Called on
    /// the audio thread where the format says so. `[realtime-safe]`
    fn stop_processing(&mut self) {}

    /// One block of audio and events. `[realtime-safe]`
    ///
    /// # Errors
    ///
    /// When the block can't be processed at all (buffers in a sample type or layout the
    /// plugin wasn't activated for). The backend logs it without blocking: CLAP returns
    /// `CLAP_PROCESS_ERROR`, VST3 and AU pass on the outputs as the plugin left them.
    /// Not for anything the audio can carry on through.
    fn process(&mut self, context: ProcessContext<'_>) -> PluginResult<ProcessStatus>;

    /// Parameter changes outside `process` while active (CLAP `params.flush`, VST3
    /// `process` with no samples). `[realtime-safe]`
    ///
    /// # Errors
    ///
    /// When an event can't be applied. The backend logs it and carries on; no format has
    /// a way to tell the host.
    fn flush_params(&mut self, context: ParamFlushContext<'_>) -> PluginResult<()>;
}

/// Processing state while the plugin is inactive.
pub trait InactiveProcessor: Send {
    /// Converts to `Any` so `activate` can recover owned state. `[non-realtime]`
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;

    /// Parameter changes while inactive (CLAP `params.flush`, VST3 `process` with no
    /// samples, AU `SetParameter` before `Initialize`). `[non-realtime]`
    ///
    /// # Errors
    ///
    /// When an event can't be applied. The backend logs it and carries on; no format has
    /// a way to tell the host.
    fn flush_params(&mut self, context: ParamFlushContext<'_>) -> PluginResult<()>;
}

/// One `process` call: the audio, the events and the transport, valid for the call only.
///
/// Built with [`ProcessContext::new`]; the fields are public for a processor to take
/// apart. A feature may add to what a call carries, never to how one is built.
#[non_exhaustive]
#[derive(Debug)]
pub struct ProcessContext<'a> {
    /// Samples per channel; 0 for a call that only carries events.
    pub frames_count: u32,
    /// The call's audio ports.
    pub audio: AudioProcessBuffer<'a>,
    /// The events arriving with the block and the list the plugin answers into.
    pub events: EventLists<'a>,
    /// The transport at the block's start; `None` when the host gives none.
    pub transport: Option<TransportEvent>,
    #[cfg(feature = "raw-forwarding")]
    raw: RawProcessContext<'a>,
}

/// One `flush_params` call: parameter events in and out, without audio.
///
/// Built with [`ParamFlushContext::new`].
#[non_exhaustive]
#[derive(Debug)]
pub struct ParamFlushContext<'a> {
    /// The parameter events arriving and the list the plugin answers into.
    pub events: EventLists<'a>,
    #[cfg(feature = "raw-forwarding")]
    raw: RawParamFlushContext<'a>,
}

impl<'a> ProcessContext<'a> {
    /// A call with nothing of the format's own to forward: what a translating backend
    /// passes, whichever features are on.
    pub fn new(
        frames_count: u32,
        audio: AudioProcessBuffer<'a>,
        events: EventLists<'a>,
        transport: Option<TransportEvent>,
    ) -> Self {
        Self {
            frames_count,
            audio,
            events,
            transport,
            #[cfg(feature = "raw-forwarding")]
            raw: RawProcessContext::NONE,
        }
    }
}

impl<'a> ParamFlushContext<'a> {
    /// A flush with nothing of the format's own to forward (see [`ProcessContext::new`]).
    pub fn new(events: EventLists<'a>) -> Self {
        Self {
            events,
            #[cfg(feature = "raw-forwarding")]
            raw: RawParamFlushContext::NONE,
        }
    }
}

/// What the plugin tells the host after a block about whether to keep calling it
/// (CLAP's process status; other backends map it to their silence and tail reporting).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStatus {
    /// Keep processing whatever the signal does.
    Continue,
    /// Keep processing unless the output is silent.
    ContinueIfNotQuiet,
    /// The input may go silent, but keep processing for the plugin's reported tail.
    Tail,
    /// Nothing more will come out until there is new input or an event.
    Sleep,
}

#[cfg(feature = "raw-forwarding")]
impl<'a> ProcessContext<'a> {
    /// This call with the backend's own process data attached.
    #[must_use]
    pub fn with_raw(mut self, raw: RawProcessContext<'a>) -> Self {
        self.raw = raw;
        self
    }

    /// The backend's own process data, untranslated: for plugins that forward it
    /// synchronously to another plugin of the same format without re-encoding events or
    /// buffers. Do not keep it beyond the call.
    pub fn raw_forwarding(&self) -> RawProcessContext<'a> {
        self.raw
    }
}

#[cfg(feature = "raw-forwarding")]
impl<'a> ParamFlushContext<'a> {
    /// This flush with the backend's own event lists attached.
    #[must_use]
    pub fn with_raw(mut self, raw: RawParamFlushContext<'a>) -> Self {
        self.raw = raw;
        self
    }

    /// The backend's own event lists for this flush, untranslated (see
    /// [`ProcessContext::raw_forwarding`]).
    pub fn raw_forwarding(&self) -> RawParamFlushContext<'a> {
        self.raw
    }
}

/// The format's process data for one call: CLAP's `*const clap_process`; null from
/// backends that have nothing to forward.
#[cfg(feature = "raw-forwarding")]
#[derive(Debug, Clone, Copy)]
pub struct RawProcessContext<'a> {
    process: *const c_void,
    _marker: PhantomData<(&'a (), Rc<()>)>,
}

#[cfg(feature = "raw-forwarding")]
impl RawProcessContext<'_> {
    /// Nothing to forward.
    pub const NONE: Self = Self {
        process: std::ptr::null(),
        _marker: PhantomData,
    };

    /// Wraps the format's process data for the call.
    ///
    /// # Safety
    ///
    /// `process` must stay valid for the lifetime and only be forwarded synchronously.
    pub unsafe fn new(process: *const c_void) -> Self {
        Self {
            process,
            _marker: PhantomData,
        }
    }

    /// The format's process data, or null.
    pub fn as_ptr(self) -> *const c_void {
        self.process
    }
}

/// The format's event lists for one flush: CLAP's `*const clap_input_events` and
/// `*const clap_output_events`; null from backends that have nothing to forward.
#[cfg(feature = "raw-forwarding")]
#[derive(Debug, Clone, Copy)]
pub struct RawParamFlushContext<'a> {
    input_events: *const c_void,
    output_events: *const c_void,
    _marker: PhantomData<(&'a (), Rc<()>)>,
}

#[cfg(feature = "raw-forwarding")]
impl RawParamFlushContext<'_> {
    /// Nothing to forward.
    pub const NONE: Self = Self {
        input_events: std::ptr::null(),
        output_events: std::ptr::null(),
        _marker: PhantomData,
    };

    /// Wraps the format's event lists for the flush.
    ///
    /// # Safety
    ///
    /// Both pointers must stay valid for the lifetime, `output_events` exclusively
    /// writable, and both only forwarded synchronously.
    pub unsafe fn new(input_events: *const c_void, output_events: *const c_void) -> Self {
        Self {
            input_events,
            output_events,
            _marker: PhantomData,
        }
    }

    /// The format's input event list, or null.
    pub fn input_events(self) -> *const c_void {
        self.input_events
    }

    /// The format's output event list, or null.
    pub fn output_events(self) -> *const c_void {
        self.output_events
    }
}

#[cfg(all(test, feature = "raw-forwarding"))]
mod tests {
    use super::*;
    use crate::{EventBuffer, InputEvents, OutputEvents};

    fn lists(output: &mut EventBuffer) -> EventLists<'_> {
        EventLists {
            input: InputEvents::empty(),
            output: OutputEvents::from_buffer(output),
        }
    }

    #[test]
    fn a_flush_forwards_what_the_backend_attached_and_nothing_otherwise() {
        let mut output = EventBuffer::with_capacity(1, 0);
        let plain = ParamFlushContext::new(lists(&mut output));
        assert!(plain.raw_forwarding().input_events().is_null());
        assert!(plain.raw_forwarding().output_events().is_null());

        let (input_list, output_list) = (1_u8, 2_u8);
        let (input_ptr, output_ptr) = (
            std::ptr::from_ref(&input_list).cast::<c_void>(),
            std::ptr::from_ref(&output_list).cast::<c_void>(),
        );
        // SAFETY: both pointers outlive the context, and nothing reads through them.
        let raw = unsafe { RawParamFlushContext::new(input_ptr, output_ptr) };
        let forwarding = ParamFlushContext::new(lists(&mut output)).with_raw(raw);
        assert_eq!(forwarding.raw_forwarding().input_events(), input_ptr);
        assert_eq!(forwarding.raw_forwarding().output_events(), output_ptr);
    }
}
