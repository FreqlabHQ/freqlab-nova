//! A device cycle longer than the block a callback takes, in pieces.

/// The pieces of a cycle of `frames`, each at most `period` frames, in order, as
/// `(offset, frames)`.
///
/// A device may hand over more than the period its stream opened with (a period that
/// grew, a sound server whose buffer another client raised, a packet of whatever came
/// in), and a callback is never given more than its buffers hold. A `period` of 0, a
/// stream with no buffers yet, yields nothing.
pub fn pieces(frames: usize, period: usize) -> Pieces {
    Pieces {
        offset: 0,
        frames,
        period,
    }
}

/// What [`pieces`] returns.
#[derive(Debug, Clone)]
pub struct Pieces {
    offset: usize,
    frames: usize,
    period: usize,
}

impl Iterator for Pieces {
    type Item = (usize, usize);

    #[inline]
    fn next(&mut self) -> Option<(usize, usize)> {
        if self.offset >= self.frames || self.period == 0 {
            return None;
        }
        let offset = self.offset;
        let count = (self.frames - offset).min(self.period);
        self.offset += count;
        Some((offset, count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cycle_is_cut_at_the_period_and_the_last_piece_is_the_rest() {
        assert_eq!(pieces(64, 64).collect::<Vec<_>>(), [(0, 64)]);
        assert_eq!(pieces(48, 64).collect::<Vec<_>>(), [(0, 48)]);
        assert_eq!(
            pieces(160, 64).collect::<Vec<_>>(),
            [(0, 64), (64, 64), (128, 32)]
        );
    }

    #[test]
    fn nothing_comes_of_an_empty_cycle_or_a_stream_without_buffers() {
        assert_eq!(pieces(0, 64).next(), None);
        assert_eq!(pieces(64, 0).next(), None);
    }
}
