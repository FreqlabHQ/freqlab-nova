//! MIDI ports for Nova's standalone app: CoreMIDI on macOS (MIDI 1.0 and Universal MIDI
//! Packets), WinMM on Windows, the ALSA sequencer on Linux (with packets where the system
//! carries them). Each lists its ports with a stable ID, opens inputs that call a handler
//! with timestamped messages, opens outputs, and reports ports coming and going.
//!
//! Timestamps are nanoseconds on the host clock (`nova_format_runtime::clock`), the one
//! `nova_audio_device` stamps audio blocks on, so the standalone can place each message at
//! a frame of the audio block it lands in.

#[cfg(target_os = "macos")]
pub mod coremidi;

// Where there is a backend to wrap; built everywhere under test.
#[cfg(any(target_os = "macos", windows, target_os = "linux", test))]
mod guarded;

// The entries are built everywhere under test, so their tests run on any machine.
#[cfg(any(windows, test))]
mod quirks;

#[cfg(windows)]
mod winmm;

#[cfg(target_os = "linux")]
mod alsa_seq;

use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// The MIDI APIs Nova can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MidiApi {
    /// CoreMIDI (macOS), MIDI 1.0 and Universal MIDI Packets.
    CoreMidi,
    /// WinMM's `midiIn`/`midiOut` (Windows), MIDI 1.0 only.
    WinMm,
    /// The ALSA sequencer (Linux): UMP where alsa-lib and the kernel carry it, else MIDI
    /// 1.0.
    AlsaSeq,
}

impl MidiApi {
    /// A stable lowercase ID, for logs and saved settings.
    pub fn id(self) -> &'static str {
        match self {
            MidiApi::CoreMidi => "coremidi",
            MidiApi::WinMm => "winmm",
            MidiApi::AlsaSeq => "alsa-seq",
        }
    }

    /// This platform's API.
    pub fn platform() -> Option<MidiApi> {
        if cfg!(target_os = "macos") {
            Some(MidiApi::CoreMidi)
        } else if cfg!(windows) {
            Some(MidiApi::WinMm)
        } else if cfg!(target_os = "linux") {
            Some(MidiApi::AlsaSeq)
        } else {
            None
        }
    }
}

/// What went wrong talking to a MIDI API.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MidiError {
    /// No MIDI on this platform, or the system's MIDI service didn't start.
    Unavailable(String),
    /// No port has this ID.
    NoSuchPort(String),
    /// The message isn't one the port can send: a UMP to a MIDI 1.0-only API that has no
    /// MIDI 1.0 form, a truncated message, a SysEx without its closing `F7`.
    InvalidMessage,
    /// An OS call failed: what was being done, and the OS's status code.
    Os {
        /// What was being done, as a phrase ("opening a MIDI output").
        context: String,
        /// The OS or API status code, or -1 when there was none.
        code: i64,
    },
}

impl fmt::Display for MidiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MidiError::Unavailable(reason) => write!(f, "MIDI is not available: {reason}"),
            MidiError::NoSuchPort(id) => write!(f, "no MIDI port {id}"),
            MidiError::InvalidMessage => f.write_str("not a complete MIDI message"),
            MidiError::Os { context, code } => write!(f, "{context} failed (status {code})"),
        }
    }
}

impl std::error::Error for MidiError {}

impl MidiError {
    /// A thread a backend needs didn't start. `what` names it after "starting":
    /// "the MIDI reader thread".
    // Only the backends that run threads of their own use it.
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn thread(what: &str, error: &std::io::Error) -> Self {
        Self::io(format!("starting {what}"), error)
    }

    /// An OS call that reports through `errno` (or `GetLastError`) failed.
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn io(context: impl Into<String>, error: &std::io::Error) -> Self {
        MidiError::Os {
            context: context.into(),
            code: error.raw_os_error().map_or(-1, i64::from),
        }
    }
}

/// A result whose error is a [`MidiError`].
pub type MidiResult<T> = Result<T, MidiError>;

/// One port as an API lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiPortInfo {
    /// The API that lists it.
    pub api: MidiApi,
    /// Stable across launches where the API allows: CoreMIDI's `kMIDIPropertyUniqueID`,
    /// WinMM's device name with its index among same-named devices, the ALSA client and
    /// port names.
    pub id: String,
    /// The name people see ("IAC Driver Bus 1", "Launchkey MK3 MIDI").
    pub name: String,
    /// An input (a port we receive from); false for an output (one we send to).
    pub is_input: bool,
}

/// A message from an input port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiInputEvent<'a> {
    /// One complete MIDI 1.0 message: a channel or system message, or a whole SysEx
    /// (`F0 ... F7`). Running status is already expanded.
    Midi1 {
        /// When it arrived, in nanoseconds on the host clock.
        time_ns: u64,
        /// The message's bytes, status byte first.
        bytes: &'a [u8],
    },
    /// One Universal MIDI Packet (1 to 4 words), from APIs that deliver MIDI 2.0.
    Ump {
        /// When it arrived, in nanoseconds on the host clock.
        time_ns: u64,
        /// The packet's words, its message type in the first word's top four bits.
        words: &'a [u32],
    },
}

impl MidiInputEvent<'_> {
    /// When the message arrived, in nanoseconds on the host clock.
    pub fn time_ns(&self) -> u64 {
        match *self {
            MidiInputEvent::Midi1 { time_ns, .. } | MidiInputEvent::Ump { time_ns, .. } => time_ns,
        }
    }
}

/// Called with each message an input port receives, on the API's thread (not the audio
/// thread). Keep it short: hand the message to a queue.
pub type MidiInputHandler = Box<dyn FnMut(MidiInputEvent<'_>) + Send>;

/// A message to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiOutputMessage<'a> {
    /// One complete MIDI 1.0 message; a SysEx runs from its `F0` to its `F7`.
    Midi1(&'a [u8]),
    /// One Universal MIDI Packet. APIs without UMP send its MIDI 1.0 form: system and MIDI
    /// 1.0 channel voice messages as they are, MIDI 2.0 channel voice messages by the
    /// specification's default translation
    /// ([`midi2_to_midi1_messages`](nova_midi::ump::translate::midi2_to_midi1_messages)),
    /// which can give several messages (an (N)RPN's four controllers, a bank select before
    /// a program change). A packet with no MIDI 1.0 form is refused.
    Ump(&'a [u32]),
}

/// An open input. Messages stop when it drops.
pub trait MidiInputPort: Send {
    /// The port that was opened.
    fn info(&self) -> &MidiPortInfo;
}

/// An open output.
pub trait MidiOutputPort: Send {
    /// The port that was opened.
    fn info(&self) -> &MidiPortInfo;

    /// Sends `message` now, or at `time_ns` (on the host clock) where the API schedules
    /// (CoreMIDI; WinMM and ALSA send now). May block while the driver takes a SysEx.
    ///
    /// # Errors
    ///
    /// - [`MidiError::InvalidMessage`] when `message` isn't exactly one well-formed message
    ///   (or whole UMPs), or is a UMP with no MIDI 1.0 form on an API without UMP;
    /// - [`MidiError::Os`] when the OS refuses or times out sending it.
    fn send(&mut self, message: MidiOutputMessage<'_>, time_ns: Option<u64>) -> MidiResult<()>;
}

/// A change in the system's ports, delivered on one of the API's threads.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MidiDeviceEvent {
    /// Ports were added, removed or renamed: list them again.
    PortsChanged,
}

/// Where an API delivers [`MidiDeviceEvent`]s. Called from the API's threads.
pub type MidiEventSink = Arc<dyn Fn(MidiDeviceEvent) + Send + Sync>;

/// One MIDI API.
pub trait MidiBackend: Send {
    /// The API this backend drives.
    fn api(&self) -> MidiApi;

    /// Whether its outputs send MIDI 2.0 packets ([`MidiOutputMessage::Ump`]) as MIDI 2.0.
    /// False where they go out in their MIDI 1.0 form (WinMM, the ALSA sequencer without
    /// UMP).
    fn sends_ump(&self) -> bool {
        false
    }

    /// The ports messages can be received from.
    ///
    /// # Errors
    ///
    /// [`MidiError::Os`] when the API can't list its ports (the platform backends list
    /// whatever they can read and don't fail).
    fn inputs(&self) -> MidiResult<Vec<MidiPortInfo>>;

    /// The ports messages can be sent to.
    ///
    /// # Errors
    ///
    /// [`MidiError::Os`] when the API can't list its ports (the platform backends list
    /// whatever they can read and don't fail).
    fn outputs(&self) -> MidiResult<Vec<MidiPortInfo>>;

    /// Opens the input with this [`MidiPortInfo::id`]; `handler` hears each message it
    /// receives until the port drops.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoSuchPort`] when no input has `id`, or [`MidiError::Os`] when the OS
    /// can't open or connect the port (or start its reader thread).
    fn open_input(&self, id: &str, handler: MidiInputHandler)
    -> MidiResult<Box<dyn MidiInputPort>>;

    /// Opens the output with this [`MidiPortInfo::id`].
    ///
    /// # Errors
    ///
    /// [`MidiError::NoSuchPort`] when no output has `id`, or [`MidiError::Os`] when the OS
    /// can't open or connect the port.
    fn open_output(&self, id: &str) -> MidiResult<Box<dyn MidiOutputPort>>;

    /// Listens for ports coming and going until the returned value drops. `None` when the
    /// API has no notifications (the standalone then lists again every few seconds).
    ///
    /// # Errors
    ///
    /// [`MidiError::Os`] when the listener can't be registered (the platform backends
    /// return `None` instead, or don't fail).
    fn watch(&self, events: MidiEventSink) -> MidiResult<Option<Box<dyn Any + Send>>>;
}

/// This platform's MIDI API, started (`client_name` is what other apps see, on CoreMIDI and
/// ALSA). Its ports and watches call the handlers and sinks they are given behind a panic
/// guard: a panic loses that message or event, and the next is delivered.
///
/// # Errors
///
/// - [`MidiError::Unavailable`] on a platform with no MIDI API, or when the system's MIDI
///   service or ALSA sequencer can't be opened;
/// - [`MidiError::Os`] when the ALSA backend can't set up its port, wake pipe or reader
///   thread.
pub fn platform_backend(client_name: &str) -> MidiResult<Box<dyn MidiBackend>> {
    #[cfg(target_os = "macos")]
    let backend = coremidi::CoreMidiBackend::new(client_name)?;
    #[cfg(windows)]
    let backend = {
        let _ = client_name;
        winmm::WinMmBackend::new()
    };
    #[cfg(target_os = "linux")]
    let backend = alsa_seq::AlsaSeqBackend::new(client_name)?;
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    return Ok(Box::new(guarded::GuardedBackend(Box::new(backend))));
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = client_name;
        Err(MidiError::Unavailable(
            "no MIDI API on this platform".into(),
        ))
    }
}

/// The port to open for `wanted` (an ID, or a name as `--midi-input` takes it): the port
/// with that ID, else the first with that name, else the first whose name contains it,
/// ignoring case.
pub fn find_port<'a>(ports: &'a [MidiPortInfo], wanted: &str) -> Option<&'a MidiPortInfo> {
    let wanted = wanted.trim();
    let lower = wanted.to_lowercase();
    ports
        .iter()
        .find(|port| port.id == wanted)
        .or_else(|| ports.iter().find(|port| port.name == wanted))
        .or_else(|| ports.iter().find(|port| port.name.to_lowercase() == lower))
        .or_else(|| {
            ports
                .iter()
                .find(|port| !lower.is_empty() && port.name.to_lowercase().contains(&lower))
        })
}

/// The sinks [`MidiBackend::watch`] registered with a backend that announces changes
/// from its own threads. Each stays until the backend's guard for it drops.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Default)]
pub(crate) struct Watchers {
    sinks: parking_lot::Mutex<Vec<(u64, MidiEventSink)>>,
    next_key: std::sync::atomic::AtomicU64,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Watchers {
    /// Registers `sink`; the key removes it.
    pub(crate) fn add(&self, sink: MidiEventSink) -> u64 {
        let key = self
            .next_key
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.sinks.lock().push((key, sink));
        key
    }

    pub(crate) fn remove(&self, key: u64) {
        self.sinks.lock().retain(|(sink_key, _)| *sink_key != key);
    }

    /// Tells every sink the ports changed. Called with the list unlocked: a sink may drop
    /// its watch from here.
    pub(crate) fn ports_changed(&self) {
        let sinks: Vec<MidiEventSink> = self
            .sinks
            .lock()
            .iter()
            .map(|(_, sink)| sink.clone())
            .collect();
        for sink in sinks {
            sink(MidiDeviceEvent::PortsChanged);
        }
    }
}

/// What every backend sends as MIDI 1.0: exactly one well-formed message
/// ([`nova_midi::message::is_well_formed`]). Anything else is refused, never repaired: a
/// masked data byte or a cut-off SysEx would reach the device as a different message.
#[cfg(any(target_os = "macos", windows, target_os = "linux", test))]
pub(crate) fn check_midi1(bytes: &[u8]) -> MidiResult<()> {
    if nova_midi::message::is_well_formed(bytes) {
        Ok(())
    } else {
        Err(MidiError::InvalidMessage)
    }
}

/// Sends the MIDI 1.0 form of the Universal MIDI Packet `packet`
/// ([`MidiOutputMessage::Ump`]) through `send`, one message at a time, for APIs without
/// UMP. A packet with no MIDI 1.0 form is refused before anything is sent.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn send_ump_as_midi1(
    packet: &[u32],
    mut send: impl FnMut(&[u8]) -> MidiResult<()>,
) -> MidiResult<()> {
    use nova_midi::ump::{packet_to_midi1, translate::midi2_to_midi1_messages};
    // The most a packet translates to: an (N)RPN's four controllers.
    let mut messages = [([0u8; 3], 0usize); 4];
    let mut count = 0;
    match packet {
        [word0, word1, ..] if word0 >> 28 == 0x4 => {
            midi2_to_midi1_messages([*word0, *word1], |bytes| {
                messages[count] = (bytes, nova_midi::message::length(bytes[0]));
                count += 1;
            });
        }
        _ => {
            if let Some(message) = packet_to_midi1(packet) {
                messages[0] = message;
                count = 1;
            }
        }
    }
    if count == 0 {
        return Err(MidiError::InvalidMessage);
    }
    messages[..count]
        .iter()
        .try_for_each(|(bytes, len)| send(&bytes[..*len]))
}

/// Splits a MIDI 1.0 byte stream into complete messages, expanding running status and
/// collecting SysEx across calls, for APIs that deliver raw bytes (WinMM long buffers, ALSA
/// raw events). It reads the stream as `nova_midi` does: through
/// [`BytestreamToUmp`](nova_midi::ump::BytestreamToUmp) and back with
/// [`UmpToBytestream`](nova_midi::ump::sysex::UmpToBytestream), so real-time bytes
/// interleaved in a message are delivered on their own, the statuses MIDI 1.0 leaves
/// undefined (F4, F5, F9, FD) are dropped, and a SysEx a status byte interrupts or longer
/// than [`MAX_SYSEX_BYTES`](nova_format_runtime::MAX_SYSEX_BYTES) is dropped whole.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) struct Midi1Parser {
    to_ump: nova_midi::ump::BytestreamToUmp,
    to_bytes: nova_midi::ump::sysex::UmpToBytestream,
}

#[cfg(any(windows, target_os = "linux", test))]
impl Default for Midi1Parser {
    fn default() -> Self {
        Self {
            to_ump: nova_midi::ump::BytestreamToUmp::new(0),
            to_bytes: nova_midi::ump::sysex::UmpToBytestream::new(
                nova_format_runtime::MAX_SYSEX_BYTES,
            ),
        }
    }
}

#[cfg(any(windows, target_os = "linux", test))]
impl Midi1Parser {
    /// Feeds `bytes`, calling `emit` with each complete message.
    pub(crate) fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(&[u8])) {
        let Self { to_ump, to_bytes } = self;
        for &byte in bytes {
            to_ump.feed(byte, |packet| to_bytes.feed(packet, &mut emit));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(id: &str, name: &str) -> MidiPortInfo {
        MidiPortInfo {
            api: MidiApi::CoreMidi,
            id: id.into(),
            name: name.into(),
            is_input: true,
        }
    }

    #[test]
    fn ports_are_found_by_id_then_name_then_part_of_a_name() {
        let ports = [
            port("101", "IAC Driver Bus 1"),
            port("202", "Launchkey MK3 MIDI"),
            port("303", "launchkey mk3 midi"),
        ];
        assert_eq!(find_port(&ports, "202").unwrap().id, "202");
        assert_eq!(find_port(&ports, "launchkey mk3 midi").unwrap().id, "303");
        assert_eq!(find_port(&ports, "LAUNCHKEY MK3 MIDI").unwrap().id, "202");
        assert_eq!(find_port(&ports, "iac").unwrap().id, "101");
        assert!(find_port(&ports, "nanoKEY").is_none());
        assert!(find_port(&ports, "").is_none());
    }

    fn sent_as_midi1(packet: &[u32]) -> MidiResult<Vec<Vec<u8>>> {
        let mut sent = Vec::new();
        send_ump_as_midi1(packet, |bytes| {
            check_midi1(bytes)?;
            sent.push(bytes.to_vec());
            Ok(())
        })?;
        Ok(sent)
    }

    #[test]
    fn a_ump_goes_out_as_every_midi1_message_it_translates_to() {
        // A MIDI 1.0 note on, as it is.
        assert_eq!(
            sent_as_midi1(&[0x2090_3c64]),
            Ok(vec![vec![0x90, 0x3c, 0x64]])
        );
        // A MIDI 2.0 registered controller (RPN 0/0, bend range): its four controllers.
        assert_eq!(
            sent_as_midi1(&[0x4020_0000, 0x1800_0000]),
            Ok(vec![
                vec![0xb0, 101, 0],
                vec![0xb0, 100, 0],
                vec![0xb0, 6, 12],
                vec![0xb0, 38, 0],
            ])
        );
        // A program change with a bank: bank select, then the program.
        assert_eq!(
            sent_as_midi1(&[0x40c2_0001, 0x0500_0103]),
            Ok(vec![vec![0xb2, 0, 1], vec![0xb2, 32, 3], vec![0xc2, 5]])
        );
        // A MIDI 2.0 note on, as one message.
        assert_eq!(
            sent_as_midi1(&[0x4090_3c00, 0x8000_0000]),
            Ok(vec![vec![0x90, 0x3c, 0x40]])
        );
        // Per-note bend has no MIDI 1.0 form; a packet cut short is malformed.
        assert_eq!(
            sent_as_midi1(&[0x4060_3c00, 0x9000_0000]),
            Err(MidiError::InvalidMessage)
        );
        assert_eq!(
            sent_as_midi1(&[0x4090_3c00]),
            Err(MidiError::InvalidMessage)
        );
        assert_eq!(sent_as_midi1(&[]), Err(MidiError::InvalidMessage));
    }

    #[test]
    fn the_parser_expands_running_status_and_keeps_sysex_whole() {
        let mut parser = Midi1Parser::default();
        let mut messages = Vec::new();
        let mut collect = |bytes: &[u8]| messages.push(bytes.to_vec());
        parser.feed(&[0x90, 60, 100, 62, 90, 0xF0, 1, 2], &mut collect);
        parser.feed(&[0xF8, 3, 0xF7, 0xC1, 5, 0xB0, 7], &mut collect);
        parser.feed(&[127], &mut collect);
        assert_eq!(
            messages,
            vec![
                vec![0x90, 60, 100],
                vec![0x90, 62, 90],
                vec![0xF8],
                vec![0xF0, 1, 2, 3, 0xF7],
                vec![0xC1, 5],
                vec![0xB0, 7, 127],
            ]
        );
    }

    #[test]
    fn the_parser_drops_undefined_statuses() {
        let mut parser = Midi1Parser::default();
        let mut messages = Vec::new();
        parser.feed(
            &[0xF4, 1, 0xF5, 0xF9, 0xFD, 0x90, 60, 0xF9, 100, 0xFE],
            |bytes| messages.push(bytes.to_vec()),
        );
        assert_eq!(messages, vec![vec![0x90, 60, 100], vec![0xFE]]);
    }

    #[test]
    fn one_policy_for_what_is_sent_as_midi1() {
        assert_eq!(check_midi1(&[0x90, 60, 100]), Ok(()));
        assert_eq!(check_midi1(&[0xF0, 0x7E, 0x7F, 0xF7]), Ok(()));
        for refused in [
            &[0x90, 60, 0x80][..],
            &[0x90, 60],
            &[0x90, 60, 100, 0],
            &[0xF0, 0x81, 0xF7],
            &[0xF0, 1, 2],
            &[0xF4],
            &[],
        ] {
            assert_eq!(
                check_midi1(refused),
                Err(MidiError::InvalidMessage),
                "{refused:02x?}"
            );
        }
    }

    #[test]
    fn a_sysex_past_the_limit_is_dropped_whole_and_the_stream_goes_on() {
        let mut parser = Midi1Parser::default();
        let mut messages = Vec::new();
        let mut stream = vec![0xF0];
        stream.extend(std::iter::repeat_n(1, nova_format_runtime::MAX_SYSEX_BYTES));
        stream.extend([0xF7, 0x90, 60, 100, 0xF0, 2, 0xF7]);
        parser.feed(&stream, |bytes| messages.push(bytes.to_vec()));
        assert_eq!(messages, vec![vec![0x90, 60, 100], vec![0xF0, 2, 0xF7]]);
    }

    #[test]
    fn an_unterminated_sysex_is_dropped_at_the_next_status() {
        let mut parser = Midi1Parser::default();
        let mut messages = Vec::new();
        parser.feed(&[0xF0, 1, 2, 0x80, 60, 0], |bytes| {
            messages.push(bytes.to_vec())
        });
        assert_eq!(messages, vec![vec![0x80, 60, 0]]);
    }
}
