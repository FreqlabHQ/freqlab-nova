//! What the processor dropped or silenced, and how often it says so.
//!
//! A fault that repeats every block (a filter gone unstable, a host queue that stays
//! full) would otherwise write a record per kind per block: hundreds a second, pushing
//! everything else out of the audio thread's log ring. The counts are kept across blocks
//! instead, and reported at most once per second of audio.

use crate::engine::MAX_SYSEX_EVENTS;

/// Counts since the last report, one per kind of loss.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Drops {
    /// Blocks the DSP filled with NaN or infinity; they were silenced.
    pub(super) non_finite_blocks: u32,
    /// Notes that found the note queue full.
    pub(super) notes: u32,
    /// SysEx (host or editor) that didn't fit the block's list or pool.
    pub(super) sysex: u32,
    /// Requests whose answer didn't fit in the queue to the editor.
    pub(super) replies: u32,
    /// Output events the host's queue refused.
    pub(super) refused: u32,
    /// Output events the DSP sent past a list's capacity.
    pub(super) output: u32,
    /// MIDI-CI replies and report messages past what one processor holds waiting.
    pub(super) midi_ci: u32,
    /// Allocations on the audio thread that `NOVA_ALLOC_CHECK=report` counted (debug
    /// builds), and the size of the latest.
    pub(super) allocations: u64,
    pub(super) last_allocation_bytes: usize,
}

/// The queue sizes the warnings quote.
pub(super) struct Capacities {
    pub(super) notes: usize,
    pub(super) output: usize,
}

/// The counts, and when they may next be reported.
pub(super) struct DropReport {
    pub(super) pending: Drops,
    /// Frames of audio between two reports.
    interval: u64,
    /// The position (frames since activation) the next report waits for.
    next_at: u64,
}

impl DropReport {
    /// At most one report per second of audio at `sample_rate`.
    pub(super) fn new(sample_rate: f64) -> Self {
        Self {
            pending: Drops::default(),
            interval: (sample_rate.ceil() as u64).max(1),
            next_at: 0,
        }
    }

    /// `[audio-thread]` The counts to report at `position`, starting them again; `None`
    /// when there is nothing to say or the last report was under a second of audio ago
    /// (the counts keep until then). The first loss is reported in its own block.
    pub(super) fn take_due(&mut self, position: u64) -> Option<Drops> {
        if self.pending == Drops::default() || position < self.next_at {
            return None;
        }
        self.next_at = position + self.interval;
        Some(std::mem::take(&mut self.pending))
    }
}

impl Drops {
    /// `[audio-thread]` One warning per kind lost, through the audio thread's log ring.
    pub(super) fn warn(&self, capacities: &Capacities) {
        if self.non_finite_blocks > 0 {
            nova_log::rtwarn!(
                "the DSP output NaN or infinity in {} blocks; they were silenced (check filter stability and divisions)",
                self.non_finite_blocks
            );
        }
        if self.notes > 0 {
            nova_log::rtwarn!(
                "{} note events dropped (more than {} at one sample)",
                self.notes,
                capacities.notes
            );
        }
        if self.refused > 0 {
            nova_log::rtwarn!(
                "{} output events were refused by the host's event queue (a note end or parameter value the host never saw)",
                self.refused
            );
        }
        if self.sysex > 0 {
            nova_log::rtwarn!(
                "{} SysEx messages dropped (more than {MAX_SYSEX_EVENTS} in a block, or more bytes than the SysEx pool holds)",
                self.sysex
            );
        }
        if self.replies > 0 {
            nova_log::rtwarn!(
                "{} answers to editor requests dropped (the queue to the editor is full)",
                self.replies
            );
        }
        if self.output > 0 {
            nova_log::rtwarn!(
                "{} output events were dropped (more than {} of a kind in a block, or a full SysEx pool)",
                self.output,
                capacities.output
            );
        }
        if self.midi_ci > 0 {
            nova_log::rtwarn!(
                "{} MIDI-CI messages dropped (more replies and reports waiting than one block's backlog holds)",
                self.midi_ci
            );
        }
        if self.allocations > 0 {
            nova_log::rtwarn!(
                "{} allocations on the audio thread (last: {} bytes); see NOVA_ALLOC_CHECK",
                self.allocations,
                self.last_allocation_bytes
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loss_in_every_block_is_reported_once_a_second_with_nothing_uncounted() {
        let mut report = DropReport::new(48_000.0);
        let mut reports = Vec::new();
        // Two seconds of 64-frame blocks, each one silenced.
        for block in 0..1500_u64 {
            report.pending.non_finite_blocks += 1;
            if let Some(drops) = report.take_due(block * 64) {
                reports.push(drops.non_finite_blocks);
            }
        }
        // The first block's own, then one per second: each covers the blocks since.
        assert_eq!(reports, [1, 750]);
        assert_eq!(report.pending.non_finite_blocks, 1500 - 751);
    }

    #[test]
    fn a_quiet_processor_reports_nothing_and_a_late_first_loss_is_not_held_back() {
        let mut report = DropReport::new(44_100.0);
        assert_eq!(report.take_due(0), None);
        assert_eq!(report.take_due(1_000_000), None);
        report.pending.sysex = 3;
        let drops = report
            .take_due(1_000_064)
            .expect("the first loss is due at once");
        assert_eq!(drops.sysex, 3);
        assert_eq!(report.pending, Drops::default());
    }
}
