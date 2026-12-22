//! Vorbis comments (the `NAME=value` tags of Ogg Vorbis, Ogg Opus and FLAC): reading
//! them from a file's first pages or metadata blocks, writing them, and mapping their
//! names onto [`Metadata::info`]'s RIFF `INFO` ids. Every length in the input is
//! checked against what is there and against [`MAX_COMMENTS_BYTES`], so a damaged or
//! hostile header yields fewer tags, never a panic or a large allocation.

use crate::Metadata;
use crate::metadata::MAX_MARKERS;

/// Most bytes of a file read to find its comments (cover art in a comment can be large;
/// past this the comments that fit are kept).
pub(crate) const MAX_COMMENTS_BYTES: usize = 1 << 20;

/// Vorbis comment names and the `INFO` ids [`Metadata::info`] uses for them.
const NAMES: [(&str, &str); 12] = [
    ("TITLE", "INAM"),
    ("ARTIST", "IART"),
    ("ALBUM", "IPRD"),
    ("COMMENT", "ICMT"),
    ("DESCRIPTION", "ICMT"),
    ("COPYRIGHT", "ICOP"),
    ("DATE", "ICRD"),
    ("GENRE", "IGNR"),
    ("ENCODER", "ISFT"),
    ("TRACKNUMBER", "ITRK"),
    ("ENGINEER", "IENG"),
    ("KEYWORDS", "IKEY"),
];

/// A comment name as an `INFO` id (`TITLE` → `INAM`), or the name as it is.
pub(crate) fn to_info_id(name: &str) -> String {
    NAMES
        .iter()
        .find(|(comment, _)| comment.eq_ignore_ascii_case(name))
        .map_or_else(|| name.to_string(), |(_, id)| (*id).to_string())
}

/// An `INFO` id as a comment name (`INAM` → `TITLE`), or the id as it is.
pub(crate) fn to_comment_name(id: &str) -> String {
    NAMES
        .iter()
        .find(|(_, info)| *info == id)
        .map_or_else(|| id.to_string(), |(comment, _)| (*comment).to_string())
}

/// [`Metadata::info`] as `(NAME, value)` comments; names that a comment can't hold
/// (empty, `=`, or outside ASCII 0x20..=0x7D) are skipped.
pub(crate) fn comments_from(metadata: &Metadata) -> Vec<(String, String)> {
    metadata
        .info
        .iter()
        .map(|(id, value)| (to_comment_name(id), value.clone()))
        .filter(|(name, _)| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| (0x20..=0x7d).contains(&b) && b != b'=')
        })
        .collect()
}

/// The comments of a Vorbis comment block (vendor length, vendor, count, then
/// length-prefixed `NAME=value` strings, all little-endian), as `(INFO id, value)`.
/// Stops at the first entry that doesn't fit.
pub(crate) fn parse_block(block: &[u8]) -> Vec<(String, String)> {
    struct Cursor<'a> {
        bytes: &'a [u8],
        at: usize,
    }
    impl<'a> Cursor<'a> {
        fn take(&mut self, len: usize) -> Option<&'a [u8]> {
            let bytes = self.bytes.get(self.at..self.at.checked_add(len)?)?;
            self.at += len;
            Some(bytes)
        }
        fn u32(&mut self) -> Option<usize> {
            self.take(4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        }
    }
    let mut cursor = Cursor {
        bytes: block,
        at: 0,
    };
    let Some(vendor) = cursor.u32() else {
        return Vec::new();
    };
    if cursor.take(vendor).is_none() {
        return Vec::new();
    }
    let Some(count) = cursor.u32() else {
        return Vec::new();
    };
    let mut comments = Vec::new();
    for _ in 0..count.min(MAX_MARKERS) {
        let Some(len) = cursor.u32() else { break };
        let Some(entry) = cursor.take(len) else { break };
        let entry = String::from_utf8_lossy(entry);
        if let Some((name, value)) = entry.split_once('=') {
            comments.push((to_info_id(name), value.to_string()));
        }
    }
    comments
}

/// A Vorbis comment block for `comments`.
pub(crate) fn write_block(vendor: &str, comments: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor.as_bytes());
    out.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (name, value) in comments {
        let entry = format!("{name}={value}");
        out.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

/// The first `count` packets of the first logical stream of an Ogg file (`bytes`, its
/// start), reassembled across pages; fewer if the bytes end or a page is damaged.
pub(crate) fn ogg_packets(bytes: &[u8], count: usize) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut current = Vec::new();
    let mut at = 0usize;
    let mut serial = None;
    while packets.len() < count {
        let Some(header) = bytes.get(at..at + 27) else {
            break;
        };
        if &header[..4] != b"OggS" {
            break;
        }
        let page_serial = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
        let segments = usize::from(header[26]);
        let Some(table) = bytes.get(at + 27..at + 27 + segments) else {
            break;
        };
        let mut body = at + 27 + segments;
        let ours = *serial.get_or_insert(page_serial) == page_serial;
        for &lace in table {
            let Some(data) = bytes.get(body..body + usize::from(lace)) else {
                return packets;
            };
            body += usize::from(lace);
            if !ours {
                continue;
            }
            if current.len() + data.len() > MAX_COMMENTS_BYTES {
                return packets;
            }
            current.extend_from_slice(data);
            if lace < 255 {
                packets.push(std::mem::take(&mut current));
                if packets.len() == count {
                    break;
                }
            }
        }
        at = body;
    }
    packets
}

/// The comments of an Ogg Vorbis or Ogg Opus file from its first bytes (the second
/// packet is the comment header), or of a FLAC file from its metadata blocks.
pub(crate) fn read(bytes: &[u8]) -> Vec<(String, String)> {
    if bytes.starts_with(b"OggS") {
        let packets = ogg_packets(bytes, 2);
        return match packets.get(1) {
            Some(packet) if packet.starts_with(b"\x03vorbis") => parse_block(&packet[7..]),
            Some(packet) if packet.starts_with(b"OpusTags") => parse_block(&packet[8..]),
            _ => Vec::new(),
        };
    }
    if bytes.starts_with(b"fLaC") {
        // Metadata blocks: 1 byte (last flag, type), 3 bytes big-endian length.
        let mut at = 4usize;
        while let Some(header) = bytes.get(at..at + 4) {
            let last = header[0] & 0x80 != 0;
            let kind = header[0] & 0x7f;
            let len =
                usize::from(header[1]) << 16 | usize::from(header[2]) << 8 | usize::from(header[3]);
            if kind == 4 {
                return bytes
                    .get(at + 4..at + 4 + len)
                    .map(parse_block)
                    .unwrap_or_default();
            }
            if last {
                break;
            }
            at += 4 + len;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One Ogg page holding `packets` (each under 255 × 255 bytes).
    fn page(serial: u32, sequence: u32, packets: &[&[u8]]) -> Vec<u8> {
        let mut table = Vec::new();
        for packet in packets {
            let mut left = packet.len();
            loop {
                let lace = left.min(255);
                table.push(lace as u8);
                left -= lace;
                if lace < 255 {
                    break;
                }
            }
        }
        let mut out = b"OggS\0\0".to_vec();
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&sequence.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.push(table.len() as u8);
        out.extend_from_slice(&table);
        for packet in packets {
            out.extend_from_slice(packet);
        }
        out
    }

    #[test]
    fn comments_round_trip_and_map_onto_info_ids() {
        let comments = vec![
            ("TITLE".to_string(), "Tone".to_string()),
            ("ARTIST".to_string(), "Nova".to_string()),
            ("BPM".to_string(), "120".to_string()),
        ];
        let block = write_block("test vendor", &comments);
        let parsed = parse_block(&block);
        assert_eq!(
            parsed,
            vec![
                ("INAM".to_string(), "Tone".to_string()),
                ("IART".to_string(), "Nova".to_string()),
                ("BPM".to_string(), "120".to_string()),
            ]
        );
        let metadata = Metadata {
            info: parsed,
            ..Metadata::default()
        };
        let back = comments_from(&metadata);
        assert_eq!(back, comments);
        // Ogg Vorbis: identification packet, then the comment packet (over 255 bytes, so
        // it is laced across segments).
        let long = "x".repeat(600);
        let block = write_block("v", &[("COMMENT".to_string(), long.clone())]);
        let mut comment_packet = b"\x03vorbis".to_vec();
        comment_packet.extend_from_slice(&block);
        let file = [
            page(7, 0, &[b"\x01vorbis-identification"]),
            page(9, 0, &[b"another stream"]),
            page(7, 1, &[&comment_packet]),
        ]
        .concat();
        assert_eq!(read(&file), vec![("ICMT".to_string(), long)]);
        // Opus.
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&write_block(
            "v",
            &[("DATE".to_string(), "2026".to_string())],
        ));
        let file = [page(1, 0, &[b"OpusHead....."]), page(1, 1, &[&tags])].concat();
        assert_eq!(read(&file), vec![("ICRD".to_string(), "2026".to_string())]);
        // FLAC: STREAMINFO, then VORBIS_COMMENT (type 4, last).
        let block = write_block("v", &[("GENRE".to_string(), "Test".to_string())]);
        let mut flac = b"fLaC".to_vec();
        flac.extend_from_slice(&[0, 0, 0, 34]);
        flac.extend_from_slice(&[0; 34]);
        flac.extend_from_slice(&[0x84, 0, 0, block.len() as u8]);
        flac.extend_from_slice(&block);
        assert_eq!(read(&flac), vec![("IGNR".to_string(), "Test".to_string())]);
    }

    #[test]
    fn damaged_comment_headers_give_fewer_tags_not_panics() {
        let good = write_block(
            "vendor",
            &[
                ("TITLE".to_string(), "a".to_string()),
                ("ARTIST".to_string(), "b".to_string()),
            ],
        );
        // Every truncation, and every byte set to 0xff in turn (huge lengths and counts).
        for end in 0..good.len() {
            assert!(parse_block(&good[..end]).len() <= 2);
        }
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] = 0xff;
            assert!(parse_block(&bad).len() <= 2);
        }
        // A count of 4 billion with nothing after it.
        let mut huge = 0u32.to_le_bytes().to_vec();
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_block(&huge).is_empty());
        // Damaged Ogg pages and FLAC blocks.
        let file = page(1, 0, &[b"\x01vorbis", &[3; 300]]);
        for end in 0..file.len() {
            let _ = read(&file[..end]);
            let mut bad = file.clone();
            bad[end] ^= 0xff;
            let _ = read(&bad);
        }
        let mut flac = b"fLaC".to_vec();
        flac.extend_from_slice(&[0x04, 0xff, 0xff, 0xff, 1, 2, 3]);
        assert!(read(&flac).is_empty());
        let mut endless = b"fLaC".to_vec();
        for _ in 0..1000 {
            endless.extend_from_slice(&[0x01, 0, 0, 0]);
        }
        assert!(read(&endless).is_empty());
        assert!(read(b"").is_empty());
        assert!(read(b"OggS").is_empty());
        // Names a comment can't carry are dropped on writing.
        let metadata = Metadata {
            info: vec![
                ("A=B".to_string(), "x".to_string()),
                (String::new(), "y".to_string()),
                ("é".to_string(), "z".to_string()),
            ],
            ..Metadata::default()
        };
        assert!(comments_from(&metadata).is_empty());
    }
}
