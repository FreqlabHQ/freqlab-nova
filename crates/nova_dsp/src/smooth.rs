//! The smoothing the units apply to their own settings, so a setter called between
//! blocks doesn't click: [`LinearRamp`] reaches the target in a fixed number of samples,
//! [`OnePoleSmoother`] approaches it exponentially. (A plugin smooths its parameters with
//! `nova_params`' smoothers; these are for values a unit derives from its settings.)

/// A value moving linearly to its target over a number of samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LinearRamp {
    value: f32,
    target: f32,
    step: f32,
    remaining: usize,
}

impl LinearRamp {
    /// At rest at `value`.
    pub(crate) const fn new(value: f32) -> Self {
        Self {
            value,
            target: value,
            step: 0.0,
            remaining: 0,
        }
    }

    /// Ramps from the current value to `target` over `samples` samples; 0 jumps.
    pub(crate) fn set(&mut self, target: f32, samples: usize) {
        if samples == 0 {
            *self = Self::new(target);
        } else {
            self.target = target;
            self.remaining = samples;
            self.step = (target - self.value) / samples as f32;
        }
    }

    /// [`set`](Self::set), unless `target` is already where the ramp is heading: a ramp
    /// in progress then carries on instead of starting over.
    pub(crate) fn retarget(&mut self, target: f32, samples: usize) {
        if samples == 0 || target != self.target {
            self.set(target, samples);
        }
    }

    /// Jumps to the target.
    pub(crate) fn snap(&mut self) {
        self.value = self.target;
        self.remaining = 0;
    }

    /// Advances one sample and returns the value. The last step lands on the target
    /// exactly, whatever the steps before it rounded to.
    #[inline]
    pub(crate) fn next(&mut self) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            self.value = if self.remaining == 0 {
                self.target
            } else {
                self.value + self.step
            };
        }
        self.value
    }

    /// The value now (mid-ramp, the current one).
    pub(crate) fn value(&self) -> f32 {
        self.value
    }

    pub(crate) fn is_ramping(&self) -> bool {
        self.remaining > 0
    }
}

/// A value approaching its target exponentially (a one-pole low-pass on the setting).
/// It lands on the target outright once within a millionth of it (within 1e-6 for
/// targets smaller than 1), or once a step no longer moves it, which happens short of a
/// large target in `f32`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OnePoleSmoother {
    value: f32,
    target: f32,
    coefficient: f32,
}

impl OnePoleSmoother {
    /// At rest at `value`, with a time constant of `ms`.
    pub(crate) fn new(value: f32, ms: f32, sample_rate: f64) -> Self {
        Self {
            value,
            target: value,
            coefficient: crate::env::one_pole(ms, sample_rate),
        }
    }

    pub(crate) fn set(&mut self, target: f32) {
        self.target = target;
    }

    /// Jumps to the target.
    pub(crate) fn snap(&mut self) {
        self.value = self.target;
    }

    /// Advances one sample and returns the value.
    #[inline]
    pub(crate) fn next(&mut self) -> f32 {
        let next = self.value + (self.target - self.value) * self.coefficient;
        let close = (self.target - next).abs() < 1e-6 * self.target.abs().max(1.0);
        self.value = if close || next == self.value {
            self.target
        } else {
            next
        };
        self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linear_ramp_lands_exactly_on_its_target() {
        let mut ramp = LinearRamp::new(0.0);
        ramp.set(1.0, 3);
        assert!(ramp.is_ramping());
        let steps = [ramp.next(), ramp.next(), ramp.next(), ramp.next()];
        assert!((steps[0] - 1.0 / 3.0).abs() < 1e-6 && (steps[1] - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(steps[2..], [1.0, 1.0]);
        assert!(!ramp.is_ramping());
        // Zero samples jump; `snap` ends a ramp at its target.
        ramp.set(0.25, 0);
        assert_eq!((ramp.value(), ramp.is_ramping()), (0.25, false));
        ramp.set(4.0, 100);
        ramp.next();
        ramp.snap();
        assert_eq!((ramp.next(), ramp.is_ramping()), (4.0, false));
    }

    #[test]
    fn retargeting_to_the_same_target_lets_the_ramp_carry_on() {
        let mut carried = LinearRamp::new(0.0);
        let mut restarted = carried;
        carried.set(1.0, 4);
        restarted.set(1.0, 4);
        carried.next();
        restarted.next();
        carried.retarget(1.0, 4);
        restarted.set(1.0, 4);
        assert_eq!(carried.next(), 0.5);
        assert_eq!(restarted.next(), 0.25 + 0.75 / 4.0);
        carried.retarget(0.0, 0);
        assert_eq!((carried.value(), carried.is_ramping()), (0.0, false));
    }

    #[test]
    fn a_one_pole_smoother_settles_on_its_target() {
        let mut smoother = OnePoleSmoother::new(0.0, 1.0, 48_000.0);
        smoother.set(1.0);
        let first = smoother.next();
        assert!(first > 0.0 && first < 0.05);
        let settled = (0..4_800).map(|_| smoother.next()).last().unwrap();
        assert!((settled - 1.0).abs() < 1e-5, "{settled}");
        smoother.set(0.0);
        smoother.snap();
        assert_eq!(smoother.next(), 0.0);
    }

    #[test]
    fn a_one_pole_smoother_reaches_a_large_target_exactly() {
        // A cutoff in hertz: within a millionth of 1 is finer than f32 resolves there.
        let mut smoother = OnePoleSmoother::new(20.0, 1.0, 48_000.0);
        smoother.set(18_000.0);
        let settled = (0..4_800).map(|_| smoother.next()).last().unwrap();
        assert_eq!(settled, 18_000.0);
        // A time constant so long that a step rounds to nothing: no stall short of it.
        let mut slow = OnePoleSmoother::new(1_000.0, 1.0e6, 48_000.0);
        slow.set(1_000.5);
        let settled = (0..10).map(|_| slow.next()).last().unwrap();
        assert_eq!(settled, 1_000.5);
    }
}
