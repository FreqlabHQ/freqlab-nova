//! The one way a backend calls the caller's code: behind the panic guard.
//!
//! An input's handler and a watch's sink run on threads of the API's own (a CoreMIDI
//! receive thread, the WinMM worker, the ALSA reader). A panic there must neither unwind
//! into the system's frames nor end the thread, which would stop every port it serves:
//! the message or event is lost and the next one is delivered.
//!
//! [`crate::platform_backend`] wraps the platform's backend in [`GuardedBackend`], so no
//! backend calls a handler or a sink any other way. A backend guards only its own code,
//! where the API calls straight into it.

use std::any::Any;

use nova_format_runtime::guard;

use crate::{
    MidiApi, MidiBackend, MidiEventSink, MidiInputHandler, MidiInputPort, MidiOutputPort,
    MidiPortInfo, MidiResult,
};

/// A backend whose ports and watches call the caller's code through the guard.
pub(crate) struct GuardedBackend(pub(crate) Box<dyn MidiBackend>);

impl MidiBackend for GuardedBackend {
    fn api(&self) -> MidiApi {
        self.0.api()
    }

    fn sends_ump(&self) -> bool {
        self.0.sends_ump()
    }

    fn inputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        self.0.inputs()
    }

    fn outputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        self.0.outputs()
    }

    fn open_input(
        &self,
        id: &str,
        mut handler: MidiInputHandler,
    ) -> MidiResult<Box<dyn MidiInputPort>> {
        self.0.open_input(
            id,
            Box::new(move |event| guard("the MIDI input handler", (), || handler(event))),
        )
    }

    fn open_output(&self, id: &str) -> MidiResult<Box<dyn MidiOutputPort>> {
        self.0.open_output(id)
    }

    fn watch(&self, events: MidiEventSink) -> MidiResult<Option<Box<dyn Any + Send>>> {
        self.0.watch(std::sync::Arc::new(move |event| {
            guard("the MIDI port event sink", (), || events(event));
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{MidiDeviceEvent, MidiError, MidiInputEvent};

    /// A backend that delivers two messages and two events as soon as it is asked, on the
    /// caller's thread, as an API's own thread would.
    struct Delivering;

    struct Port(MidiPortInfo);

    impl MidiInputPort for Port {
        fn info(&self) -> &MidiPortInfo {
            &self.0
        }
    }

    impl MidiBackend for Delivering {
        fn api(&self) -> MidiApi {
            MidiApi::CoreMidi
        }

        fn inputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
            Ok(Vec::new())
        }

        fn outputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
            Ok(Vec::new())
        }

        fn open_input(
            &self,
            id: &str,
            mut handler: MidiInputHandler,
        ) -> MidiResult<Box<dyn MidiInputPort>> {
            for key in [60, 61] {
                handler(MidiInputEvent::Midi1 {
                    time_ns: 1,
                    bytes: &[0x90, key, 100],
                });
            }
            Ok(Box::new(Port(MidiPortInfo {
                api: MidiApi::CoreMidi,
                id: id.to_string(),
                name: id.to_string(),
                is_input: true,
            })))
        }

        fn open_output(&self, id: &str) -> MidiResult<Box<dyn MidiOutputPort>> {
            Err(MidiError::NoSuchPort(id.to_string()))
        }

        fn watch(&self, events: MidiEventSink) -> MidiResult<Option<Box<dyn Any + Send>>> {
            events(MidiDeviceEvent::PortsChanged);
            events(MidiDeviceEvent::PortsChanged);
            Ok(None)
        }
    }

    #[test]
    fn a_panicking_handler_loses_that_message_and_the_next_arrives() {
        let backend = GuardedBackend(Box::new(Delivering));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let handler: MidiInputHandler = {
            let seen = seen.clone();
            Box::new(move |event| {
                let MidiInputEvent::Midi1 { bytes, .. } = event else {
                    return;
                };
                assert_ne!(bytes[1], 60, "injected fault");
                seen.lock().unwrap().push(bytes[1]);
            })
        };
        assert!(backend.open_input("port", handler).is_ok());
        assert_eq!(*seen.lock().unwrap(), vec![61]);
    }

    #[test]
    fn a_panicking_sink_loses_that_event_and_the_next_arrives() {
        let backend = GuardedBackend(Box::new(Delivering));
        let calls = Arc::new(Mutex::new(0));
        let sink: MidiEventSink = {
            let calls = calls.clone();
            Arc::new(move |_| {
                let call = {
                    let mut calls = calls.lock().unwrap();
                    *calls += 1;
                    *calls
                };
                assert_ne!(call, 1, "injected fault");
            })
        };
        assert!(backend.watch(sink).is_ok());
        assert_eq!(*calls.lock().unwrap(), 2);
    }

    #[test]
    fn whether_midi2_goes_out_as_such_is_the_wrapped_apis_answer() {
        assert!(!GuardedBackend(Box::new(Delivering)).sends_ump());
        #[cfg(target_os = "macos")]
        if let Ok(backend) = crate::platform_backend("nova guarded test") {
            assert!(backend.sends_ump(), "CoreMIDI sends MIDI 2.0 event lists");
        }
    }
}
