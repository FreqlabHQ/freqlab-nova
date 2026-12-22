//! The delay ring behind latency compensation, bypass and the [`Delay`](crate::nodes::Delay)
//! node.

/// A fixed delay of `len` samples (len > 0), as a ring.
#[derive(Debug)]
pub(crate) struct DelayLine {
    ring: Vec<f32>,
    position: usize,
}

impl DelayLine {
    pub(crate) fn len(&self) -> usize {
        self.ring.len()
    }

    pub(crate) fn new(samples: u32) -> Self {
        Self {
            ring: vec![0.0; samples.max(1) as usize],
            position: 0,
        }
    }

    /// Adds `input`, delayed, onto `output`.
    pub(crate) fn add_into(&mut self, input: &[f32], output: &mut [f32]) {
        let len = self.ring.len();
        for (x, y) in input.iter().zip(output.iter_mut()) {
            *y += self.ring[self.position];
            self.ring[self.position] = *x;
            self.position = if self.position + 1 == len {
                0
            } else {
                self.position + 1
            };
        }
    }

    /// Writes `input`, delayed, into `output`.
    pub(crate) fn copy_into(&mut self, input: &[f32], output: &mut [f32]) {
        output.fill(0.0);
        self.add_into(input, output);
    }

    /// Pushes one sample in and returns the one `len` samples old.
    #[inline]
    pub(crate) fn tick(&mut self, input: f32) -> f32 {
        let output = std::mem::replace(&mut self.ring[self.position], input);
        self.position = if self.position + 1 == self.ring.len() {
            0
        } else {
            self.position + 1
        };
        output
    }

    /// Feeds `input` without reading (keeps the line current while its output is unused).
    pub(crate) fn feed(&mut self, input: &[f32]) {
        let len = self.ring.len();
        for x in input {
            self.ring[self.position] = *x;
            self.position = if self.position + 1 == len {
                0
            } else {
                self.position + 1
            };
        }
    }

    /// Silences what the line holds.
    pub(crate) fn clear(&mut self) {
        self.ring.fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delay_line_delays_by_its_length_across_blocks() {
        let mut delay = DelayLine::new(3);
        let mut output = [0.0; 4];
        delay.copy_into(&[1.0, 2.0, 3.0, 4.0], &mut output);
        assert_eq!(output, [0.0, 0.0, 0.0, 1.0]);
        delay.copy_into(&[5.0, 6.0, 7.0, 8.0], &mut output);
        assert_eq!(output, [2.0, 3.0, 4.0, 5.0]);
        delay.feed(&[9.0]);
        delay.copy_into(&[0.0; 4], &mut output);
        assert_eq!(output, [7.0, 8.0, 9.0, 0.0]);
    }
}
