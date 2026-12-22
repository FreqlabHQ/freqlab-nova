//! Lock-free primitives for sharing data between the audio thread and other threads.
//!
//! Every type here is safe to use from the audio thread on the side marked
//! `[audio-thread]` in its docs: those calls never allocate, free, lock, block or make a
//! system call. Allocation happens once, in the constructor, on another thread.
//!
//! | Type | Moves | Typical use |
//! | --- | --- | --- |
//! | [`SpscRing`] | values of any `Send` type, FIFO, through a shared reference | editor notes and messages, task results |
//! | [`spsc::channel`] | owned values, FIFO, through split producer/consumer halves | graph commands and garbage |
//! | [`FrameRing`] | variable-length byte messages with a header each, whole, by slice copy | binary messages and SysEx between the editor and the DSP |
//! | [`slot_ring`](fn@slot_ring) | packets written in place into preallocated slots | OSC packets |
//! | [`Handoff`] | the latest boxed value, with a return path for the old one | prepared plugin data, impulse responses |
//! | [`SeqCounter`] | nothing itself; tells readers whether a group of atomics was read whole | whole-state loads into a parameter store |
//! | [`audio_ring`](fn@audio_ring) | audio frames, FIFO, through split producer/consumer halves | disk streaming and recording |
//! | [`SampleRing`] | `f32` samples, overwriting the oldest, never waiting for readers | audio taps for meters and analysis |
//!
//! The crate has no dependencies so that `cargo miri test -p nova_sync` can check it for
//! undefined behaviour and loom can model-check its orderings (`tests/loom.rs`, built with
//! `--cfg loom`).

mod audio_ring;
mod cache_padded;
mod frame_ring;
mod handoff;
mod primitives;
mod ring;
mod sample_ring;
mod seq;
mod slot_ring;
pub mod spsc;

pub use audio_ring::{AudioConsumer, AudioProducer, audio_ring};
pub use cache_padded::CachePadded;
pub use frame_ring::{Frame, FrameRing};
pub use handoff::{BoxSlot, Handoff};
pub use ring::SpscRing;
pub use sample_ring::SampleRing;
pub use seq::SeqCounter;
pub use slot_ring::{SlotError, SlotReader, SlotWriter, slot_ring};
