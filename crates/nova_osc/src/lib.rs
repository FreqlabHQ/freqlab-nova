//! Open Sound Control (OSC 1.0) for Nova plugins.
//!
//! **Opt-in, and it opens a socket.** Nova itself makes no network calls, and no Nova
//! template uses this crate. [`OscReceiver::bind`] and [`OscSender::connect`] open a UDP
//! socket on 127.0.0.1 unless the plugin chooses another address explicitly
//! ([`ReceiverConfig::with_address`], [`OscSender::connect_from`]). Tell users when a
//! plugin listens on the network: hosts and firewalls may ask them, and some hosts
//! sandbox plugins away from sockets.
//!
//! What's here:
//!
//! - **Codec.** Messages and bundles with the argument types `i f s b` and the common
//!   extensions `T F N I h d t c r m` (arrays `[ ]` are refused).
//!   [`OscPacketRef::parse`] validates a packet and borrows from it without allocating;
//!   malformed input is an [`OscError`], never a panic, and bundle nesting is limited to
//!   [`MAX_BUNDLE_DEPTH`]. [`encode_message`] and [`BundleWriter`] encode into a
//!   caller's buffer without allocating; [`OscMessage`], [`OscBundle`] and [`OscPacket`]
//!   are owned forms for other threads.
//! - **Address patterns.** [`pattern::matches`] implements `?`, `*`, `[...]` (ranges and
//!   `!`) and `{a,b}`. A match costs at most [`pattern::MAX_STEPS`] byte comparisons
//!   whatever the pattern, so it is safe on the audio thread.
//! - **Receiving.** [`OscReceiver::bind`] starts a thread that receives datagrams,
//!   validates them, unpacks bundles and queues each message (with its bundle's time
//!   tag) for the audio thread, which reads them from an [`OscInbox`] without
//!   allocating, locking or making system calls. A full inbox drops new messages and
//!   counts them ([`ReceiverStats`]). [`OscReceiver::bind_with_handler`] calls a closure
//!   on the receiving thread instead.
//! - **Sending.** [`OscSender`] sends from the calling thread; [`OscSender::spawn`] moves
//!   it to a thread fed by an [`OscOutbox`] the audio thread writes into without
//!   allocating.
//!
//! ```no_run
//! use nova_osc::{OscReceiver, ReceiverConfig, OscSender, OscArgRef};
//!
//! // Main thread: listen on 127.0.0.1:9000 and give the inbox to the DSP.
//! let (receiver, mut inbox) = OscReceiver::bind(ReceiverConfig::localhost(9000))?;
//!
//! // Audio thread, once per block: no allocation, and a bounded cost per message.
//! let mut cutoff = 1_000.0;
//! inbox.drain(|_time, message| {
//!     if message.matches("/filter/cutoff") {
//!         if let Some(value) = message.arg(0).and_then(|a| a.as_f32()) {
//!             cutoff = value;
//!         }
//!     }
//! });
//!
//! // Anywhere but the audio thread: send to another program on this machine.
//! let sender = OscSender::connect("127.0.0.1:9001".parse().unwrap())?;
//! sender.send_message("/meter/level", &[OscArgRef::Float(0.5)])?;
//! # drop(receiver);
//! # Ok::<(), nova_osc::NetError>(())
//! ```
//!
//! Time tags are delivered, not scheduled: the DSP decides what a future time tag means
//! (compare it with [`OscTimeTag::now`] on another thread, or apply at once).
//! OSC 1.1's `//` path wildcard isn't supported.

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod decode;
mod encode;
mod error;
mod net;
mod owned;
pub mod pattern;
mod queue;
mod types;

pub use decode::{
    MAX_BUNDLE_DEPTH, OscArgs, OscBundleRef, OscElements, OscMessageRef, OscPacketRef,
};
pub use encode::{BundleWriter, encode_message, encoded_message_len};
pub use error::{NetError, OscError};
pub use net::{
    OscInbox, OscOutbox, OscReceiver, OscSender, OscSenderThread, ReceiverConfig, ReceiverStats,
    SenderStats,
};
pub use owned::{OscBundle, OscMessage, OscPacket};
pub use types::{OscArg, OscArgRef, OscColor, OscMidi, OscTimeTag};
