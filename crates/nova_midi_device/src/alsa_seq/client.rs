//! The sequencer client: listing ports with stable IDs, our private ports and their
//! subscriptions, sending, and the reader thread.
//!
//! Where alsa-lib and the kernel carry UMP (alsa-lib 1.2.10, a 6.5 kernel with UMP
//! sequencer support), the client is a UMP MIDI 2.0 one: it sends MIDI 2.0 packets, which
//! the kernel converts for a MIDI 1.0 destination. It takes what it receives unconverted,
//! so events from MIDI 1.0 sources stay MIDI 1.0 events and packets from UMP sources stay
//! packets.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_int, c_uint};
use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::event::{decode, whole_packets};
use super::ffi::*;
use super::os_error;
use crate::{
    Midi1Parser, MidiApi, MidiError, MidiInputEvent, MidiInputHandler, MidiPortInfo, MidiResult,
    Watchers,
};
use nova_midi::ump::MessageType;

/// How long a send waits before trying again when the sequencer has no room for it.
const OUTPUT_RETRY: Duration = Duration::from_millis(2);

/// `text` for the sequencer, without any NUL (which no client or port name has).
fn c_string(text: &str) -> CString {
    // With the NULs gone the conversion can't fail.
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// A port as listing found it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Listed {
    pub(super) info: MidiPortInfo,
    pub(super) address: Addr,
    /// A kernel client's (hardware, behind a rawmidi buffer).
    pub(super) kernel: bool,
}

/// What one client and port answered while listing, before IDs and names are made.
#[derive(Debug, Clone)]
pub(super) struct RawPort {
    client_name: String,
    port_name: String,
    address: Addr,
    kernel: bool,
}

/// IDs and names for the ports one way: `client:port` IDs with `#n` for repeats, names
/// that say the client unless the port's name already starts with it, `(n)` for repeats.
fn name_ports(raw: Vec<RawPort>, is_input: bool) -> Vec<Listed> {
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut names: HashMap<String, u32> = HashMap::new();
    raw.into_iter()
        .map(|port| {
            let base = format!("{}:{}", port.client_name, port.port_name);
            let ordinal = ids.entry(base.clone()).and_modify(|n| *n += 1).or_insert(1);
            let id = if *ordinal == 1 {
                base
            } else {
                format!("{base}#{ordinal}")
            };
            let name = if port.port_name.starts_with(&port.client_name) {
                port.port_name.clone()
            } else {
                format!("{}: {}", port.client_name, port.port_name)
            };
            let repeat = names
                .entry(name.clone())
                .and_modify(|n| *n += 1)
                .or_insert(1);
            let name = if *repeat == 1 {
                name
            } else {
                format!("{name} ({repeat})")
            };
            Listed {
                info: MidiPortInfo {
                    api: MidiApi::AlsaSeq,
                    id,
                    name,
                    is_input,
                },
                address: port.address,
                kernel: port.kernel,
            }
        })
        .collect()
}

/// The sequencer handle; every call on it is made under [`Client::seq`]'s lock.
struct Seq(NonNull<Opaque>);

// SAFETY: used under a mutex.
unsafe impl Send for Seq {}

/// An opened input or output: the port of ours and what it is subscribed to.
pub(super) struct Opened {
    pub(super) id: String,
    pub(super) own_port: c_int,
    pub(super) address: Addr,
}

pub(super) struct InputEntry {
    pub(super) opened: Opened,
    pub(super) handler: MidiInputHandler,
}

/// The sequencer client and what is open on it, shared by the backend, its ports and the
/// reader thread.
pub(super) struct Client {
    alsa: &'static Asound,
    seq: Mutex<Seq>,
    own_client: c_int,
    announce_port: c_int,
    /// The sequencer's UMP functions, when the client is a UMP one.
    ump: Option<&'static AsoundUmp>,
    pub(super) inputs: Mutex<Vec<InputEntry>>,
    pub(super) outputs: Mutex<Vec<Opened>>,
    pub(super) watchers: Watchers,
}

impl Client {
    /// Opens the sequencer as `client_name`, with a port of ours that hears the system's
    /// announcements of clients and ports coming and going.
    pub(super) fn open(alsa: &'static Asound, client_name: &str) -> MidiResult<Client> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: an out handle and the default sequencer's name.
        let result =
            unsafe { (alsa.snd_seq_open)(&mut raw, c"default".as_ptr(), OPEN_DUPLEX, NONBLOCK) };
        let Some(seq) = NonNull::new(raw).filter(|_| result >= 0) else {
            return Err(MidiError::Unavailable(format!(
                "there is no ALSA sequencer (status {result})"
            )));
        };
        let name = c_string(client_name);
        // SAFETY: the open sequencer and a NUL-terminated name.
        let own_client = unsafe {
            (alsa.snd_seq_set_client_name)(seq.as_ptr(), name.as_ptr());
            (alsa.snd_seq_client_id)(seq.as_ptr())
        };
        let ump = AsoundUmp::get().ok().filter(|ump| {
            // SAFETY: the open sequencer, used by nothing else yet.
            unsafe { enable_ump(alsa, ump, seq.as_ptr(), own_client) }
        });
        if ump.is_none() {
            log::info!("the ALSA sequencer carries no MIDI 2.0 here; MIDI out is MIDI 1.0");
        }
        let mut client = Client {
            alsa,
            seq: Mutex::new(Seq(seq)),
            own_client,
            announce_port: -1,
            ump,
            inputs: Mutex::new(Vec::new()),
            outputs: Mutex::new(Vec::new()),
            watchers: Watchers::default(),
        };
        client.announce_port = client.create_port("Announcements", true)?;
        if let Err(error) = client.subscribe(
            client.announce_port,
            Addr {
                client: CLIENT_SYSTEM as u8,
                port: PORT_SYSTEM_ANNOUNCE as u8,
            },
            true,
        ) {
            log::warn!("no ALSA port announcements, so no MIDI hot-plug: {error}");
        }
        Ok(client)
    }

    /// Whether the client sends MIDI 2.0 packets as such.
    pub(super) fn sends_ump(&self) -> bool {
        self.ump.is_some()
    }

    pub(super) fn list(&self, input: bool) -> Vec<Listed> {
        let alsa = self.alsa;
        let wanted = if input {
            CAP_READ | CAP_SUBS_READ
        } else {
            CAP_WRITE | CAP_SUBS_WRITE
        };
        let mut client_info = std::ptr::null_mut();
        let mut port_info = std::ptr::null_mut();
        // SAFETY: out pointers, freed below.
        unsafe {
            (alsa.snd_seq_client_info_malloc)(&mut client_info);
            (alsa.snd_seq_port_info_malloc)(&mut port_info);
        }
        let mut raw = Vec::new();
        if !client_info.is_null() && !port_info.is_null() {
            let seq = self.seq.lock();
            // SAFETY: the open sequencer under its lock, and the info structs it fills.
            unsafe {
                (alsa.snd_seq_client_info_set_client)(client_info, -1);
                while (alsa.snd_seq_query_next_client)(seq.0.as_ptr(), client_info) >= 0 {
                    let client = (alsa.snd_seq_client_info_get_client)(client_info);
                    if client == CLIENT_SYSTEM || client == self.own_client {
                        continue;
                    }
                    let client_name =
                        CStr::from_ptr((alsa.snd_seq_client_info_get_name)(client_info))
                            .to_string_lossy()
                            .into_owned();
                    let kernel = (alsa.snd_seq_client_info_get_type)(client_info) == KERNEL_CLIENT;
                    (alsa.snd_seq_port_info_set_client)(port_info, client);
                    (alsa.snd_seq_port_info_set_port)(port_info, -1);
                    while (alsa.snd_seq_query_next_port)(seq.0.as_ptr(), port_info) >= 0 {
                        let caps = (alsa.snd_seq_port_info_get_capability)(port_info);
                        if caps & wanted != wanted || caps & CAP_NO_EXPORT != 0 {
                            continue;
                        }
                        raw.push(RawPort {
                            client_name: client_name.clone(),
                            port_name: CStr::from_ptr((alsa.snd_seq_port_info_get_name)(port_info))
                                .to_string_lossy()
                                .into_owned(),
                            address: Addr {
                                client: client as u8,
                                port: (alsa.snd_seq_port_info_get_port)(port_info) as u8,
                            },
                            kernel,
                        });
                    }
                }
            }
        }
        // SAFETY: allocated above (free takes null too).
        unsafe {
            if !client_info.is_null() {
                (alsa.snd_seq_client_info_free)(client_info);
            }
            if !port_info.is_null() {
                (alsa.snd_seq_port_info_free)(port_info);
            }
        }
        name_ports(raw, input)
    }

    pub(super) fn find(&self, id: &str, input: bool) -> MidiResult<Listed> {
        self.list(input)
            .into_iter()
            .find(|port| port.info.id == id)
            .ok_or_else(|| MidiError::NoSuchPort(id.to_owned()))
    }

    /// A private port of ours: only our own subscriptions reach it.
    pub(super) fn create_port(&self, name: &str, input: bool) -> MidiResult<c_int> {
        let caps = if input { CAP_WRITE } else { CAP_READ } | CAP_NO_EXPORT;
        let name = c_string(name);
        let seq = self.seq.lock();
        // SAFETY: the open sequencer under its lock and a NUL-terminated name.
        let port = unsafe {
            (self.alsa.snd_seq_create_simple_port)(
                seq.0.as_ptr(),
                name.as_ptr(),
                caps,
                TYPE_MIDI_GENERIC | TYPE_APPLICATION,
            )
        };
        if port < 0 {
            return Err(os_error("creating an ALSA sequencer port", port));
        }
        Ok(port)
    }

    pub(super) fn delete_port(&self, port: c_int) {
        let seq = self.seq.lock();
        // SAFETY: the open sequencer and a port of ours; its subscriptions go with it.
        unsafe { (self.alsa.snd_seq_delete_simple_port)(seq.0.as_ptr(), port) };
    }

    /// Subscribes our port to (or from) `address`. Already subscribed is fine.
    pub(super) fn subscribe(&self, own_port: c_int, address: Addr, input: bool) -> MidiResult<()> {
        let seq = self.seq.lock();
        let (client, port) = (c_int::from(address.client), c_int::from(address.port));
        // SAFETY: the open sequencer under its lock.
        let result = unsafe {
            if input {
                (self.alsa.snd_seq_connect_from)(seq.0.as_ptr(), own_port, client, port)
            } else {
                (self.alsa.snd_seq_connect_to)(seq.0.as_ptr(), own_port, client, port)
            }
        };
        if result < 0 && result != -libc::EBUSY {
            return Err(os_error("subscribing to an ALSA sequencer port", result));
        }
        Ok(())
    }

    fn unsubscribe(&self, own_port: c_int, address: Addr, input: bool) {
        let seq = self.seq.lock();
        let (client, port) = (c_int::from(address.client), c_int::from(address.port));
        // SAFETY: the open sequencer under its lock; a subscription that is gone already
        // fails harmlessly.
        unsafe {
            if input {
                (self.alsa.snd_seq_disconnect_from)(seq.0.as_ptr(), own_port, client, port);
            } else {
                (self.alsa.snd_seq_disconnect_to)(seq.0.as_ptr(), own_port, client, port);
            }
        }
    }

    /// Subscribes the opened ports again whose ID now names another address (a device
    /// plugged back in), or that came back at their old one.
    fn resubscribe(&self) {
        for input in [true, false] {
            let listed = self.list(input);
            let mut moved = Vec::new();
            let mut collect = |opened: &mut Opened| {
                if let Some(port) = listed.iter().find(|port| port.info.id == opened.id) {
                    moved.push((opened.own_port, opened.address, port.address));
                    opened.address = port.address;
                }
            };
            if input {
                self.inputs
                    .lock()
                    .iter_mut()
                    .for_each(|entry| collect(&mut entry.opened));
            } else {
                self.outputs.lock().iter_mut().for_each(&mut collect);
            }
            for (own_port, old, new) in moved {
                if old != new {
                    self.unsubscribe(own_port, old, input);
                }
                if let Err(error) = self.subscribe(own_port, new, input) {
                    log::warn!("{error}");
                }
            }
        }
    }

    /// Sends one event from our port to its subscribers now, waiting for room until
    /// `deadline`.
    pub(super) fn output(&self, own_port: c_int, event: &mut Event, deadline: Instant) -> bool {
        event.source.port = own_port as u8;
        event.dest = Addr {
            client: ADDRESS_SUBSCRIBERS,
            port: ADDRESS_UNKNOWN,
        };
        event.queue = QUEUE_DIRECT;
        loop {
            let result = {
                let seq = self.seq.lock();
                // SAFETY: the open sequencer under its lock and a complete event (a
                // variable one's bytes outlive the call).
                unsafe { (self.alsa.snd_seq_event_output_direct)(seq.0.as_ptr(), event) }
            };
            if result >= 0 {
                return true;
            }
            if !(result == -libc::EAGAIN || result == -libc::ENOMEM) || Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(OUTPUT_RETRY);
        }
    }

    /// Sends `words`, whole packets, from our port to its subscribers now, one event a
    /// packet, waiting for room until `deadline`. A UMP client's only.
    pub(super) fn output_ump(
        &self,
        own_port: c_int,
        words: &[u32],
        deadline: Instant,
    ) -> MidiResult<()> {
        let Some(ump) = self.ump else {
            return Err(MidiError::InvalidMessage);
        };
        if !whole_packets(words) {
            return Err(MidiError::InvalidMessage);
        }
        for packet in nova_midi::ump::packets(words) {
            let mut event = UmpEvent {
                flags: EVENT_UMP,
                queue: QUEUE_DIRECT,
                source: Addr {
                    client: self.own_client as u8,
                    port: own_port as u8,
                },
                dest: Addr {
                    client: ADDRESS_SUBSCRIBERS,
                    port: ADDRESS_UNKNOWN,
                },
                ..UmpEvent::default()
            };
            event.ump[..packet.len()].copy_from_slice(packet);
            loop {
                let result = {
                    let seq = self.seq.lock();
                    // SAFETY: the open UMP sequencer under its lock and a complete event.
                    unsafe { (ump.snd_seq_ump_event_output_direct)(seq.0.as_ptr(), &mut event) }
                };
                if result >= 0 {
                    break;
                }
                if !(result == -libc::EAGAIN || result == -libc::ENOMEM)
                    || Instant::now() >= deadline
                {
                    return Err(os_error("sending a MIDI 2.0 packet", result));
                }
                std::thread::sleep(OUTPUT_RETRY);
            }
        }
        Ok(())
    }
}

/// Makes the client a UMP MIDI 2.0 one that takes events unconverted. True when the
/// kernel carries UMP; otherwise the client is left (or put back) as a MIDI 1.0 one.
///
/// # Safety
///
/// `seq` is an open sequencer nothing else uses during the call.
unsafe fn enable_ump(alsa: &Asound, ump: &AsoundUmp, seq: *mut Opaque, own_client: c_int) -> bool {
    let mut info = std::ptr::null_mut();
    // SAFETY: an out pointer, freed below.
    unsafe { (alsa.snd_seq_client_info_malloc)(&mut info) };
    if info.is_null() {
        return false;
    }
    // SAFETY: the caller's sequencer and the info struct allocated above; the probe's
    // buffer has room for the endpoint info the kernel would copy.
    let enabled = unsafe {
        let set = |version: c_int| {
            (ump.snd_seq_get_client_info)(seq, info) >= 0 && {
                (ump.snd_seq_client_info_set_midi_version)(info, version);
                (ump.snd_seq_client_info_set_ump_conversion)(
                    info,
                    c_int::from(version == CLIENT_LEGACY_MIDI),
                );
                (ump.snd_seq_set_client_info)(seq, info) >= 0
            }
        };
        let taken = set(CLIENT_UMP_MIDI_2_0)
            && (ump.snd_seq_get_client_info)(seq, info) >= 0
            && (ump.snd_seq_client_info_get_midi_version)(info) == CLIENT_UMP_MIDI_2_0;
        let mut endpoint = [0u8; UMP_ENDPOINT_INFO_BYTES];
        let carried = taken
            && kernel_carries_ump((ump.snd_seq_get_ump_endpoint_info)(
                seq,
                own_client,
                endpoint.as_mut_ptr().cast(),
            ));
        if taken && !carried {
            // The kernel took the version but has no UMP sequencer: it would read and
            // drop events in the wrong size.
            set(CLIENT_LEGACY_MIDI);
        }
        carried
    };
    // SAFETY: allocated above.
    unsafe { (alsa.snd_seq_client_info_free)(info) };
    enabled
}

/// What asking for our own client's UMP endpoint answers: nothing to tell (`ENODEV`) from
/// a kernel with the UMP sequencer, an unknown request (`ENOTTY`) from one without.
fn kernel_carries_ump(probe: c_int) -> bool {
    probe >= 0 || probe == -libc::ENODEV
}

/// One event as read, copied out of alsa-lib's buffer.
enum Received {
    Legacy(Event),
    Ump(UmpEvent),
}

impl Received {
    fn dest(&self) -> Addr {
        match self {
            Self::Legacy(event) => event.dest,
            Self::Ump(event) => event.dest,
        }
    }

    fn source(&self) -> Addr {
        match self {
            Self::Legacy(event) => event.source,
            Self::Ump(event) => event.source,
        }
    }
}

/// The words of the packet a UMP event carries, as its message type sizes it.
fn packet_words(event: &UmpEvent) -> &[u32] {
    &event.ump[..MessageType::of(event.ump[0]).words()]
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: the open sequencer, closed once; its ports and subscriptions go with it.
        unsafe { (self.alsa.snd_seq_close)(self.seq.get_mut().0.as_ptr()) };
    }
}

/// The reader thread: polls the sequencer and the wake pipe until the pipe has a byte.
pub(super) fn read(client: &Client, wake: OwnedFd) {
    let alsa = client.alsa;
    let mut fds = {
        let seq = client.seq.lock();
        // SAFETY: the open sequencer under its lock; the array has room for `count`.
        unsafe {
            let count =
                (alsa.snd_seq_poll_descriptors_count)(seq.0.as_ptr(), libc::POLLIN).max(0) as usize;
            let mut fds = vec![
                libc::pollfd {
                    fd: -1,
                    events: 0,
                    revents: 0
                };
                count + 1
            ];
            (alsa.snd_seq_poll_descriptors)(
                seq.0.as_ptr(),
                fds[1..].as_mut_ptr(),
                count as c_uint,
                libc::POLLIN,
            );
            fds
        }
    };
    fds[0] = libc::pollfd {
        fd: wake.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut parsers: HashMap<(Addr, Addr), Midi1Parser> = HashMap::new();
    let mut bytes = Vec::with_capacity(64);
    loop {
        // SAFETY: a valid array of descriptors.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            log::error!(
                "the ALSA sequencer reader stopped: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        if fds[0].revents != 0 {
            return;
        }
        let mut ports_changed = false;
        let mut own_ports_changed = false;
        loop {
            let event = {
                let seq = client.seq.lock();
                let mut event: *mut Event = std::ptr::null_mut();
                // SAFETY: the open sequencer under its lock; the event stays valid until the
                // next input call, which needs the lock, so it is copied out (with a
                // variable event's bytes) before the lock goes.
                unsafe {
                    let result = (alsa.snd_seq_event_input)(seq.0.as_ptr(), &mut event);
                    if result == -libc::ENOSPC {
                        // Our queue overflowed and was emptied: SysEx being put together
                        // has a gap now.
                        log::warn!("MIDI input overflowed; messages were lost");
                        parsers.clear();
                        continue;
                    }
                    let Some(event) = event.as_ref().filter(|_| result >= 0) else {
                        break;
                    };
                    bytes.clear();
                    if event.flags & EVENT_UMP != 0 {
                        if client.ump.is_none() {
                            // The kernel gives a MIDI 1.0 client no packets; one that came
                            // would be in a cell too short to read it from.
                            continue;
                        }
                        // A UMP client reads every event in a cell of a UMP event's size.
                        Received::Ump(*std::ptr::from_ref(event).cast::<UmpEvent>())
                    } else {
                        if event.kind == kind::SYSEX {
                            bytes.extend_from_slice(event.ext());
                        } else {
                            decode(event, &mut bytes);
                        }
                        Received::Legacy(*event)
                    }
                }
            };
            if let Received::Legacy(event) = &event
                && c_int::from(event.dest.port) == client.announce_port
            {
                let about_us = c_int::from(event.byte(0)) == client.own_client;
                let port_event = (kind::CLIENT_START..=kind::PORT_CHANGE).contains(&event.kind);
                ports_changed |= port_event && !about_us;
                own_ports_changed |= port_event && about_us;
                continue;
            }
            if matches!(event, Received::Legacy(_)) && bytes.is_empty() {
                continue;
            }
            let time_ns = nova_format_runtime::clock::now_ns();
            let mut inputs = client.inputs.lock();
            let Some(entry) = inputs
                .iter_mut()
                .find(|entry| c_int::from(event.dest().port) == entry.opened.own_port)
            else {
                continue;
            };
            if let Received::Ump(packet) = &event {
                (entry.handler)(MidiInputEvent::Ump {
                    time_ns,
                    words: packet_words(packet),
                });
                continue;
            }
            // One parser per subscription: a source two of our ports listen to delivers
            // each event once per port, and each delivery is a byte stream of its own.
            let parser = parsers.entry((event.source(), event.dest())).or_default();
            parser.feed(&bytes, |message| {
                (entry.handler)(MidiInputEvent::Midi1 {
                    time_ns,
                    bytes: message,
                });
            });
        }
        if ports_changed {
            client.resubscribe();
        }
        if ports_changed || own_ports_changed {
            let inputs = client.inputs.lock();
            keep_open_subscriptions(
                &mut parsers,
                inputs
                    .iter()
                    .map(|entry| (entry.opened.address, entry.opened.own_port)),
            );
        }
        if ports_changed {
            client.watchers.ports_changed();
        }
    }
}

/// Drops the parsers of subscriptions no open input has any more: an input closed, or its
/// device moved to another address. `open` lists the open subscriptions as (source, our
/// port).
fn keep_open_subscriptions<P>(
    parsers: &mut HashMap<(Addr, Addr), P>,
    open: impl Iterator<Item = (Addr, c_int)>,
) {
    let open: Vec<(Addr, c_int)> = open.collect();
    parsers.retain(|(source, dest), _| open.contains(&(*source, c_int::from(dest.port))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ump_is_used_only_where_the_kernel_has_the_ump_sequencer() {
        assert!(kernel_carries_ump(0));
        assert!(kernel_carries_ump(-libc::ENODEV));
        assert!(!kernel_carries_ump(-libc::ENOTTY));
        assert!(!kernel_carries_ump(-libc::EBADFD));
    }

    #[test]
    fn a_received_packet_is_as_long_as_its_type() {
        let event = |word0: u32| UmpEvent {
            flags: EVENT_UMP,
            ump: [word0, 2, 3, 4],
            ..UmpEvent::default()
        };
        // A MIDI 1.0 channel voice message, a MIDI 2.0 one, and flex data.
        assert_eq!(packet_words(&event(0x2090_3c40)), [0x2090_3c40]);
        assert_eq!(packet_words(&event(0x4090_3c00)), [0x4090_3c00, 2]);
        assert_eq!(packet_words(&event(0xd010_0000)), [0xd010_0000, 2, 3, 4]);
    }

    #[test]
    fn parsers_go_with_their_subscriptions() {
        let device = Addr {
            client: 24,
            port: 0,
        };
        let moved = Addr {
            client: 28,
            port: 0,
        };
        let ours = |port| Addr { client: 128, port };
        let mut parsers = HashMap::from([
            ((device, ours(1)), ()),
            ((device, ours(2)), ()),
            ((moved, ours(3)), ()),
        ]);
        // Port 2 closed; the device on port 3 now has another address.
        keep_open_subscriptions(
            &mut parsers,
            [
                (device, 1),
                (
                    Addr {
                        client: 32,
                        port: 0,
                    },
                    3,
                ),
            ]
            .into_iter(),
        );
        assert_eq!(parsers.into_keys().collect::<Vec<_>>(), [(device, ours(1))]);
    }

    #[test]
    fn port_ids_name_client_and_port_with_repeats_numbered() {
        let raw = |client: &str, port: &str, n: u8| RawPort {
            client_name: client.into(),
            port_name: port.into(),
            address: Addr { client: n, port: 0 },
            kernel: true,
        };
        let ports = name_ports(
            vec![
                raw("Launchkey MK3", "Launchkey MK3 MIDI 1", 24),
                raw("Midi Through", "Midi Through Port-0", 14),
                raw("nanoKEY2", "nanoKEY2 MIDI 1", 28),
                raw("nanoKEY2", "nanoKEY2 MIDI 1", 32),
                raw("FLUID Synth (1234)", "Synth input port (1234:0)", 128),
            ],
            true,
        );
        let ids: Vec<&str> = ports.iter().map(|p| p.info.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Launchkey MK3:Launchkey MK3 MIDI 1",
                "Midi Through:Midi Through Port-0",
                "nanoKEY2:nanoKEY2 MIDI 1",
                "nanoKEY2:nanoKEY2 MIDI 1#2",
                "FLUID Synth (1234):Synth input port (1234:0)",
            ]
        );
        let names: Vec<&str> = ports.iter().map(|p| p.info.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Launchkey MK3 MIDI 1",
                "Midi Through Port-0",
                "nanoKEY2 MIDI 1",
                "nanoKEY2 MIDI 1 (2)",
                "FLUID Synth (1234): Synth input port (1234:0)",
            ]
        );
        assert!(
            ports
                .iter()
                .all(|p| p.info.is_input && p.info.api == MidiApi::AlsaSeq)
        );
        assert_eq!(
            ports[3].address,
            Addr {
                client: 32,
                port: 0
            }
        );
    }
}
