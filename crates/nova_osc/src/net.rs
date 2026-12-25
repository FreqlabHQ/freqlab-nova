//! UDP transport: [`OscReceiver`] (a thread that receives, validates and queues
//! messages for the audio thread's [`OscInbox`]) and [`OscSender`] (direct sends, or a
//! thread that sends what the audio thread puts in an [`OscOutbox`]).
//!
//! Both bind 127.0.0.1 unless the caller chooses another address
//! ([`ReceiverConfig::with_address`], [`OscSender::connect_from`]).

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use nova_sync::SlotError;

use crate::decode::{OscMessageRef, OscPacketRef};
use crate::encode::encode_message;
use crate::error::{NetError, OscError};
use crate::owned::OscPacket;
use crate::queue::{Consumer, Producer, packet_queue};
use crate::types::{OscArgRef, OscTimeTag};

/// The largest UDP payload over IPv4.
const MAX_DATAGRAM: usize = 65_507;
/// How often the receiver thread checks for shutdown if the wake-up datagram is lost.
const RECEIVE_TIMEOUT: Duration = Duration::from_millis(200);
/// How long the receiver thread waits after a socket error, so a socket that keeps
/// failing doesn't spin it.
const ERROR_BACKOFF: Duration = Duration::from_millis(10);

/// Counters a receiver keeps (read them from any thread).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReceiverStats {
    /// Datagrams received and handled. A snapshot has every other count for these
    /// datagrams (and perhaps some for the one being handled).
    pub packets: u64,
    /// Messages handed to the inbox or handler.
    pub messages: u64,
    /// Datagrams that weren't valid OSC (dropped whole).
    pub malformed: u64,
    /// Messages dropped because the inbox was full (the audio thread didn't drain it).
    pub dropped_full: u64,
    /// Messages dropped because they were larger than `max_message_size`.
    pub dropped_oversize: u64,
    /// Socket errors other than timeouts.
    pub socket_errors: u64,
}

#[derive(Default)]
struct ReceiverCounters {
    packets: AtomicU64,
    messages: AtomicU64,
    malformed: AtomicU64,
    dropped_full: AtomicU64,
    dropped_oversize: AtomicU64,
    socket_errors: AtomicU64,
}

impl ReceiverCounters {
    fn snapshot(&self) -> ReceiverStats {
        // First, and acquired: the receiving thread counts a datagram after the rest of
        // its counts, with release, so these include them.
        let packets = self.packets.load(Ordering::Acquire);
        ReceiverStats {
            packets,
            messages: self.messages.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            dropped_full: self.dropped_full.load(Ordering::Relaxed),
            dropped_oversize: self.dropped_oversize.load(Ordering::Relaxed),
            socket_errors: self.socket_errors.load(Ordering::Relaxed),
        }
    }
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Where and how an [`OscReceiver`] listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiverConfig {
    /// The address to bind. 127.0.0.1 unless chosen with [`ReceiverConfig::with_address`].
    pub address: IpAddr,
    /// The UDP port; 0 picks a free one ([`OscReceiver::local_addr`] tells which).
    pub port: u16,
    /// Messages the inbox holds before new ones are dropped.
    pub queue_capacity: usize,
    /// The largest message (in bytes, encoded) the inbox takes; larger ones are dropped
    /// and counted. Each queue slot is this size.
    pub max_message_size: usize,
}

impl ReceiverConfig {
    /// Listens on 127.0.0.1:`port`: only programs on this machine can reach it.
    pub const fn localhost(port: u16) -> Self {
        Self {
            address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            queue_capacity: 256,
            max_message_size: 1024,
        }
    }

    /// Listens on another address instead, e.g. `0.0.0.0` to accept OSC from other
    /// machines. This is the only way to listen beyond this machine.
    pub const fn with_address(mut self, address: IpAddr) -> Self {
        self.address = address;
        self
    }

    /// Sets the inbox's capacity and largest message.
    pub const fn with_queue(mut self, capacity: usize, max_message_size: usize) -> Self {
        self.queue_capacity = capacity;
        self.max_message_size = max_message_size;
        self
    }
}

impl Default for ReceiverConfig {
    fn default() -> Self {
        Self::localhost(0)
    }
}

/// Receives OSC over UDP on a thread of its own. Dropping it stops the thread.
pub struct OscReceiver {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    wake: Option<UdpSocket>,
    counters: Arc<ReceiverCounters>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for OscReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OscReceiver")
            .field("local_addr", &self.local_addr)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl OscReceiver {
    /// Binds the socket and starts the receiving thread. Messages go into the returned
    /// [`OscInbox`], which the audio thread drains without allocating. Bundles are
    /// unpacked into their messages, each with its bundle's time tag.
    ///
    /// Call from the main thread (it opens a socket and starts a thread), for example in
    /// `Dsp::new` or `MainThread::new`, and hand the inbox to the DSP.
    ///
    /// # Errors
    ///
    /// - [`NetError::Io`] when the socket can't be bound (the port is taken, or the address
    ///   isn't this machine's) or configured.
    /// - [`NetError::Thread`] when the receiving thread can't be started.
    pub fn bind(config: ReceiverConfig) -> Result<(Self, OscInbox), NetError> {
        let (mut producer, consumer) = packet_queue(config.queue_capacity, config.max_message_size);
        let counters = Arc::new(ReceiverCounters::default());
        let thread_counters = counters.clone();
        let receiver = Self::start(config, counters.clone(), move |time, message| {
            let raw = message.raw();
            if raw.len() > producer.slot_size() {
                bump(&thread_counters.dropped_oversize);
                return;
            }
            let written = producer.write::<()>(|buf| {
                buf[..raw.len()].copy_from_slice(raw);
                Ok((time, raw.len()))
            });
            match written {
                Ok(()) => bump(&thread_counters.messages),
                Err(_) => bump(&thread_counters.dropped_full),
            }
        })?;
        Ok((receiver, OscInbox { consumer, counters }))
    }

    /// Binds the socket and starts the receiving thread, which calls `handler` with
    /// every message itself (no queue). For main-thread work that may allocate or block
    /// briefly; don't touch the DSP from it.
    ///
    /// # Errors
    ///
    /// - [`NetError::Io`] when the socket can't be bound (the port is taken, or the address
    ///   isn't this machine's) or configured.
    /// - [`NetError::Thread`] when the receiving thread can't be started.
    pub fn bind_with_handler(
        config: ReceiverConfig,
        mut handler: impl FnMut(OscTimeTag, OscMessageRef<'_>) + Send + 'static,
    ) -> Result<Self, NetError> {
        let counters = Arc::new(ReceiverCounters::default());
        let thread_counters = counters.clone();
        Self::start(config, counters, move |time, message| {
            bump(&thread_counters.messages);
            handler(time, message);
        })
    }

    fn start(
        config: ReceiverConfig,
        counters: Arc<ReceiverCounters>,
        mut deliver: impl FnMut(OscTimeTag, OscMessageRef<'_>) + Send + 'static,
    ) -> Result<Self, NetError> {
        let socket = UdpSocket::bind(SocketAddr::new(config.address, config.port))?;
        socket.set_read_timeout(Some(RECEIVE_TIMEOUT))?;
        let local_addr = socket.local_addr()?;
        let wake = socket.try_clone()?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_counters = counters.clone();
        let thread = std::thread::Builder::new()
            .name("nova-osc-receiver".into())
            .spawn(move || {
                let mut buf = vec![0u8; MAX_DATAGRAM];
                while !thread_stop.load(Ordering::Acquire) {
                    match socket.recv(&mut buf) {
                        Ok(n) => {
                            if thread_stop.load(Ordering::Acquire) {
                                break;
                            }
                            match OscPacketRef::parse(&buf[..n]) {
                                Ok(packet) => packet.for_each_message(&mut deliver),
                                Err(_) => bump(&thread_counters.malformed),
                            }
                            // Last, with release (see `ReceiverCounters::snapshot`).
                            thread_counters.packets.fetch_add(1, Ordering::Release);
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::TimedOut
                                    | ErrorKind::Interrupted
                                    // Windows reports an earlier send's ICMP "port
                                    // unreachable" on the next receive.
                                    | ErrorKind::ConnectionReset
                            ) => {}
                        Err(_) => {
                            bump(&thread_counters.socket_errors);
                            std::thread::sleep(ERROR_BACKOFF);
                        }
                    }
                }
            })
            .map_err(NetError::Thread)?;
        Ok(Self {
            local_addr,
            stop,
            wake: Some(wake),
            counters,
            thread: Some(thread),
        })
    }

    /// The address the socket is bound to (with the port chosen when it was 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The receiver's counters so far.
    pub fn stats(&self) -> ReceiverStats {
        self.counters.snapshot()
    }
}

impl Drop for OscReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // An empty datagram to ourselves ends the blocking receive at once; the read
        // timeout ends it anyway if that is lost.
        if let Some(wake) = self.wake.take() {
            let _ = wake.send_to(&[], reachable(self.local_addr));
        }
        if let Some(thread) = self.thread.take() {
            // A panic there was reported when it happened; a drop has nowhere to pass it.
            let _ = thread.join();
        }
    }
}

/// The address to send to so a socket bound to `addr` gets it (the loopback address
/// for an unspecified bind).
fn reachable(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), addr.port())
        }
        _ => addr,
    }
}

/// The audio thread's end of an [`OscReceiver`]: received messages, oldest first.
/// Reading never allocates, locks or makes a system call.
pub struct OscInbox {
    consumer: Consumer,
    counters: Arc<ReceiverCounters>,
}

impl std::fmt::Debug for OscInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OscInbox")
            .field("waiting", &self.len())
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl OscInbox {
    /// Hands the oldest message to `f`. False when there is none.
    pub fn pop(&mut self, f: impl FnOnce(OscTimeTag, OscMessageRef<'_>)) -> bool {
        self.consumer.read(|time, raw| {
            // Validated by the receiver thread before it was queued.
            if let Ok(message) = OscMessageRef::parse(raw) {
                f(time, message);
            }
        })
    }

    /// Hands every queued message to `f`, oldest first, and returns how many there were.
    /// Messages arriving meanwhile wait for the next call, so this always ends.
    pub fn drain(&mut self, mut f: impl FnMut(OscTimeTag, OscMessageRef<'_>)) -> usize {
        let count = self.consumer.len();
        for _ in 0..count {
            self.pop(&mut f);
        }
        count
    }

    /// Messages waiting.
    pub fn len(&self) -> usize {
        self.consumer.len()
    }

    /// True when no message is waiting.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The receiver's counters (atomics; fine to read on the audio thread).
    pub fn stats(&self) -> ReceiverStats {
        self.counters.snapshot()
    }
}

/// Sends OSC over UDP.
///
/// Sending is a system call: call [`OscSender::send`] from the main thread or a worker,
/// and use [`OscSender::spawn`] to send from the audio thread through an [`OscOutbox`].
#[derive(Debug)]
pub struct OscSender {
    socket: UdpSocket,
    target: SocketAddr,
}

impl OscSender {
    /// Sends to `target`, which must be a loopback address (127.0.0.0/8 or ::1), from an
    /// ephemeral port on the loopback interface. Other targets fail with
    /// [`NetError::NotLoopback`]: sending off this machine takes
    /// [`OscSender::connect_from`].
    ///
    /// # Errors
    ///
    /// [`NetError::NotLoopback`] for a target off this machine, and [`NetError::Io`] when
    /// the socket can't be bound or connected.
    pub fn connect(target: SocketAddr) -> Result<Self, NetError> {
        if !target.ip().is_loopback() {
            return Err(NetError::NotLoopback(target));
        }
        let local = match target {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
        };
        Self::connect_from(local, target)
    }

    /// Sends to any `target` from the local address `local` (for example `0.0.0.0:0` to
    /// reach another machine).
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] when the socket can't be bound to `local` or connected to `target`.
    pub fn connect_from(local: SocketAddr, target: SocketAddr) -> Result<Self, NetError> {
        let socket = UdpSocket::bind(local)?;
        socket.connect(target)?;
        Ok(Self { socket, target })
    }

    /// Where packets go.
    pub fn target(&self) -> SocketAddr {
        self.target
    }

    /// The local address packets come from.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] when the OS can't report the socket's address.
    pub fn local_addr(&self) -> Result<SocketAddr, NetError> {
        Ok(self.socket.local_addr()?)
    }

    /// Encodes and sends a message or bundle.
    ///
    /// # Errors
    ///
    /// - [`NetError::Osc`] when the packet can't be encoded (see [`OscPacket::encode`]).
    /// - [`NetError::Osc`] with [`OscError::TooLarge`] when the packet is larger than a UDP
    ///   datagram can hold.
    /// - [`NetError::Io`] when the socket refuses the send (on some systems, also when an
    ///   earlier packet found no one listening).
    pub fn send(&self, packet: &OscPacket) -> Result<(), NetError> {
        let bytes = packet.encode()?;
        self.send_raw(&bytes)
    }

    /// Encodes and sends one message.
    ///
    /// # Errors
    ///
    /// - [`NetError::Osc`] when the message can't be encoded (see [`encode_message`]).
    /// - [`NetError::Osc`] with [`OscError::TooLarge`] when the packet is larger than a UDP
    ///   datagram can hold.
    /// - [`NetError::Io`] when the socket refuses the send (on some systems, also when an
    ///   earlier packet found no one listening).
    pub fn send_message(&self, address: &str, args: &[OscArgRef<'_>]) -> Result<(), NetError> {
        let mut buf = vec![0; crate::encoded_message_len(address, args)];
        let len = encode_message(address, args, &mut buf)?;
        self.send_raw(&buf[..len])
    }

    /// Sends an already encoded packet.
    ///
    /// # Errors
    ///
    /// - [`NetError::Osc`] with [`OscError::TooLarge`] when the packet is larger than a UDP
    ///   datagram can hold.
    /// - [`NetError::Io`] when the socket refuses the send (on some systems, also when an
    ///   earlier packet found no one listening).
    pub fn send_raw(&self, packet: &[u8]) -> Result<(), NetError> {
        if packet.len() > MAX_DATAGRAM {
            return Err(NetError::Osc(OscError::TooLarge));
        }
        self.socket.send(packet)?;
        Ok(())
    }

    /// Moves the sender onto a thread of its own and returns it with an [`OscOutbox`]
    /// that the audio thread writes messages into without allocating. The thread checks
    /// the outbox every `poll` (1–2 ms suits control data) and sends what it finds;
    /// dropping the [`OscSenderThread`] sends what is left and stops it.
    ///
    /// # Errors
    ///
    /// [`NetError::Thread`] when the thread can't be started; the sender is dropped.
    pub fn spawn(
        self,
        queue_capacity: usize,
        max_message_size: usize,
        poll: Duration,
    ) -> Result<(OscSenderThread, OscOutbox), NetError> {
        let (producer, mut consumer) = packet_queue(queue_capacity, max_message_size);
        let counters = Arc::new(SenderCounters::default());
        let thread_counters = counters.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name("nova-osc-sender".into())
            .spawn(move || {
                loop {
                    let stopping = thread_stop.load(Ordering::Acquire);
                    while consumer.read(|_, packet| match self.send_raw(packet) {
                        Ok(()) => bump(&thread_counters.sent),
                        Err(_) => bump(&thread_counters.send_errors),
                    }) {}
                    if stopping {
                        break;
                    }
                    std::thread::park_timeout(poll);
                }
            })
            .map_err(NetError::Thread)?;
        Ok((
            OscSenderThread {
                stop,
                counters: counters.clone(),
                thread: Some(thread),
            },
            OscOutbox { producer, counters },
        ))
    }
}

/// Counters a sender thread keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SenderStats {
    /// Packets sent.
    pub sent: u64,
    /// Sends the socket refused.
    pub send_errors: u64,
    /// Packets the outbox refused because it was full.
    pub dropped_full: u64,
}

#[derive(Default)]
struct SenderCounters {
    sent: AtomicU64,
    send_errors: AtomicU64,
    dropped_full: AtomicU64,
}

impl SenderCounters {
    fn snapshot(&self) -> SenderStats {
        SenderStats {
            sent: self.sent.load(Ordering::Relaxed),
            send_errors: self.send_errors.load(Ordering::Relaxed),
            dropped_full: self.dropped_full.load(Ordering::Relaxed),
        }
    }
}

/// The thread [`OscSender::spawn`] started. Dropping it sends what is queued and stops.
pub struct OscSenderThread {
    stop: Arc<AtomicBool>,
    counters: Arc<SenderCounters>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for OscSenderThread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OscSenderThread")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl OscSenderThread {
    /// The sender's counters so far.
    pub fn stats(&self) -> SenderStats {
        self.counters.snapshot()
    }
}

impl Drop for OscSenderThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // A panic there was reported when it happened; a drop has nowhere to pass it.
            let _ = thread.join();
        }
    }
}

/// The audio thread's way out: messages written here are sent by an
/// [`OscSenderThread`]. Writing encodes straight into a preallocated slot and never
/// allocates, locks or makes a system call.
pub struct OscOutbox {
    producer: Producer,
    counters: Arc<SenderCounters>,
}

impl std::fmt::Debug for OscOutbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OscOutbox")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl OscOutbox {
    /// Queues one message.
    ///
    /// # Errors
    ///
    /// - [`OscError::QueueFull`] when the sender thread hasn't caught up (counted in
    ///   [`SenderStats::dropped_full`]).
    /// - [`OscError::BufferTooSmall`] when the message is larger than the slot size.
    /// - [`OscError::InvalidString`] or [`OscError::TooLarge`] when the message can't be
    ///   encoded (see [`encode_message`]).
    pub fn push(&mut self, address: &str, args: &[OscArgRef<'_>]) -> Result<(), OscError> {
        self.push_with(|buf| encode_message(address, args, buf))
    }

    /// Queues a packet that `encode` writes into the slot (returning its length), for
    /// bundles built with [`crate::BundleWriter`].
    ///
    /// # Errors
    ///
    /// [`OscError::QueueFull`] when the sender thread hasn't caught up (counted in
    /// [`SenderStats::dropped_full`]), or the error `encode` returned.
    pub fn push_with(
        &mut self,
        encode: impl FnOnce(&mut [u8]) -> Result<usize, OscError>,
    ) -> Result<(), OscError> {
        match self
            .producer
            .write(|buf| encode(buf).map(|len| (OscTimeTag::IMMEDIATELY, len)))
        {
            Ok(()) => Ok(()),
            Err(SlotError::Full) => {
                bump(&self.counters.dropped_full);
                Err(OscError::QueueFull)
            }
            Err(SlotError::Fill(e)) => Err(e),
        }
    }

    /// The sender's counters (atomics; fine to read on the audio thread).
    pub fn stats(&self) -> SenderStats {
        self.counters.snapshot()
    }
}
