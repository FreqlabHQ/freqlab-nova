//! The writer thread's side of the real-time buffer.

use std::io::Write as _;

/// Writes every real-time record waiting in the buffer. The timestamp is the drain's, up
/// to one drain interval after the audio thread wrote the record (reading a clock there
/// is work the real-time path doesn't do); `seq` gives the records' own order.
pub(super) fn drain_rt_records_to_destination(shared: &super::LazyFileWriterShared) {
    crate::rt::drain_rt_logs_to(|record| {
        let _ = super::destination::write_log_bytes_blocking(
            &mut super::lock(&shared.destination),
            &rt_line(record),
        );
    });
}

/// A real-time record's line: the regular prefix, then `[rt] seq=<n> <message>`.
pub(super) fn rt_line(record: &crate::rt::RtLogRecord) -> Vec<u8> {
    let mut line = Vec::new();
    // Writing into a Vec can't fail.
    let _ = super::format::write_prefix(&mut line, record.level(), record.target());
    let _ = writeln!(line, "[rt] seq={} {}", record.sequence(), record.message());
    line
}
