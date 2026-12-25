//! The line a regular record is written as.

use std::io::Write;

use log::{Level, Record};
use time::{OffsetDateTime, macros::format_description};

/// `[2026-11-19T10:00:00Z INFO  target] message`, continuation lines indented by four spaces:
/// env_logger's default layout, written here because Nova builds env_logger without its
/// `humantime` (jiff) feature.
pub(super) fn write_record(
    buf: &mut env_logger::fmt::Formatter,
    record: &Record<'_>,
) -> std::io::Result<()> {
    write_prefix(buf, record.level(), record.target())?;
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

/// `[2026-11-19T10:00:00Z INFO  target] `: how every line starts, real-time records' too.
pub(super) fn write_prefix(
    out: &mut impl Write,
    level: Level,
    target: &str,
) -> std::io::Result<()> {
    let now = OffsetDateTime::now_utc();
    out.write_all(b"[")?;
    if now
        .format_into(
            out,
            format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z"),
        )
        .is_err()
    {
        write!(out, "{}", now.unix_timestamp())?;
    }
    write!(out, " {level:<5}")?;
    if !target.is_empty() {
        write!(out, " {target}")?;
    }
    out.write_all(b"] ")
}
