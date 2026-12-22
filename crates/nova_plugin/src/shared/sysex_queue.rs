//! SysEx between the editor and the audio thread, a whole message at a time.

use nova_sync::FrameRing;

/// Most bytes a queued SysEx message may have.
pub(crate) const MAX_EDITOR_SYSEX: usize = 16 * 1024;
const QUEUED_MESSAGES: usize = 64;

pub(crate) struct SysExQueue {
    ring: FrameRing<()>,
}

impl SysExQueue {
    /// A queue for a plugin with a note input; without one (`midi = false`) a token queue
    /// that refuses every message, since SysEx has nowhere to go.
    pub(crate) fn new(midi: bool) -> Self {
        let ring = if midi {
            FrameRing::new(QUEUED_MESSAGES, MAX_EDITOR_SYSEX)
        } else {
            FrameRing::new(1, 1)
        };
        Self { ring }
    }

    /// Queues `data` whole, or not at all (false: no room, or empty). Producer side;
    /// real-time safe.
    pub(crate) fn push(&self, data: &[u8]) -> bool {
        !data.is_empty() && self.ring.push((), data)
    }

    /// Appends the next message to `out` and returns its length; `Some(0)` when it didn't
    /// fit in `out`'s spare capacity (it is dropped), `None` when nothing is queued.
    /// Consumer side; real-time safe (never grows `out`).
    pub(crate) fn pop_into(&self, out: &mut Vec<u8>) -> Option<usize> {
        let frame = self.ring.pop_into(out)?;
        Some(if frame.copied { frame.len } else { 0 })
    }

    /// Drops everything queued. Consumer side.
    #[cfg(feature = "editor")]
    pub(crate) fn clear(&self) {
        self.ring.clear();
    }
}

/// A SysEx message the editor may send: F0, data bytes below 0x80, F7.
#[cfg(any(feature = "editor", test))]
pub(crate) fn check_editor_sysex(data: &[u8]) -> Result<(), String> {
    let valid = data.len() >= 2
        && data.len() <= MAX_EDITOR_SYSEX
        && data[0] == 0xf0
        && data[data.len() - 1] == 0xf7
        && data[1..data.len() - 1].iter().all(|byte| *byte < 0x80);
    if valid {
        Ok(())
    } else {
        Err(format!(
            "not a SysEx message (F0, data bytes below 0x80, F7; at most {MAX_EDITOR_SYSEX} bytes)"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_go_through_whole_or_not_at_all() {
        let queue = SysExQueue::new(true);
        assert!(queue.push(&[0xf0, 1, 2, 0xf7]));
        assert!(queue.push(&[0xf0, 3, 0xf7]));
        // Too big for the bytes left: refused, nothing half-queued.
        assert!(!queue.push(&vec![0x10; MAX_EDITOR_SYSEX]));
        let mut out = Vec::with_capacity(16);
        assert_eq!(queue.pop_into(&mut out), Some(4));
        assert_eq!(queue.pop_into(&mut out), Some(3));
        assert_eq!(out, [0xf0, 1, 2, 0xf7, 0xf0, 3, 0xf7]);
        assert_eq!(queue.pop_into(&mut out), None);
        // No room in `out`: dropped, and the next message is still whole.
        let mut small = Vec::with_capacity(2);
        queue.push(&[0xf0, 9, 9, 0xf7]);
        queue.push(&[0xf0, 0xf7]);
        assert_eq!(queue.pop_into(&mut small), Some(0));
        assert_eq!(queue.pop_into(&mut small), Some(2));
        assert_eq!(small, [0xf0, 0xf7]);
        assert!(check_editor_sysex(&[0xf0, 0x7f, 0xf7]).is_ok());
        assert!(check_editor_sysex(&[0xf0, 0x80, 0xf7]).is_err());
        assert!(check_editor_sysex(&[0x90, 60, 100]).is_err());
    }
}
