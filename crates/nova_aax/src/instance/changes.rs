//! The host's values on their way to the plug-in, and the packets that say when each may
//! reach it.
//!
//! Pro Tools sets a value on the main thread (`UpdateParameterNormalizedValue`) a buffer or
//! two before the audio it belongs to. The value is queued here at once, numbered, but
//! the algorithm only takes it once a packet releases its number: `GenerateCoefficients`
//! posts the latest number to a buffered data-in port, and the host delivers that packet
//! with the block it belongs to. So automation lands on the block it was written for, as
//! the AAX Library's packets make it.

use std::sync::atomic::{AtomicU64, Ordering};

use nova_sync::SpscRing;

use super::RING_CAPACITY;

/// A value the host set, on its way to the plug-in: the core's ID and plain value, and
/// its number in the order the host set values.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Change {
    pub(crate) param_id: u32,
    pub(crate) value: f64,
    pub(crate) seq: u64,
}

/// The data-in packet that releases changes: every change numbered up to `released` may
/// reach the plug-in. The host zeroes the port's memory until the first packet.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ReleasePacket {
    pub(crate) released: u64,
}

/// The audio thread's side of the release: the highest number a packet has released, and
/// a change taken from the ring that its packet hasn't released yet.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    released: u64,
    held: Option<Change>,
    /// Frames rendered while `held` waited.
    waited: u32,
}

/// The host's values on their way to the plug-in, counted at both ends, so the main
/// thread knows how far the plug-in has taken them without watching the ring.
pub(crate) struct HostChanges {
    ring: SpscRing<Change>,
    /// Changes queued, by the main thread; also the last change's number.
    sent: AtomicU64,
    /// Changes the plug-in has taken: published once the block or flush that handed
    /// them over has returned.
    taken: AtomicU64,
    /// The number the last packet released.
    posted: AtomicU64,
}

impl HostChanges {
    pub(super) fn new() -> Self {
        Self {
            ring: SpscRing::new(RING_CAPACITY),
            sent: AtomicU64::new(0),
            taken: AtomicU64::new(0),
            posted: AtomicU64::new(0),
        }
    }

    /// Queues a value; false when the ring is full. `[main-thread]`
    pub(super) fn push(&self, param_id: u32, value: f64) -> bool {
        let seq = self.sent.load(Ordering::Acquire) + 1;
        let pushed = self.ring.push(Change {
            param_id,
            value,
            seq,
        });
        if pushed {
            self.sent.store(seq, Ordering::Release);
        }
        pushed
    }

    /// The packet that releases every change queued so far, or `None` when the last one
    /// posted already does. `[main-thread]`
    pub(crate) fn next_packet(&self) -> Option<ReleasePacket> {
        let sent = self.sent();
        (self.posted.swap(sent, Ordering::AcqRel) != sent)
            .then_some(ReleasePacket { released: sent })
    }

    /// Whether a change is queued that the plug-in hasn't taken.
    pub(crate) fn has_pending(&self) -> bool {
        !self.has_taken(self.sent())
    }

    /// Hands `take` the changes `packet` (the port's latest, or none yet) has released, in
    /// order, and returns how many, for [`taken`](Self::taken) once the plug-in has them.
    /// A change left waiting longer than [`crate::quirks::PACKET_WAIT_LIMIT`] frames is
    /// released anyway. `[realtime-safe]`
    pub(crate) fn drain_released(
        &self,
        gate: &mut Gate,
        packet: Option<ReleasePacket>,
        frames: u32,
        mut take: impl FnMut(Change),
    ) -> u64 {
        if let Some(packet) = packet {
            gate.released = gate.released.max(packet.released);
        }
        let overdue = crate::quirks::release_overdue(gate.waited);
        let mut count = 0;
        loop {
            let Some(change) = gate.held.take().or_else(|| self.ring.pop()) else {
                gate.waited = 0;
                break;
            };
            if change.seq <= gate.released || overdue {
                take(change);
                count += 1;
            } else {
                gate.held = Some(change);
                gate.waited = gate.waited.saturating_add(frames);
                break;
            }
        }
        count
    }

    /// Hands `take` every queued change, released or not (a flush outside a block, where
    /// there is no audio to be early for), and returns how many. `[realtime-safe]`
    pub(crate) fn drain_all(&self, gate: &mut Gate, mut take: impl FnMut(Change)) -> u64 {
        let mut count = 0;
        while let Some(change) = gate.held.take().or_else(|| self.ring.pop()) {
            gate.released = gate.released.max(change.seq);
            take(change);
            count += 1;
        }
        gate.waited = 0;
        count
    }

    /// The plug-in has taken `count` more changes. `[realtime-safe]`
    pub(crate) fn taken(&self, count: u64) {
        if count > 0 {
            self.taken.fetch_add(count, Ordering::AcqRel);
        }
    }

    pub(super) fn sent(&self) -> u64 {
        self.sent.load(Ordering::Acquire)
    }

    /// Whether the plug-in has taken the first `sent` changes.
    pub(super) fn has_taken(&self, sent: u64) -> bool {
        self.taken.load(Ordering::Acquire) >= sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drained(
        changes: &HostChanges,
        gate: &mut Gate,
        packet: Option<ReleasePacket>,
        frames: u32,
    ) -> Vec<u64> {
        let mut seen = Vec::new();
        let count = changes.drain_released(gate, packet, frames, |change| seen.push(change.seq));
        changes.taken(count);
        seen
    }

    #[test]
    fn a_change_waits_for_the_packet_that_releases_it() {
        let changes = HostChanges::new();
        let mut gate = Gate::default();
        assert!(changes.push(7, 0.5));
        assert!(changes.push(7, 0.75));
        let packet = changes.next_packet();
        assert_eq!(packet.map(|packet| packet.released), Some(2));
        assert!(changes.next_packet().is_none(), "nothing new to release");
        // The host delivers the packet with a later block: until then nothing is taken.
        assert!(drained(&changes, &mut gate, None, 64).is_empty());
        assert!(changes.has_pending());
        assert_eq!(drained(&changes, &mut gate, packet, 64), [1, 2]);
        assert!(!changes.has_pending());
    }

    #[test]
    fn a_packet_releases_only_the_changes_queued_before_it() {
        let changes = HostChanges::new();
        let mut gate = Gate::default();
        changes.push(1, 0.1);
        let first = changes.next_packet();
        changes.push(1, 0.2);
        assert_eq!(drained(&changes, &mut gate, first, 64), [1]);
        // The port keeps delivering its latest packet: the held change stays held.
        assert!(drained(&changes, &mut gate, first, 64).is_empty());
        let second = changes.next_packet();
        assert_eq!(drained(&changes, &mut gate, second, 64), [2]);
    }

    #[test]
    fn a_change_no_packet_releases_goes_after_the_wait_limit() {
        let changes = HostChanges::new();
        let mut gate = Gate::default();
        changes.push(1, 0.1);
        let block = 512;
        let mut blocks = 0;
        while drained(&changes, &mut gate, None, block).is_empty() {
            blocks += 1;
            assert!(blocks < 1000, "the change was never released");
        }
        assert_eq!(blocks * block, crate::quirks::PACKET_WAIT_LIMIT);
    }

    #[test]
    fn a_flush_takes_every_change_released_or_not() {
        let changes = HostChanges::new();
        let mut gate = Gate::default();
        changes.push(1, 0.1);
        assert!(drained(&changes, &mut gate, None, 64).is_empty());
        changes.push(1, 0.2);
        let mut seen = Vec::new();
        let count = changes.drain_all(&mut gate, |change| seen.push(change.seq));
        changes.taken(count);
        assert_eq!(seen, [1, 2]);
        assert!(!changes.has_pending());
    }
}
