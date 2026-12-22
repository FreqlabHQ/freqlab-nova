//! Crossfading switches for values that can't be smoothed.

/// Click-free switching of a value that can't be interpolated: a choice (filter type,
/// algorithm), a bool (a mode switch), a table index.
///
/// Instead of stepping, the DSP renders both the old and the new value for a short fade
/// and mixes them: [`Declick::next_value`] gives the pair and the new value's weight for
/// each sample (or [`Declick::fill`] for a run of samples), and [`Switch::blend`] mixes.
/// When nothing is fading, [`Declick::is_fading`] is false and the DSP renders one value.
///
/// A change during a fade waits: the fade finishes, then a new one starts toward the
/// latest value. Changes in between are dropped (only the last one counts), so the DSP
/// never renders more than two values at once.
///
/// The fade is linear (the weights sum to 1), right for the usual case of one input
/// processed two ways, where the two outputs are correlated. Allocation-free; `Copy`
/// values only. Nova doesn't reset it on state load: call [`Declick::reset`] from
/// `Dsp::reset` if a fade shouldn't run then.
#[derive(Debug, Clone, Copy)]
pub struct Declick<T> {
    from: T,
    to: T,
    /// The value to fade to once the current fade ends.
    staged: Option<T>,
    /// Samples of the current fade already rendered.
    position: u32,
    /// Length of the current fade; `position == fade` when idle.
    fade: u32,
    /// Length of the next fade, from [`Declick::set_time`].
    length: u32,
}

/// One sample of a [`Declick`]: render `from` and `to`, then mix with `mix`, the weight of
/// `to` (`from` is `to` and `mix` is 1 when nothing is fading).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Switch<T> {
    /// The value being faded out.
    pub from: T,
    /// The value being faded in (the current one).
    pub to: T,
    /// The weight of `to`, 0..=1.
    pub mix: f32,
}

impl<T> Switch<T> {
    /// `from_output · (1 − mix) + to_output · mix`.
    #[inline]
    pub fn blend(&self, from_output: f32, to_output: f32) -> f32 {
        from_output + (to_output - from_output) * self.mix
    }
}

impl<T: Copy + PartialEq> Declick<T> {
    /// Holds `value`, with no fade time (changes step until [`Declick::set_time`]).
    pub fn new(value: T) -> Self {
        Self {
            from: value,
            to: value,
            staged: None,
            position: 0,
            fade: 0,
            length: 0,
        }
    }

    /// Fade length; `ms <= 0` (or a NaN or infinite time or rate) steps. Takes effect at
    /// the next fade.
    pub fn set_time(&mut self, ms: f32, sample_rate: f64) {
        self.length =
            if !(ms > 0.0 && sample_rate > 0.0 && (f64::from(ms) * sample_rate).is_finite()) {
                0
            } else {
                (f64::from(ms) * 0.001 * sample_rate).round().max(1.0) as u32
            };
    }

    /// Fade length in samples (0 steps). Takes effect at the next fade.
    pub fn set_length(&mut self, samples: u32) {
        self.length = samples;
    }

    /// Switches to `value`: starts a fade now, or after the one running. Cheap when the
    /// value is unchanged, so call it every block.
    #[inline]
    pub fn set_target(&mut self, value: T) {
        if self.is_fading() {
            self.staged = (value != self.to).then_some(value);
        } else if value != self.to {
            self.start(value);
        }
    }

    /// Jumps to `value`, dropping any fade.
    pub fn reset(&mut self, value: T) {
        *self = Self {
            length: self.length,
            ..Self::new(value)
        };
    }

    fn start(&mut self, value: T) {
        self.from = if self.length == 0 { value } else { self.to };
        self.to = value;
        self.position = 0;
        self.fade = self.length;
    }

    /// Ends the current fade and starts the staged one, if any.
    fn finish(&mut self) {
        self.from = self.to;
        if let Some(value) = self.staged.take() {
            self.start(value);
        }
    }

    /// True while two values are being rendered.
    pub fn is_fading(&self) -> bool {
        self.position < self.fade
    }

    /// The value being faded out (the current value when idle).
    pub fn from(&self) -> T {
        self.from
    }

    /// The value being faded in (the current value when idle).
    pub fn to(&self) -> T {
        self.to
    }

    /// The value it will settle on: a staged one, or [`Declick::to`].
    pub fn target(&self) -> T {
        self.staged.unwrap_or(self.to)
    }

    /// The next sample's pair and weight. The last sample of a fade has `mix == 1`.
    #[inline]
    pub fn next_value(&mut self) -> Switch<T> {
        if !self.is_fading() {
            return Switch {
                from: self.to,
                to: self.to,
                mix: 1.0,
            };
        }
        self.position += 1;
        let switch = Switch {
            from: self.from,
            to: self.to,
            mix: self.position as f32 / self.fade as f32,
        };
        if self.position == self.fade {
            self.finish();
        }
        switch
    }

    /// Fills `out` with the weights of `to` for as long as the pair stays the same, and
    /// returns the pair and how many samples it filled (all of `out` unless a fade ends
    /// and a staged one starts inside it: then call again for the rest).
    pub fn fill(&mut self, out: &mut [f32]) -> (T, T, usize) {
        if !self.is_fading() {
            out.fill(1.0);
            return (self.to, self.to, out.len());
        }
        let (from, to) = (self.from, self.to);
        let count = out.len().min((self.fade - self.position) as usize);
        let scale = 1.0 / self.fade as f32;
        for (offset, value) in out[..count].iter_mut().enumerate() {
            *value = (self.position + offset as u32 + 1) as f32 * scale;
        }
        self.position += count as u32;
        if self.position == self.fade {
            self.finish();
            if !self.is_fading() {
                out[count..].fill(1.0);
                return (from, to, out.len());
            }
        }
        (from, to, count)
    }
}

#[cfg(test)]
mod tests {
    use super::{Declick, Switch};

    #[test]
    fn declick_crossfades_and_stages_a_third_change() {
        let mut declick = Declick::new(0u8);
        declick.set_length(4);
        assert!(!declick.is_fading());
        declick.set_target(1);
        assert!(declick.is_fading());
        let first = declick.next_value();
        assert_eq!((first.from, first.to, first.mix), (0, 1, 0.25));
        // Two changes mid-fade: only the last waits for the fade to end.
        declick.set_target(2);
        declick.set_target(3);
        assert_eq!(declick.target(), 3);
        let mixes: Vec<_> = (0..3).map(|_| declick.next_value()).collect();
        assert_eq!(
            mixes
                .iter()
                .map(|s| (s.from, s.to, s.mix))
                .collect::<Vec<_>>(),
            [(0, 1, 0.5), (0, 1, 0.75), (0, 1, 1.0)]
        );
        // The staged fade starts from the value just reached.
        assert!(declick.is_fading());
        assert_eq!(
            declick.next_value(),
            Switch {
                from: 1,
                to: 3,
                mix: 0.25
            }
        );
        for _ in 0..3 {
            declick.next_value();
        }
        assert!(!declick.is_fading());
        assert_eq!(
            declick.next_value(),
            Switch {
                from: 3,
                to: 3,
                mix: 1.0
            }
        );
    }

    #[test]
    fn declick_change_back_mid_fade_cancels_the_staged_value() {
        let mut declick = Declick::new(false);
        declick.set_length(2);
        declick.set_target(true);
        declick.set_target(false);
        declick.set_target(true);
        assert!(
            declick.target(),
            "back to the fading-in value: nothing staged"
        );
        declick.next_value();
        declick.next_value();
        assert!(!declick.is_fading());
        assert!(declick.to());
    }

    #[test]
    fn declick_fill_matches_per_sample_and_stops_at_a_staged_fade() {
        let mut per_sample = Declick::new(0u8);
        let mut filled = per_sample;
        for declick in [&mut per_sample, &mut filled] {
            declick.set_time(1.0, 3000.0); // 3 samples
            declick.set_target(1);
            declick.set_target(2);
        }
        let expected: Vec<_> = (0..8).map(|_| per_sample.next_value()).collect();
        let mut out = [0.0; 8];
        let (from, to, count) = filled.fill(&mut out);
        assert_eq!((from, to, count), (0, 1, 3));
        let (from, to, rest) = filled.fill(&mut out[3..]);
        assert_eq!(
            (from, to, rest),
            (1, 2, 5),
            "the second fade ends inside: rest is 1.0"
        );
        for (switch, mix) in expected.iter().zip(out) {
            assert_eq!(switch.mix, mix);
        }
        assert_eq!(
            expected[7],
            Switch {
                from: 2,
                to: 2,
                mix: 1.0
            }
        );
    }

    #[test]
    fn declick_without_a_fade_time_steps_and_blend_mixes() {
        let mut declick = Declick::new(1u8);
        declick.set_time(0.0, 48_000.0);
        declick.set_target(2);
        assert!(!declick.is_fading());
        assert_eq!(
            declick.next_value(),
            Switch {
                from: 2,
                to: 2,
                mix: 1.0
            }
        );
        declick.set_time(f32::NAN, 48_000.0);
        declick.set_target(3);
        assert_eq!(declick.to(), 3);
        let half = Switch {
            from: 0u8,
            to: 1,
            mix: 0.25,
        };
        assert_eq!(half.blend(1.0, 3.0), 1.5);
        declick.set_length(10);
        declick.set_target(4);
        declick.reset(5);
        assert!(!declick.is_fading());
        assert_eq!((declick.from(), declick.to()), (5, 5));
    }
}
