//! The line a regular record is written as.

use std::io::Write;

use log::Record;
use time::{OffsetDateTime, macros::format_description};

/// `[2026-11-19T10:00:00Z INFO  target] message`, continuation lines indented by four spaces:
/// env_logger's default layout, written here because Nova builds env_logger without its
/// `humantime` (jiff) feature.
pub(super) fn write_record(
    buf: &mut env_logger::fmt::Formatter,
    record: &Record<'_>,
) -> std::io::Result<()> {
    let now = OffsetDateTime::now_utc();
    buf.write_all(b"[")?;
    if now
        .format_into(
            buf,
            format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z"),
        )
        .is_err()
    {
        write!(buf, "{}", now.unix_timestamp())?;
    }
    write!(buf, " {:<5}", record.level())?;
    if !record.target().is_empty() {
        write!(buf, " {}", record.target())?;
    }
    buf.write_all(b"] ")?;
    let message = record.args().to_string();
    let mut lines = message.split('\n');
    if let Some(first) = lines.next() {
        buf.write_all(first.as_bytes())?;
    }
    for line in lines {
        buf.write_all(b"\n    ")?;
        buf.write_all(line.as_bytes())?;
    }
    buf.write_all(b"\n")
}
