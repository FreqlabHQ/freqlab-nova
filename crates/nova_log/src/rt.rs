//! The real-time log buffer: a fixed ring of records that audio threads write without
//! waiting, allocating or locking, and the log's writer thread drains.

use log::Level;
use std::array;
use std::fmt::{self, Write as _};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

const RT_LOG_CAPACITY: usize = 4096;
const RT_MESSAGE_CAPACITY: usize = 256;
const RT_TARGET_CAPACITY: usize = 96;

static RT_LOG: OnceLock<RtLogInner> = OnceLock::new();
static RT_LOG_ACCEPTING: AtomicBool = AtomicBool::new(false);

pub(crate) fn init_rt_buffer() {
    // Allocated on the set-up path, so the first real-time write only touches atomics.
    let _ = rt_log();
}

pub(crate) fn start_rt_log_drain() {
    let rt_log = rt_log();
    rt_log.discard_retained_records();
    RT_LOG_ACCEPTING.store(true, Ordering::Release);
}

pub(crate) fn stop_rt_log_drain() {
    RT_LOG_ACCEPTING.store(false, Ordering::Release);
}

pub(crate) fn drain_rt_logs_to(mut sink: impl FnMut(&RtLogRecord)) {
    let Some(rt_log) = RT_LOG.get() else {
        return;
    };
    rt_log.drain_to(&mut sink);
}

/// Whether a real-time record at `level` from `target` would be written: the writer thread
/// is draining the buffer and the log filter passes it.
///
/// The `rt*` macros ask before they format, so a filtered-out record evaluates no argument.
/// Real-time safe: two atomic loads and the filter's comparison.
pub fn rt_log_enabled(level: Level, target: &'static str) -> bool {
    if !RT_LOG_ACCEPTING.load(Ordering::Acquire) {
        return false;
    }

    if level > log::STATIC_MAX_LEVEL {
        return false;
    }

    crate::file_logger::rt_logger_enabled(level, target)
}

/// Writes one record into the real-time buffer. The `rt*` macros call this through
/// `$crate`; plugin code uses the macros.
pub fn write_rt_log(level: Level, target: &'static str, args: fmt::Arguments<'_>) {
    if !RT_LOG_ACCEPTING.load(Ordering::Acquire) {
        return;
    }

    rt_log().write_fmt(level, target, args);
}

fn rt_log() -> &'static RtLogInner {
    RT_LOG.get_or_init(RtLogInner::new)
}

struct RtLogInner {
    next_sequence: AtomicU64,
    drain_sequence: AtomicU64,
    slots: Vec<RtLogSlot>,
}

impl RtLogInner {
    fn new() -> Self {
        Self {
            next_sequence: AtomicU64::new(0),
            drain_sequence: AtomicU64::new(0),
            // A `Vec`, so the slots are built on the heap instead of passing through the stack.
            slots: (0..RT_LOG_CAPACITY).map(|_| RtLogSlot::new()).collect(),
        }
    }

    fn write_fmt(&self, level: Level, target: &'static str, args: fmt::Arguments<'_>) {
        let sequence = self.next_sequence.fetch_add(1, Ordering::Relaxed);
        self.slots[sequence as usize % RT_LOG_CAPACITY].write(sequence, level, target, args);
    }

    fn discard_retained_records(&self) {
        let total = self.next_sequence.load(Ordering::Acquire);
        self.drain_sequence.store(total, Ordering::Release);
    }

    fn drain_to(&self, sink: &mut impl FnMut(&RtLogRecord)) {
        let total = self.next_sequence.load(Ordering::Acquire);
        let drained = self.drain_sequence.load(Ordering::Acquire);
        // The buffer keeps the newest `RT_LOG_CAPACITY` records: anything older that was
        // never drained has been overwritten, and the sequence numbers say how many.
        let start = drained.max(total.saturating_sub(RT_LOG_CAPACITY as u64));
        let lost = start - drained;
        if lost > 0 {
            sink(&RtLogRecord {
                sequence: start,
                level: Level::Warn,
                target: FixedString::from_str("nova_log::rt"),
                message: FixedString::from_str(&format!(
                    "{lost} real-time records lost: the buffer was full before it was drained"
                )),
            });
        }

        let mut drained_until = start;
        let mut contended = 0_u64;
        for sequence in start..total {
            let slot = &self.slots[sequence as usize % RT_LOG_CAPACITY];
            if let Some(record) = slot.read(sequence) {
                sink(&record);
            } else if slot.gave_up(sequence) {
                contended += 1;
            } else {
                // The writer reserves the sequence before publishing the slot. Stop at the first
                // gap so a record published immediately after this drain is not skipped forever.
                break;
            }
            drained_until = sequence + 1;
        }
        if contended > 0 {
            sink(&RtLogRecord {
                sequence: drained_until,
                level: Level::Warn,
                target: FixedString::from_str("nova_log::rt"),
                message: FixedString::from_str(&format!(
                    "{contended} real-time records lost: another thread was writing their slot"
                )),
            });
        }
        self.drain_sequence.store(drained_until, Ordering::Release);
    }
}

/// One record. Every instance's audio thread writes to the one ring, so a slot is claimed
/// before it is written: a thread preempted mid-record while the others lap the ring would
/// otherwise share its slot with a second writer. A claim only ever replaces an older
/// record, so a thread preempted before its claim can't undo a lap it slept through.
struct RtLogSlot {
    /// 0 while empty, [`Self::BUSY`] while a writer holds the slot, else the record's
    /// sequence plus one. Between holds it only rises.
    sequence: AtomicU64,
    /// One past the latest sequence whose writer found the slot held and gave up.
    gave_up: AtomicU64,
    level: AtomicU8,
    target_len: AtomicUsize,
    target: [AtomicU8; RT_TARGET_CAPACITY],
    message_len: AtomicUsize,
    message: [AtomicU8; RT_MESSAGE_CAPACITY],
}

impl RtLogSlot {
    const BUSY: u64 = u64::MAX;

    fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            gave_up: AtomicU64::new(0),
            level: AtomicU8::new(level_to_u8(Level::Debug)),
            target_len: AtomicUsize::new(0),
            target: array::from_fn(|_| AtomicU8::new(0)),
            message_len: AtomicUsize::new(0),
            message: array::from_fn(|_| AtomicU8::new(0)),
        }
    }

    fn write(&self, sequence: u64, level: Level, target: &str, args: fmt::Arguments<'_>) {
        // Formatted before the claim: a `Display` that panics must not leave the slot held.
        let mut message = FixedMessage::new();
        let _ = message.write_fmt(args);
        let target = &target.as_bytes()[..utf8_boundary_len(target, RT_TARGET_CAPACITY)];

        if !self.claim(sequence) {
            self.gave_up.fetch_max(sequence + 1, Ordering::Release);
            return;
        }
        // Seqlock: the slot is marked busy; fence so the field stores below can't be seen
        // before the mark.
        std::sync::atomic::fence(Ordering::Release);
        self.level.store(level_to_u8(level), Ordering::Relaxed);
        write_atomic_bytes(&self.target, &self.target_len, target);
        write_atomic_bytes(&self.message, &self.message_len, message.as_bytes());
        self.sequence.store(sequence + 1, Ordering::Release);
    }

    /// Takes the slot for `sequence`, in one attempt. It fails when another audio thread
    /// holds the slot or takes it first (waiting for it isn't real-time safe), and when the
    /// slot already holds a later lap's record, which this one must not replace: the drain
    /// has counted `sequence` as overwritten and is waiting for the newer record.
    fn claim(&self, sequence: u64) -> bool {
        let held = self.sequence.load(Ordering::Acquire);
        held <= sequence
            && self
                .sequence
                .compare_exchange(held, Self::BUSY, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
    }

    /// Whether the writer of `sequence` (or of a later lap of this slot) gave the record up.
    fn gave_up(&self, sequence: u64) -> bool {
        self.gave_up.load(Ordering::Acquire) > sequence
    }

    fn read(&self, sequence: u64) -> Option<RtLogRecord> {
        if self.sequence.load(Ordering::Acquire) != sequence + 1 {
            return None;
        }

        let record = RtLogRecord {
            sequence,
            level: u8_to_level(self.level.load(Ordering::Relaxed)),
            target: read_atomic_string::<RT_TARGET_CAPACITY>(&self.target, &self.target_len),
            message: read_atomic_string::<RT_MESSAGE_CAPACITY>(&self.message, &self.message_len),
        };

        // The field loads are relaxed: fence so they complete before the re-check.
        std::sync::atomic::fence(Ordering::Acquire);
        if self.sequence.load(Ordering::Relaxed) == sequence + 1 {
            Some(record)
        } else {
            None
        }
    }
}

pub(crate) struct RtLogRecord {
    sequence: u64,
    level: Level,
    target: FixedString<RT_TARGET_CAPACITY>,
    message: FixedString<RT_MESSAGE_CAPACITY>,
}

impl RtLogRecord {
    pub(crate) fn sequence(&self) -> u64 {
        self.sequence
    }

    pub(crate) fn level(&self) -> Level {
        self.level
    }

    pub(crate) fn target(&self) -> &str {
        self.target.as_str()
    }

    pub(crate) fn message(&self) -> &str {
        self.message.as_str()
    }
}

struct FixedMessage {
    bytes: [u8; RT_MESSAGE_CAPACITY],
    len: usize,
}

impl FixedMessage {
    fn new() -> Self {
        Self {
            bytes: [0; RT_MESSAGE_CAPACITY],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl fmt::Write for FixedMessage {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let remaining = RT_MESSAGE_CAPACITY.saturating_sub(self.len);
        let count = utf8_boundary_len(value, remaining);
        self.bytes[self.len..self.len + count].copy_from_slice(&value.as_bytes()[..count]);
        self.len += count;
        Ok(())
    }
}

fn utf8_boundary_len(value: &str, limit: usize) -> usize {
    if value.len() <= limit {
        return value.len();
    }
    let mut count = limit.min(value.len());
    while count > 0 && !value.is_char_boundary(count) {
        count -= 1;
    }
    count
}

struct FixedString<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> FixedString<N> {
    fn from_str(value: &str) -> Self {
        let mut bytes = [0; N];
        let len = utf8_boundary_len(value, N);
        bytes[..len].copy_from_slice(&value.as_bytes()[..len]);
        Self { bytes, len }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or("<invalid utf8>")
    }
}

fn write_atomic_bytes<const N: usize>(target: &[AtomicU8; N], len: &AtomicUsize, bytes: &[u8]) {
    let count = N.min(bytes.len());
    for index in 0..count {
        target[index].store(bytes[index], Ordering::Relaxed);
    }
    len.store(count, Ordering::Relaxed);
}

fn read_atomic_string<const N: usize>(source: &[AtomicU8; N], len: &AtomicUsize) -> FixedString<N> {
    let len = len.load(Ordering::Relaxed).min(N);
    let mut bytes = [0; N];
    for index in 0..len {
        bytes[index] = source[index].load(Ordering::Relaxed);
    }
    FixedString { bytes, len }
}

const fn level_to_u8(level: Level) -> u8 {
    match level {
        Level::Error => 1,
        Level::Warn => 2,
        Level::Info => 3,
        Level::Debug => 4,
        Level::Trace => 5,
    }
}

fn u8_to_level(level: u8) -> Level {
    match level {
        1 => Level::Error,
        2 => Level::Warn,
        3 => Level::Info,
        5 => Level::Trace,
        _ => Level::Debug,
    }
}

// Tests that drain the global buffer must not race file writers draining it too.
#[cfg(test)]
pub(crate) static TEST_DRAIN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_stops_before_unpublished_slot() {
        let log = RtLogInner::new();
        log.next_sequence.store(1, Ordering::Release);

        let mut records = Vec::new();
        log.drain_to(&mut |record| records.push(record.sequence()));
        assert_eq!(log.drain_sequence.load(Ordering::Acquire), 0);

        log.slots[0].write(0, Level::Debug, "test", format_args!("published"));
        log.drain_to(&mut |record| records.push(record.sequence()));
        assert_eq!(log.drain_sequence.load(Ordering::Acquire), 1);
        assert_eq!(records, vec![0]);
    }

    #[test]
    fn records_overwritten_before_a_drain_are_counted_once() {
        let log = RtLogInner::new();
        let written = RT_LOG_CAPACITY as u64 + 5;
        for n in 0..written {
            log.write_fmt(Level::Info, "test", format_args!("record {n}"));
        }

        let mut records = Vec::new();
        log.drain_to(&mut |record| records.push((record.sequence(), record.message().to_string())));

        // One notice, then every record the buffer still held, oldest first.
        assert_eq!(records.len(), RT_LOG_CAPACITY + 1);
        assert_eq!(
            records[0].1,
            "5 real-time records lost: the buffer was full before it was drained"
        );
        assert_eq!(records[1], (5, "record 5".to_string()));
        assert_eq!(records.last().unwrap().0, written - 1);

        // Nothing is lost between two drains that keep up.
        log.write_fmt(Level::Info, "test", format_args!("next"));
        records.clear();
        log.drain_to(&mut |record| records.push((record.sequence(), record.message().to_string())));
        assert_eq!(records, [(written, "next".to_string())]);
    }

    #[test]
    fn a_record_whose_slot_is_held_is_given_up_and_the_drain_moves_on() {
        let log = RtLogInner::new();
        // Another thread is mid-record in slot 0.
        log.slots[0]
            .sequence
            .store(RtLogSlot::BUSY, Ordering::Release);
        log.write_fmt(Level::Info, "test", format_args!("contended"));
        log.write_fmt(Level::Info, "test", format_args!("kept"));

        let mut records = Vec::new();
        log.drain_to(&mut |record| records.push((record.sequence(), record.message().to_string())));
        assert_eq!(
            records,
            [
                (1, "kept".to_string()),
                (
                    2,
                    "1 real-time records lost: another thread was writing their slot".to_string()
                ),
            ]
        );
        assert_eq!(
            log.slots[0].sequence.load(Ordering::Acquire),
            RtLogSlot::BUSY
        );
        assert_eq!(log.drain_sequence.load(Ordering::Acquire), 2);
    }

    #[test]
    fn a_writer_that_slept_through_a_lap_leaves_the_newer_record() {
        let log = RtLogInner::new();
        let lap = RT_LOG_CAPACITY as u64;
        // A writer takes sequence 0 and is preempted before it claims slot 0.
        log.next_sequence.store(1, Ordering::Release);
        // The other threads lap the ring: sequence `lap` lands in slot 0.
        for n in 1..=lap {
            log.write_fmt(Level::Info, "test", format_args!("record {n}"));
        }
        // The first writer resumes.
        log.slots[0].write(0, Level::Info, "test", format_args!("stale"));

        assert_eq!(log.slots[0].sequence.load(Ordering::Acquire), lap + 1);
        let mut records = Vec::new();
        log.drain_to(&mut |record| records.push((record.sequence(), record.message().to_string())));
        assert_eq!(records.len(), RT_LOG_CAPACITY + 1);
        assert_eq!(
            records[0].1,
            "1 real-time records lost: the buffer was full before it was drained"
        );
        assert_eq!(records[1], (1, "record 1".to_string()));
        assert_eq!(records[RT_LOG_CAPACITY], (lap, format!("record {lap}")));
        assert_eq!(log.drain_sequence.load(Ordering::Acquire), lap + 1);
    }

    #[test]
    fn a_claim_only_replaces_an_older_record() {
        let slot = RtLogSlot::new();
        let lap = RT_LOG_CAPACITY as u64;
        slot.write(3 + lap, Level::Info, "test", format_args!("published"));

        assert!(!slot.claim(3), "an earlier lap's writer");
        assert_eq!(slot.sequence.load(Ordering::Acquire), 3 + lap + 1);
        assert!(slot.claim(3 + 2 * lap), "the next lap's writer");
        assert!(!slot.claim(3 + 3 * lap), "the slot is held");
        assert_eq!(slot.sequence.load(Ordering::Acquire), RtLogSlot::BUSY);
    }

    #[test]
    fn a_message_that_panics_while_formatting_leaves_its_slot_free() {
        struct Panics;
        impl fmt::Display for Panics {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                panic!("formatting failed")
            }
        }

        let slot = RtLogSlot::new();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            slot.write(0, Level::Info, "test", format_args!("{Panics}"));
        }));
        assert!(panicked.is_err());
        assert_eq!(slot.sequence.load(Ordering::Acquire), 0);

        slot.write(0, Level::Info, "test", format_args!("next"));
        assert_eq!(
            slot.read(0).map(|record| record.message().to_string()),
            Some("next".to_string())
        );
    }

    #[test]
    fn a_long_target_is_cut_at_a_character_boundary() {
        let slot = RtLogSlot::new();
        let target = "a".repeat(RT_TARGET_CAPACITY - 1) + "é";
        slot.write(0, Level::Info, &target, format_args!("message"));
        assert_eq!(
            slot.read(0).map(|record| record.target().to_string()),
            Some("a".repeat(RT_TARGET_CAPACITY - 1))
        );
    }

    #[test]
    fn fixed_message_truncates_at_utf8_boundary() {
        let mut message = FixedMessage::new();
        let value = "a".repeat(RT_MESSAGE_CAPACITY - 1) + "é";

        message.write_str(&value).unwrap();

        assert_eq!(message.len, RT_MESSAGE_CAPACITY - 1);
        assert_eq!(
            std::str::from_utf8(message.as_bytes()).unwrap().len(),
            message.len,
        );
    }

    #[test]
    fn rt_logs_are_dropped_while_drain_is_stopped() {
        let _drain = TEST_DRAIN_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        RT_LOG_ACCEPTING.store(false, Ordering::Release);

        write_rt_log(Level::Warn, "test", format_args!("stopped"));

        let log = rt_log();
        let before_start = log.next_sequence.load(Ordering::Acquire);
        start_rt_log_drain();
        write_rt_log(Level::Warn, "test", format_args!("started"));
        stop_rt_log_drain();

        let mut records = Vec::new();
        drain_rt_logs_to(|record| records.push(record.sequence()));
        assert_eq!(records, vec![before_start]);
    }
}
