//! The ALSA sequencer, through `libasound.so.2` opened at run time: no development package
//! to build, and without the library or a sequencer (`/dev/snd/seq`) there is no MIDI, not
//! no app. PipeWire bridges the sequencer and JACK reaches it through `a2jmidid`.
//!
//! One sequencer client per backend, named as asked. An opened input is a private port of
//! ours (other clients can't subscribe to it) subscribed from the source; an opened output
//! is a private port subscribed to the destination. Client and port numbers move (USB
//! clients are numbered in plug order), so a port's ID is `<client name>:<port name>`, with
//! `#2` and on for a repeat in its direction. When a port of an opened ID comes back, at
//! the same or another address, it is subscribed again.
//!
//! A reader thread polls the sequencer and a wake pipe. It decodes each event to MIDI 1.0
//! bytes itself (no `snd_midi_event` state to share), puts SysEx that arrives in pieces
//! back together per source ([`Midi1Parser`](crate::Midi1Parser)), and stamps each message
//! with the host clock (`CLOCK_MONOTONIC`) when it reads it. The sequencer's own timestamps
//! need a queue; delivery to us is direct, so the receipt time is within the poll wake-up
//! of the arrival. Announcements from the System Announce port (client 0, port 1) raise
//! [`MidiDeviceEvent::PortsChanged`](crate::MidiDeviceEvent::PortsChanged).
//!
//! Handlers run on the reader thread with the open ports locked: one must not open or close
//! a port of this backend.
//!
//! Sending encodes MIDI 1.0 bytes to events delivered directly.
//! For hardware ports, SysEx goes in chunks paced to the MIDI cable's rate, or the kernel
//! buffer would overflow. The time asked for is ignored: events go out now.
//!
//! Where alsa-lib (1.2.10) and the kernel (6.5, with the UMP sequencer) carry UMP, found at
//! run time, the client is a MIDI 2.0 one: MIDI 2.0 packets, SysEx7 and Flex Data go out as
//! packets (the kernel converts them for MIDI 1.0 destinations), and packets from UMP
//! sources come in as packets. Elsewhere packets go out in their MIDI 1.0 form.

mod client;
mod event;
mod ffi;

use std::any::Any;
use std::ffi::{c_int, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::{
    MidiApi, MidiBackend, MidiError, MidiEventSink, MidiInputHandler, MidiInputPort,
    MidiOutputMessage, MidiOutputPort, MidiPortInfo, MidiResult, check_midi1, send_ump_as_midi1,
};
use client::{Client, InputEntry, Opened, read};
use event::encode;
use ffi::*;

/// SysEx goes out in chunks of this many bytes.
const SYSEX_CHUNK: usize = 256;
/// A hardware port takes SysEx at the cable's rate: 31250 baud, ten bits a byte.
const CABLE_BYTES_PER_SECOND: f64 = 3125.0;
/// How long a send waits, in all, for a destination that takes nothing.
const SEND_PATIENCE: Duration = Duration::from_millis(500);

/// An error from ALSA's negative error code, reported as the `errno` it negates, as the
/// backend's other errors are.
fn os_error(context: impl Into<String>, code: c_int) -> MidiError {
    MidiError::Os {
        context: context.into(),
        code: -i64::from(code),
    }
}

/// Keeps the reader thread running while the backend or any port it opened is alive.
struct Reader {
    client: Arc<Client>,
    wake: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: our pipe's write end; one byte wakes the reader to end.
        unsafe { libc::write(self.wake.as_raw_fd(), [0u8].as_ptr() as *const c_void, 1) };
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::error!("the ALSA sequencer reader thread panicked");
        }
    }
}

pub(crate) struct AlsaSeqBackend {
    reader: Arc<Reader>,
}

impl AlsaSeqBackend {
    pub(crate) fn new(client_name: &str) -> MidiResult<Self> {
        let alsa = Asound::get()
            .map_err(|reason| MidiError::Unavailable(format!("libasound.so.2: {reason}")))?;
        let client = Arc::new(Client::open(alsa, client_name)?);

        let mut fds = [0 as c_int; 2];
        // SAFETY: an out array of two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(MidiError::io(
                "making the MIDI reader's wake pipe",
                &std::io::Error::last_os_error(),
            ));
        }
        // SAFETY: the pipe's two new descriptors, owned from here.
        let (wake_read, wake_write) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let thread = {
            let client = client.clone();
            std::thread::Builder::new()
                .name("nova alsa seq".into())
                .spawn(move || read(&client, wake_read))
                .map_err(|error| MidiError::thread("the MIDI reader thread", &error))?
        };
        Ok(Self {
            reader: Arc::new(Reader {
                client,
                wake: wake_write,
                thread: Some(thread),
            }),
        })
    }

    fn client(&self) -> &Arc<Client> {
        &self.reader.client
    }
}

impl MidiBackend for AlsaSeqBackend {
    fn api(&self) -> MidiApi {
        MidiApi::AlsaSeq
    }

    fn sends_ump(&self) -> bool {
        self.client().sends_ump()
    }

    fn inputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        Ok(self
            .client()
            .list(true)
            .into_iter()
            .map(|port| port.info)
            .collect())
    }

    fn outputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        Ok(self
            .client()
            .list(false)
            .into_iter()
            .map(|port| port.info)
            .collect())
    }

    fn open_input(
        &self,
        id: &str,
        handler: MidiInputHandler,
    ) -> MidiResult<Box<dyn MidiInputPort>> {
        let client = self.client();
        let port = client.find(id, true)?;
        let own_port = client.create_port(&format!("Input {}", port.info.name), true)?;
        // Listed before subscribing, so the first message finds its handler.
        client.inputs.lock().push(InputEntry {
            opened: Opened {
                id: id.to_owned(),
                own_port,
                address: port.address,
            },
            handler,
        });
        if let Err(error) = client.subscribe(own_port, port.address, true) {
            client
                .inputs
                .lock()
                .retain(|entry| entry.opened.own_port != own_port);
            client.delete_port(own_port);
            return Err(error);
        }
        Ok(Box::new(AlsaSeqPort {
            reader: self.reader.clone(),
            info: port.info,
            own_port,
            kernel: port.kernel,
        }))
    }

    fn open_output(&self, id: &str) -> MidiResult<Box<dyn MidiOutputPort>> {
        let client = self.client();
        let port = client.find(id, false)?;
        let own_port = client.create_port(&format!("Output {}", port.info.name), false)?;
        if let Err(error) = client.subscribe(own_port, port.address, false) {
            client.delete_port(own_port);
            return Err(error);
        }
        client.outputs.lock().push(Opened {
            id: id.to_owned(),
            own_port,
            address: port.address,
        });
        Ok(Box::new(AlsaSeqPort {
            reader: self.reader.clone(),
            info: port.info,
            own_port,
            kernel: port.kernel,
        }))
    }

    fn watch(&self, events: MidiEventSink) -> MidiResult<Option<Box<dyn Any + Send>>> {
        Ok(Some(Box::new(Watching {
            key: self.client().watchers.add(events),
            reader: self.reader.clone(),
        })))
    }
}

/// Keeps a [`MidiBackend::watch`] sink registered until dropped.
struct Watching {
    reader: Arc<Reader>,
    key: u64,
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.reader.client.watchers.remove(self.key);
    }
}

/// An opened input or output.
struct AlsaSeqPort {
    reader: Arc<Reader>,
    info: MidiPortInfo,
    own_port: c_int,
    kernel: bool,
}

impl AlsaSeqPort {
    /// One MIDI 1.0 message, given until `deadline` to be taken.
    fn send_midi1(&self, bytes: &[u8], deadline: &mut Instant) -> MidiResult<()> {
        check_midi1(bytes)?;
        if bytes[0] == 0xf0 {
            return self.send_sysex(bytes, deadline);
        }
        let mut event = encode(bytes).ok_or(MidiError::InvalidMessage)?;
        if !self
            .reader
            .client
            .output(self.own_port, &mut event, *deadline)
        {
            return Err(os_error(
                "sending MIDI (the destination is not taking it)",
                -libc::EAGAIN,
            ));
        }
        Ok(())
    }

    fn send_sysex(&self, bytes: &[u8], deadline: &mut Instant) -> MidiResult<()> {
        let client = &self.reader.client;
        for chunk in bytes.chunks(SYSEX_CHUNK) {
            let mut event = Event {
                kind: kind::SYSEX,
                ..Event::default()
            };
            event.set_ext(chunk);
            if !client.output(self.own_port, &mut event, *deadline) {
                // A message begun is ended, so the receiver doesn't take what comes next
                // as part of it.
                if chunk.as_ptr() != bytes.as_ptr() {
                    event.set_ext(&[0xf7]);
                    client.output(self.own_port, &mut event, *deadline);
                }
                return Err(os_error(
                    "sending SysEx (the destination is not taking it)",
                    -libc::EAGAIN,
                ));
            }
            if self.kernel {
                // The time the cable takes for it, which doesn't count against the patience.
                let cable = Duration::from_secs_f64(chunk.len() as f64 / CABLE_BYTES_PER_SECOND);
                std::thread::sleep(cable);
                *deadline += cable;
            }
        }
        Ok(())
    }
}

impl MidiInputPort for AlsaSeqPort {
    fn info(&self) -> &MidiPortInfo {
        &self.info
    }
}

impl MidiOutputPort for AlsaSeqPort {
    fn info(&self) -> &MidiPortInfo {
        &self.info
    }

    fn send(&mut self, message: MidiOutputMessage<'_>, _time_ns: Option<u64>) -> MidiResult<()> {
        let mut deadline = Instant::now() + SEND_PATIENCE;
        match message {
            MidiOutputMessage::Midi1(bytes) => self.send_midi1(bytes, &mut deadline),
            MidiOutputMessage::Ump(words) if self.reader.client.sends_ump() => self
                .reader
                .client
                .output_ump(self.own_port, words, deadline),
            MidiOutputMessage::Ump(words) => {
                send_ump_as_midi1(words, |bytes| self.send_midi1(bytes, &mut deadline))
            }
        }
    }
}

impl Drop for AlsaSeqPort {
    fn drop(&mut self) {
        let client = &self.reader.client;
        client
            .inputs
            .lock()
            .retain(|entry| entry.opened.own_port != self.own_port);
        client
            .outputs
            .lock()
            .retain(|opened| opened.own_port != self.own_port);
        client.delete_port(self.own_port);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_sequencer_there_is_no_midi() {
        // In a container (or without libasound) there is no /dev/snd/seq.
        if std::path::Path::new("/dev/snd/seq").exists() {
            return;
        }
        assert!(matches!(
            AlsaSeqBackend::new("nova test").err(),
            Some(MidiError::Unavailable(_))
        ));
    }
}
