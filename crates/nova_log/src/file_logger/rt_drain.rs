//! The writer thread's side of the real-time buffer.

use std::io::Write as _;

/// Writes every real-time record waiting in the buffer. The timestamp is the drain's, up
/// to one drain interval after the audio thread wrote the record (reading a clock there
/// is work the real-time path doesn't do); `seq` gives the records' own order.
pub(super) fn drain_rt_records_to_destination(shared: &super::LazyFileWriterShared) {
    crate::rt::drain_rt_logs_to(|record| {
        let mut line = Vec::new();
        let _ = writeln!(
            line,
            "[{} {} {}] [rt] seq={} {}",
            super::utc_timestamp(),
            record.level(),
            record.target(),
            record.sequence(),
            record.message(),
        );
        let _ = super::destination::write_log_bytes_blocking(
            &mut super::lock(&shared.destination),
            &line,
        );
    });
}
