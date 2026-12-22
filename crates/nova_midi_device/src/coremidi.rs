//! CoreMIDI, through its Universal MIDI Packet API (macOS 11): input ports created with a
//! protocol (`MIDIInputPortCreateWithProtocol`), output through `MIDISendEventList`.
//!
//! With [`InputProtocol::Midi1`] (the default) CoreMIDI hands over MIDI 1.0 as UMP, which is
//! turned back into MIDI 1.0 bytes here ([`MidiInputEvent::Midi1`]); with
//! [`InputProtocol::Midi2`] every message arrives as a MIDI 2.0 UMP
//! ([`MidiInputEvent::Ump`]), CoreMIDI translating MIDI 1.0 devices.
//!
//! Port IDs are the endpoints' `kMIDIPropertyUniqueID`, which CoreMIDI keeps across launches
//! for the same device; names are their display names. Notifications (ports added and
//! removed) arrive on a thread CoreMIDI chooses (`MIDIClientCreateWithBlock`), as received
//! messages do.
//!
//! The receive and notify blocks are foreign entry points: each runs its body behind the
//! panic guard, so nothing unwinds into CoreMIDI. For a backend made here directly, a
//! handler that panics loses the rest of that event list;
//! [`platform_backend`](crate::platform_backend) guards each message on its own.

use std::ffi::c_void;
use std::fmt;
use std::ptr::NonNull;
use std::sync::Arc;

use block2::RcBlock;
use nova_format_runtime::MAX_SYSEX_BYTES;
use nova_format_runtime::{clock, guard};
use nova_midi::ump::sysex::UmpToBytestream;
use nova_midi::ump::{BytestreamToUmp, MessageType};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_midi::{
    MIDIClientCreateWithBlock, MIDIClientDispose, MIDIClientRef, MIDIEndpointDispose,
    MIDIEndpointRef, MIDIEventList, MIDIEventPacket, MIDIGetDestination,
    MIDIGetNumberOfDestinations, MIDIGetNumberOfSources, MIDIGetSource,
    MIDIInputPortCreateWithProtocol, MIDINotification, MIDINotificationMessageID,
    MIDIObjectGetIntegerProperty, MIDIObjectGetStringProperty, MIDIOutputPortCreate,
    MIDIPortConnectSource, MIDIPortDispose, MIDIPortRef, MIDIProtocolID, MIDIReceivedEventList,
    MIDISendEventList, MIDISourceCreateWithProtocol, kMIDIPropertyDisplayName,
    kMIDIPropertyUniqueID,
};
use parking_lot::Mutex;

use crate::{
    MidiApi, MidiBackend, MidiDeviceEvent, MidiError, MidiEventSink, MidiInputEvent,
    MidiInputHandler, MidiInputPort, MidiOutputMessage, MidiOutputPort, MidiPortInfo, MidiResult,
    check_midi1,
};

type OSStatus = i32;

/// Room for one event list: a packet of up to 64 words, as CoreMIDI's own structs have.
const EVENT_LIST_BYTES: usize = 4 + 4 + 8 + 4 + 64 * 4;

#[link(name = "CoreMIDI", kind = "framework")]
unsafe extern "C" {
    fn MIDIEventListInit(
        list: *mut MIDIEventList,
        protocol: MIDIProtocolID,
    ) -> *mut MIDIEventPacket;
    fn MIDIEventListAdd(
        list: *mut MIDIEventList,
        list_size: usize,
        current: *mut MIDIEventPacket,
        time: u64,
        word_count: usize,
        words: *const u32,
    ) -> *mut MIDIEventPacket;
}

fn os_error(context: &str, status: OSStatus) -> MidiError {
    MidiError::Os {
        context: context.to_string(),
        code: i64::from(status),
    }
}

/// What input ports deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputProtocol {
    /// MIDI 1.0 bytes.
    #[default]
    Midi1,
    /// MIDI 2.0 Universal MIDI Packets.
    Midi2,
}

struct Client {
    raw: MIDIClientRef,
    watchers: Mutex<Vec<(u64, MidiEventSink)>>,
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: the client this value made; its ports are gone (they hold the `Arc`).
        unsafe { MIDIClientDispose(self.raw) };
    }
}

impl Client {
    /// The notify block's body: tells every watcher when the ports changed.
    fn notified(&self, id: MIDINotificationMessageID) {
        let changed = id == MIDINotificationMessageID::MsgSetupChanged
            || id == MIDINotificationMessageID::MsgObjectAdded
            || id == MIDINotificationMessageID::MsgObjectRemoved;
        if !changed {
            return;
        }
        // Called with the list unlocked: a sink may drop its watch from here.
        let sinks: Vec<MidiEventSink> = self
            .watchers
            .lock()
            .iter()
            .map(|(_, sink)| sink.clone())
            .collect();
        for sink in sinks {
            sink(MidiDeviceEvent::PortsChanged);
        }
    }
}

/// The CoreMIDI client every port is made on.
pub struct CoreMidiBackend {
    client: Arc<Client>,
    protocol: InputProtocol,
    name: String,
}

impl fmt::Debug for CoreMidiBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreMidiBackend")
            .field("client", &self.client.raw)
            .field("protocol", &self.protocol)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl CoreMidiBackend {
    /// A client named `name` (what other apps see), with MIDI 1.0 inputs.
    ///
    /// # Errors
    ///
    /// [`MidiError::Unavailable`] when CoreMIDI refuses to create the client (the MIDI
    /// server didn't start).
    pub fn new(name: &str) -> MidiResult<Self> {
        Self::with_protocol(name, InputProtocol::Midi1)
    }

    /// A client named `name` whose input ports deliver `protocol`: MIDI 1.0 bytes as
    /// [`MidiInputEvent::Midi1`], or MIDI 2.0 as [`MidiInputEvent::Ump`].
    ///
    /// # Errors
    ///
    /// [`MidiError::Unavailable`] when CoreMIDI refuses to create the client (the MIDI
    /// server didn't start).
    pub fn with_protocol(name: &str, protocol: InputProtocol) -> MidiResult<Self> {
        // The notify block needs the client to reach its watchers, which exist only once
        // the client does: it holds a slot filled right after creation.
        let slot: Arc<Mutex<Option<std::sync::Weak<Client>>>> = Arc::new(Mutex::new(None));
        let notify = {
            let slot = slot.clone();
            RcBlock::new(move |notification: NonNull<MIDINotification>| {
                // SAFETY: CoreMIDI's notification for this call.
                let id = unsafe { notification.as_ref() }.messageID;
                guard("the CoreMIDI notify block", (), || {
                    let client = slot.lock().as_ref().and_then(std::sync::Weak::upgrade);
                    if let Some(client) = client {
                        client.notified(id);
                    }
                });
            })
        };
        let mut raw: MIDIClientRef = 0;
        // SAFETY: a name, an out client and a notify block, which CoreMIDI copies.
        let status = unsafe {
            MIDIClientCreateWithBlock(
                &CFString::from_str(name),
                NonNull::from(&mut raw),
                RcBlock::as_ptr(&notify),
            )
        };
        if status != 0 {
            return Err(MidiError::Unavailable(format!(
                "CoreMIDI didn't start (status {status})"
            )));
        }
        let client = Arc::new(Client {
            raw,
            watchers: Mutex::new(Vec::new()),
        });
        *slot.lock() = Some(Arc::downgrade(&client));
        Ok(Self {
            client,
            protocol,
            name: name.to_string(),
        })
    }

    /// A MIDI source other apps (and this one) see as an input port named `name`: for tests,
    /// and for an app that publishes its own output.
    ///
    /// # Errors
    ///
    /// [`MidiError::Os`] when CoreMIDI refuses to create the source.
    pub fn create_virtual_source(&self, name: &str) -> MidiResult<VirtualSource> {
        let mut endpoint: MIDIEndpointRef = 0;
        // SAFETY: the client, a name and an out endpoint.
        let status = unsafe {
            MIDISourceCreateWithProtocol(
                self.client.raw,
                &CFString::from_str(name),
                MIDIProtocolID::Protocol_1_0,
                NonNull::from(&mut endpoint),
            )
        };
        if status != 0 {
            return Err(os_error("creating a virtual MIDI source", status));
        }
        Ok(VirtualSource {
            endpoint,
            _client: self.client.clone(),
        })
    }
}

fn integer_property(object: u32, property: &CFString) -> Option<i32> {
    let mut value = 0i32;
    // SAFETY: a live object reference (or one CoreMIDI rejects) and an out value.
    let status =
        unsafe { MIDIObjectGetIntegerProperty(object, property, NonNull::from(&mut value)) };
    (status == 0).then_some(value)
}

fn string_property(object: u32, property: &CFString) -> Option<String> {
    let mut raw: *const CFString = std::ptr::null();
    // SAFETY: as above, with an out string CoreMIDI returns retained.
    let status = unsafe { MIDIObjectGetStringProperty(object, property, NonNull::from(&mut raw)) };
    let raw = NonNull::new(raw.cast_mut()).filter(|_| status == 0)?;
    // SAFETY: a retained CFString the caller owns.
    Some(unsafe { CFRetained::from_raw(raw) }.to_string())
}

fn endpoints(is_input: bool) -> Vec<MIDIEndpointRef> {
    // SAFETY: plain queries.
    let count = unsafe {
        if is_input {
            MIDIGetNumberOfSources()
        } else {
            MIDIGetNumberOfDestinations()
        }
    };
    (0..count)
        // SAFETY: indices within the count.
        .map(|index| unsafe {
            if is_input {
                MIDIGetSource(index)
            } else {
                MIDIGetDestination(index)
            }
        })
        .filter(|&endpoint| endpoint != 0)
        .collect()
}

fn port_info(endpoint: MIDIEndpointRef, is_input: bool) -> Option<MidiPortInfo> {
    // SAFETY: the property names are CoreMIDI's constants.
    let (unique, display) = unsafe { (kMIDIPropertyUniqueID, kMIDIPropertyDisplayName) };
    let id = integer_property(endpoint, unique)?;
    let name = string_property(endpoint, display).unwrap_or_else(|| id.to_string());
    Some(MidiPortInfo {
        api: MidiApi::CoreMidi,
        id: id.to_string(),
        name,
        is_input,
    })
}

fn find_endpoint(id: &str, is_input: bool) -> MidiResult<(MIDIEndpointRef, MidiPortInfo)> {
    endpoints(is_input)
        .into_iter()
        .filter_map(|endpoint| Some((endpoint, port_info(endpoint, is_input)?)))
        .find(|(_, info)| info.id == id)
        .ok_or_else(|| MidiError::NoSuchPort(id.to_string()))
}

impl MidiBackend for CoreMidiBackend {
    fn api(&self) -> MidiApi {
        MidiApi::CoreMidi
    }

    fn inputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        Ok(endpoints(true)
            .into_iter()
            .filter_map(|endpoint| port_info(endpoint, true))
            .collect())
    }

    fn outputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        Ok(endpoints(false)
            .into_iter()
            .filter_map(|endpoint| port_info(endpoint, false))
            .collect())
    }

    fn open_input(
        &self,
        id: &str,
        handler: MidiInputHandler,
    ) -> MidiResult<Box<dyn MidiInputPort>> {
        let (endpoint, info) = find_endpoint(id, true)?;
        let protocol = self.protocol;
        let receiver = Mutex::new(Receiver {
            handler,
            to_bytes: UmpToBytestream::new(MAX_SYSEX_BYTES),
        });
        let block = RcBlock::new(move |list: NonNull<MIDIEventList>, _source: *mut c_void| {
            guard("the CoreMIDI receive block", (), || {
                // SAFETY: CoreMIDI's event list for this call.
                unsafe { receiver.lock().receive(list, protocol) };
            });
        });
        let protocol_id = match protocol {
            InputProtocol::Midi1 => MIDIProtocolID::Protocol_1_0,
            InputProtocol::Midi2 => MIDIProtocolID::Protocol_2_0,
        };
        let mut port: MIDIPortRef = 0;
        // SAFETY: the client, a name, an out port and a receive block CoreMIDI copies.
        let status = unsafe {
            MIDIInputPortCreateWithProtocol(
                self.client.raw,
                &CFString::from_str(&format!("{} in", self.name)),
                protocol_id,
                NonNull::from(&mut port),
                RcBlock::as_ptr(&block),
            )
        };
        if status != 0 {
            return Err(os_error("opening a MIDI input", status));
        }
        let opened = CoreMidiInput {
            info,
            port,
            _client: self.client.clone(),
        };
        // SAFETY: the port just made and a live source.
        let status = unsafe { MIDIPortConnectSource(port, endpoint, std::ptr::null_mut()) };
        if status != 0 {
            return Err(os_error("connecting a MIDI input", status));
        }
        Ok(Box::new(opened))
    }

    fn open_output(&self, id: &str) -> MidiResult<Box<dyn MidiOutputPort>> {
        let (endpoint, info) = find_endpoint(id, false)?;
        let mut port: MIDIPortRef = 0;
        // SAFETY: the client, a name and an out port.
        let status = unsafe {
            MIDIOutputPortCreate(
                self.client.raw,
                &CFString::from_str(&format!("{} out", self.name)),
                NonNull::from(&mut port),
            )
        };
        if status != 0 {
            return Err(os_error("opening a MIDI output", status));
        }
        Ok(Box::new(CoreMidiOutput {
            info,
            port,
            endpoint,
            words: Vec::with_capacity(64),
            _client: self.client.clone(),
        }))
    }

    fn watch(&self, events: MidiEventSink) -> MidiResult<Option<Box<dyn std::any::Any + Send>>> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let key = NEXT.fetch_add(1, Ordering::Relaxed);
        self.client.watchers.lock().push((key, events));
        Ok(Some(Box::new(Watching {
            key,
            client: self.client.clone(),
        })))
    }
}

struct Watching {
    key: u64,
    client: Arc<Client>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.client
            .watchers
            .lock()
            .retain(|(key, _)| *key != self.key);
    }
}

/// What an input port's receive block holds: the handler, and for a MIDI 1.0 port the
/// translator its packets go through, which holds a SysEx being put back together. A
/// SysEx longer than [`MAX_SYSEX_BYTES`] is dropped whole.
struct Receiver {
    handler: MidiInputHandler,
    to_bytes: UmpToBytestream,
}

impl Receiver {
    /// # Safety
    ///
    /// `list` is a live event list.
    unsafe fn receive(&mut self, list: NonNull<MIDIEventList>, protocol: InputProtocol) {
        // SAFETY: the caller's list.
        let list = unsafe { list.as_ref() };
        let mut packet = list.packet.as_ptr();
        for index in 0..list.numPackets {
            if index > 0 {
                // SAFETY: there is a packet after the previous one (`numPackets`).
                packet = unsafe { next_packet(packet) };
            }
            // SAFETY: a packet within the list; CoreMIDI packs them at 4-byte alignment,
            // so the fields are read unaligned.
            let (time, count) = unsafe {
                (
                    std::ptr::addr_of!((*packet).timeStamp).read_unaligned(),
                    std::ptr::addr_of!((*packet).wordCount).read_unaligned() as usize,
                )
            };
            // SAFETY: `count` words follow (at most 64).
            let words = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::addr_of!((*packet).words).cast::<u32>(),
                    count.min(64),
                )
            };
            // A timestamp of 0 means "now".
            let time_ns = if time == 0 {
                clock::now_ns()
            } else {
                clock::ticks_to_nanos(time)
            };
            self.packet(words, time_ns, protocol);
        }
    }

    fn packet(&mut self, words: &[u32], time_ns: u64, protocol: InputProtocol) {
        for ump in nova_midi::ump::packets(words) {
            match protocol {
                InputProtocol::Midi2 => (self.handler)(MidiInputEvent::Ump {
                    time_ns,
                    words: ump,
                }),
                InputProtocol::Midi1 => self.midi1(ump, time_ns),
            }
        }
    }

    /// One MIDI 1.0-protocol UMP as MIDI 1.0 bytes, SysEx put back together.
    fn midi1(&mut self, ump: &[u32], time_ns: u64) {
        self.to_bytes.feed(ump, |bytes| {
            (self.handler)(MidiInputEvent::Midi1 { time_ns, bytes });
        });
    }
}

/// `MIDIEventPacketNext`, an inline function in MIDIServices.h.
///
/// # Safety
///
/// `packet` points at a packet with another after it.
unsafe fn next_packet(packet: *const MIDIEventPacket) -> *const MIDIEventPacket {
    // SAFETY: the next packet starts after this one's words.
    unsafe {
        let count = std::ptr::addr_of!((*packet).wordCount).read_unaligned() as usize;
        std::ptr::addr_of!((*packet).words)
            .cast::<u32>()
            .add(count)
            .cast()
    }
}

struct CoreMidiInput {
    info: MidiPortInfo,
    port: MIDIPortRef,
    _client: Arc<Client>,
}

impl MidiInputPort for CoreMidiInput {
    fn info(&self) -> &MidiPortInfo {
        &self.info
    }
}

impl Drop for CoreMidiInput {
    fn drop(&mut self) {
        // SAFETY: the port this value made; disposing disconnects it and stops its block.
        unsafe { MIDIPortDispose(self.port) };
    }
}

/// One MIDI 1.0 message as MIDI 1.0-protocol UMP words (a SysEx, `F0` to `F7`, becomes
/// 2-word pieces).
fn midi1_to_ump(bytes: &[u8], words: &mut Vec<u32>) -> MidiResult<()> {
    words.clear();
    check_midi1(bytes)?;
    let mut packets = BytestreamToUmp::new(0);
    for &byte in bytes {
        packets.feed(byte, |packet| words.extend_from_slice(packet));
    }
    Ok(())
}

struct CoreMidiOutput {
    info: MidiPortInfo,
    port: MIDIPortRef,
    endpoint: MIDIEndpointRef,
    words: Vec<u32>,
    _client: Arc<Client>,
}

/// Sends `words` (whole UMPs) as one event list per 64 words.
fn send_words(
    words: &[u32],
    protocol: MIDIProtocolID,
    time: u64,
    send: impl Fn(NonNull<MIDIEventList>) -> OSStatus,
) -> MidiResult<()> {
    let mut start = 0;
    while start < words.len() {
        // Whole UMPs only in each list; one cut short at the end is refused, not sent.
        let mut end = start;
        while end < words.len() {
            let size = MessageType::of(words[end]).words();
            if end + size > words.len() {
                return Err(MidiError::InvalidMessage);
            }
            if end + size - start > 64 {
                break;
            }
            end += size;
        }
        let mut storage = [0u64; EVENT_LIST_BYTES.div_ceil(8)];
        let list = storage.as_mut_ptr().cast::<MIDIEventList>();
        // SAFETY: a buffer of `EVENT_LIST_BYTES` for the list, and the words to add.
        let added = unsafe {
            let packet = MIDIEventListInit(list, protocol);
            MIDIEventListAdd(
                list,
                EVENT_LIST_BYTES,
                packet,
                time,
                end - start,
                words[start..end].as_ptr(),
            )
        };
        if added.is_null() {
            return Err(MidiError::InvalidMessage);
        }
        // SAFETY: the list just built.
        let status = send(unsafe { NonNull::new_unchecked(list) });
        if status != 0 {
            return Err(os_error("sending MIDI", status));
        }
        start = end;
    }
    Ok(())
}

impl MidiOutputPort for CoreMidiOutput {
    fn info(&self) -> &MidiPortInfo {
        &self.info
    }

    fn send(&mut self, message: MidiOutputMessage<'_>, time_ns: Option<u64>) -> MidiResult<()> {
        let time = time_ns.map_or(0, clock::nanos_to_ticks);
        let (words, protocol): (&[u32], _) = match message {
            MidiOutputMessage::Midi1(bytes) => {
                midi1_to_ump(bytes, &mut self.words)?;
                (&self.words, MIDIProtocolID::Protocol_1_0)
            }
            MidiOutputMessage::Ump(words) => {
                let midi2 = words.first().is_some_and(|word| word >> 28 == 0x4);
                let protocol = if midi2 {
                    MIDIProtocolID::Protocol_2_0
                } else {
                    MIDIProtocolID::Protocol_1_0
                };
                (words, protocol)
            }
        };
        let (port, endpoint) = (self.port, self.endpoint);
        // SAFETY: the output port and a live destination.
        send_words(words, protocol, time, |list| unsafe {
            MIDISendEventList(port, endpoint, list)
        })
    }
}

impl Drop for CoreMidiOutput {
    fn drop(&mut self) {
        // SAFETY: the port this value made.
        unsafe { MIDIPortDispose(self.port) };
    }
}

/// A virtual MIDI source ([`CoreMidiBackend::create_virtual_source`]): what it sends,
/// apps listening to it receive. Removed when dropped.
pub struct VirtualSource {
    endpoint: MIDIEndpointRef,
    _client: Arc<Client>,
}

impl fmt::Debug for VirtualSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualSource")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl VirtualSource {
    /// The source's `kMIDIPropertyUniqueID`, as [`MidiPortInfo::id`] lists it.
    pub fn id(&self) -> Option<String> {
        // SAFETY: CoreMIDI's constant.
        integer_property(self.endpoint, unsafe { kMIDIPropertyUniqueID }).map(|id| id.to_string())
    }

    /// Sends one MIDI 1.0 message to the source's listeners now.
    ///
    /// # Errors
    ///
    /// [`MidiError::InvalidMessage`] when `bytes` isn't exactly one well-formed message, or
    /// [`MidiError::Os`] when CoreMIDI refuses it.
    pub fn send(&self, bytes: &[u8]) -> MidiResult<()> {
        let mut words = Vec::with_capacity(4);
        midi1_to_ump(bytes, &mut words)?;
        let endpoint = self.endpoint;
        // SAFETY: the source this value made.
        send_words(&words, MIDIProtocolID::Protocol_1_0, 0, |list| unsafe {
            MIDIReceivedEventList(endpoint, list)
        })
    }
}

impl Drop for VirtualSource {
    fn drop(&mut self) {
        // SAFETY: the endpoint this value made.
        unsafe { MIDIEndpointDispose(self.endpoint) };
    }
}

// SAFETY: CoreMIDI references are plain integers, valid from any thread; the receive and
// notify blocks are copied by CoreMIDI and hold only `Send` data behind mutexes.
unsafe impl Send for CoreMidiBackend {}
// SAFETY: as above.
unsafe impl Send for Client {}
// SAFETY: as above.
unsafe impl Sync for Client {}

#[cfg(test)]
mod tests {
    use super::*;

    fn receiver(events: Arc<Mutex<Vec<Vec<u8>>>>) -> Receiver {
        Receiver {
            handler: Box::new(move |event| {
                if let MidiInputEvent::Midi1 { bytes, .. } = event {
                    events.lock().push(bytes.to_vec());
                }
            }),
            to_bytes: UmpToBytestream::new(MAX_SYSEX_BYTES),
        }
    }

    #[test]
    fn midi1_messages_round_trip_through_ump() {
        let messages: [&[u8]; 5] = [
            &[0x90, 60, 100],
            &[0xC3, 7],
            &[0xF8],
            &[0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7],
            &[0xF0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 0xF7],
        ];
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut receiver = receiver(events.clone());
        let mut words = Vec::new();
        for message in messages {
            midi1_to_ump(message, &mut words).unwrap();
            receiver.packet(&words, 0, InputProtocol::Midi1);
        }
        let received = events.lock().clone();
        assert_eq!(
            received,
            messages.iter().map(|m| m.to_vec()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_sysex_past_the_limit_is_dropped_whole_not_delivered_cut_short() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut receiver = receiver(events.clone());
        // A start packet, more six-byte pieces than the limit holds, then pieces short
        // enough to fit what was left, and the end.
        let piece = |status: u32, count: u32| [0x3000_0000 | status << 20 | count << 16, 0];
        receiver.packet(&piece(1, 6), 0, InputProtocol::Midi1);
        for _ in 0..nova_format_runtime::MAX_SYSEX_BYTES / 6 {
            receiver.packet(&piece(2, 6), 0, InputProtocol::Midi1);
        }
        receiver.packet(&piece(2, 1), 0, InputProtocol::Midi1);
        receiver.packet(&piece(3, 1), 0, InputProtocol::Midi1);
        assert!(events.lock().is_empty(), "a truncated SysEx was delivered");

        // The next one arrives whole.
        receiver.packet(&[0x3003_0102, 0x0300_0000], 0, InputProtocol::Midi1);
        assert_eq!(*events.lock(), vec![vec![0xF0, 1, 2, 3, 0xF7]]);
    }

    #[test]
    fn sysex_pieces_with_no_start_are_ignored() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut receiver = receiver(events.clone());
        receiver.packet(&[0x3022_0102, 0], 0, InputProtocol::Midi1);
        receiver.packet(&[0x3031_0300, 0], 0, InputProtocol::Midi1);
        assert!(events.lock().is_empty());
    }

    #[test]
    fn a_sysex_is_sent_only_whole_and_with_seven_bit_data() {
        let mut words = Vec::new();
        for refused in [&[0xF0, 1, 2, 3][..], &[0xF0, 0x81, 0x7F, 0xF7]] {
            assert_eq!(
                midi1_to_ump(refused, &mut words),
                Err(MidiError::InvalidMessage),
                "{refused:02x?}"
            );
            assert!(words.is_empty());
        }
        midi1_to_ump(&[0xF0, 0x01, 0x7F, 0xF7], &mut words).unwrap();
        assert_eq!(words, [0x3002_017F, 0]);
        // Seven bytes: a start packet of six and an end packet of one.
        midi1_to_ump(&[0xF0, 1, 2, 3, 4, 5, 6, 7, 0xF7], &mut words).unwrap();
        assert_eq!(words, [0x3016_0102, 0x0304_0506, 0x3031_0700, 0]);
    }

    #[test]
    fn a_short_message_with_a_bad_data_byte_or_bytes_after_it_is_refused() {
        let mut words = Vec::new();
        for refused in [&[0x90, 60, 0x80][..], &[0x90, 60, 100, 0], &[0xF9]] {
            assert_eq!(
                midi1_to_ump(refused, &mut words),
                Err(MidiError::InvalidMessage),
                "{refused:02x?}"
            );
        }
        midi1_to_ump(&[0xC3, 7], &mut words).unwrap();
        assert_eq!(words, [0x20C3_0700]);
        midi1_to_ump(&[0xF2, 0x10, 0x20], &mut words).unwrap();
        assert_eq!(words, [0x10F2_1020]);
    }

    #[test]
    fn a_ump_cut_short_is_refused_not_sent() {
        let sent = std::cell::Cell::new(0);
        let send = |_list: NonNull<MIDIEventList>| {
            sent.set(sent.get() + 1);
            0
        };
        // A note on, then a two-word MIDI 2.0 packet with its second word missing.
        assert_eq!(
            send_words(
                &[0x2090_3C64, 0x4090_3C00],
                MIDIProtocolID::Protocol_2_0,
                0,
                send
            ),
            Err(MidiError::InvalidMessage)
        );
        assert_eq!(sent.get(), 0);
        assert_eq!(
            send_words(&[0x2090_3C64], MIDIProtocolID::Protocol_1_0, 0, send),
            Ok(())
        );
        assert_eq!(sent.get(), 1);
    }

    #[test]
    fn incomplete_messages_are_refused() {
        let mut words = Vec::new();
        assert_eq!(
            midi1_to_ump(&[0x90, 60], &mut words),
            Err(MidiError::InvalidMessage)
        );
        assert_eq!(
            midi1_to_ump(&[], &mut words),
            Err(MidiError::InvalidMessage)
        );
        assert_eq!(
            midi1_to_ump(&[0x40], &mut words),
            Err(MidiError::InvalidMessage)
        );
    }

    #[test]
    fn a_packet_of_several_umps_is_split() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut receiver = receiver(events.clone());
        // Note on, then a 4-word UMP (skipped in MIDI 1.0 terms), then note off.
        receiver.packet(
            &[0x2090_3C64, 0x5000_0000, 0, 0, 0, 0x2080_3C00],
            0,
            InputProtocol::Midi1,
        );
        assert_eq!(*events.lock(), vec![vec![0x90, 60, 100], vec![0x80, 60, 0]]);
    }
}
