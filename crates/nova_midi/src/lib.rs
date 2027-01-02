//! MIDI for Nova plugins and tools, with no dependencies (re-exported as
//! `nova_plugin::midi`, which adds note names and controller numbers):
//!
//! - [`file`](mod@file): Standard MIDI Files (formats 0, 1 and 2), read and written, with typed
//!   meta events, the tempo map and note pairing; [`file::sequence`] edits a track.
//! - [`ump`]: MIDI 2.0 Universal MIDI Packets: the packet model, MIDI 1.0 ↔ 2.0 value
//!   scaling and default translation (with (N)RPN and bank folding), SysEx7 reassembly,
//!   UMP stream messages and protocol negotiation, and a byte stream reader.
//! - [`message`]: MIDI 1.0 messages built as bytes (channel, mode, bank select, system,
//!   GM/master volume/MMC/MTC SysEx) and described as text.
//! - [`names`]: note names with sharps or flats, General MIDI instrument, family and
//!   percussion names, controller names.
//! - [`rpn`]: registered and non-registered parameter numbers, read from controllers
//!   ([`ParameterNumbers`]) and written as them.
//! - [`ci`]: MIDI-CI (Capability Inquiry): every MIDI-CI 1.2 message, a responder
//!   (discovery, profiles, property exchange, process inquiry, endpoint) and an initiator
//!   (discovering and querying other devices).
//! - [`state`]: per-channel MIDI state (notes, controllers, program, bend, pressure,
//!   (N)RPNs), fed from MIDI 1.0 or UMP, reported for MIDI-CI process inquiry.
//! - [`mpe`]: sending MPE configuration, pitch-bend ranges and (N)RPNs, assigning member
//!   channels to outgoing notes, merging MPE sources, and 14-bit MPE values.
//! - [`arp`]: an arpeggiator playing the held notes in time with the host's beat.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]

pub mod arp;
pub mod ci;
pub mod file;
pub mod message;
pub mod mpe;
pub mod names;
pub mod rpn;
pub mod state;
pub mod ump;

pub use rpn::{ParameterNumberChange, ParameterNumbers};
