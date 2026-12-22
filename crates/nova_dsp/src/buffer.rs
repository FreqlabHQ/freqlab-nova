//! Whole-block operations on sample slices. `Block`'s channels are plain `&mut [f32]`, so
//! these work on them directly. Plain loops the compiler vectorizes; allocation-free.

/// Fills with silence.
#[inline]
pub fn clear(samples: &mut [f32]) {
    samples.fill(0.0);
}

/// `target[i] = source[i]` over the shorter length.
#[inline]
pub fn copy(target: &mut [f32], source: &[f32]) {
    let len = target.len().min(source.len());
    target[..len].copy_from_slice(&source[..len]);
}

/// `target[i] += source[i]`.
#[inline]
pub fn add(target: &mut [f32], source: &[f32]) {
    for (t, s) in target.iter_mut().zip(source) {
        *t += s;
    }
}

/// `target[i] += source[i] × gain`.
#[inline]
pub fn add_scaled(target: &mut [f32], source: &[f32], gain: f32) {
    for (t, s) in target.iter_mut().zip(source) {
        *t += s * gain;
    }
}

/// `samples[i] ×= gain`.
#[inline]
pub fn apply_gain(samples: &mut [f32], gain: f32) {
    for s in samples {
        *s *= gain;
    }
}

/// A gain moving linearly from `from` to `to` over the slice (the last sample gets `to`),
/// so a gain change doesn't click.
#[inline]
pub fn apply_gain_ramp(samples: &mut [f32], from: f32, to: f32) {
    let len = samples.len();
    if len == 0 {
        return;
    }
    let step = (to - from) / len as f32;
    for (index, s) in samples.iter_mut().enumerate() {
        *s *= from + step * (index + 1) as f32;
    }
}

/// `target[i] ×= source[i]`.
#[inline]
pub fn multiply(target: &mut [f32], source: &[f32]) {
    for (t, s) in target.iter_mut().zip(source) {
        *t *= s;
    }
}

/// The largest absolute sample (0 for an empty slice; NaN is ignored).
#[inline]
pub fn peak(samples: &[f32]) -> f32 {
    crate::simd::peak(samples)
}

/// Root mean square (0 for an empty slice). Summed in f64, so long blocks stay accurate.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (crate::simd::sum_of_squares(samples) / samples.len() as f64).sqrt() as f32
}

/// The smallest and largest sample; `(0, 0)` for an empty slice.
pub fn min_max(samples: &[f32]) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    crate::simd::min_max(samples)
}

/// Whether every sample is finite (no NaN or infinity).
pub fn is_finite(samples: &[f32]) -> bool {
    samples.iter().all(|s| s.is_finite())
}

/// The average of `channels` into `out` (an equal mix: a mono sum that doesn't get louder
/// with more channels). Uses the shortest length among them.
pub fn sum_to_mono<C: AsRef<[f32]>>(channels: &[C], out: &mut [f32]) {
    let len = channels
        .iter()
        .map(|channel| channel.as_ref().len())
        .min()
        .unwrap_or(0)
        .min(out.len());
    out[..len].fill(0.0);
    if channels.is_empty() {
        return;
    }
    let gain = 1.0 / channels.len() as f32;
    for channel in channels {
        add_scaled(&mut out[..len], &channel.as_ref()[..len], gain);
    }
}

/// Channels to one interleaved buffer (`L R L R ...`): `out` holds `frames × channels`.
pub fn interleave<C: AsRef<[f32]>>(channels: &[C], out: &mut [f32]) {
    let count = channels.len();
    if count == 0 {
        return;
    }
    for (frame, chunk) in out.chunks_exact_mut(count).enumerate() {
        for (sample, channel) in chunk.iter_mut().zip(channels) {
            *sample = channel.as_ref().get(frame).copied().unwrap_or(0.0);
        }
    }
}

/// An interleaved buffer back to channels.
pub fn deinterleave<C: AsMut<[f32]>>(input: &[f32], channels: &mut [C]) {
    let count = channels.len();
    if count == 0 {
        return;
    }
    for (frame, chunk) in input.chunks_exact(count).enumerate() {
        for (sample, channel) in chunk.iter().zip(channels.iter_mut()) {
            if let Some(target) = channel.as_mut().get_mut(frame) {
                *target = *sample;
            }
        }
    }
}

/// Reverses the order of the samples.
#[inline]
pub fn reverse(samples: &mut [f32]) {
    samples.reverse();
}

// Element-wise arithmetic, each over the shortest of its slices.

/// `samples[i] = value`.
#[inline]
pub fn fill(samples: &mut [f32], value: f32) {
    samples.fill(value);
}

/// `target[i] = source[i] × gain`.
#[inline]
pub fn copy_scaled(target: &mut [f32], source: &[f32], gain: f32) {
    for (t, s) in target.iter_mut().zip(source) {
        *t = s * gain;
    }
}

/// `samples[i] += value`: a DC offset.
#[inline]
pub fn add_scalar(samples: &mut [f32], value: f32) {
    for s in samples {
        *s += value;
    }
}

/// `target[i] = a[i] + b[i]`.
#[inline]
pub fn add_into(target: &mut [f32], a: &[f32], b: &[f32]) {
    for ((t, a), b) in target.iter_mut().zip(a).zip(b) {
        *t = a + b;
    }
}

/// `target[i] -= source[i]`.
#[inline]
pub fn subtract(target: &mut [f32], source: &[f32]) {
    for (t, s) in target.iter_mut().zip(source) {
        *t -= s;
    }
}

/// `target[i] = a[i] - b[i]`.
#[inline]
pub fn subtract_into(target: &mut [f32], a: &[f32], b: &[f32]) {
    for ((t, a), b) in target.iter_mut().zip(a).zip(b) {
        *t = a - b;
    }
}

/// `target[i] -= source[i] × gain`.
#[inline]
pub fn subtract_scaled(target: &mut [f32], source: &[f32], gain: f32) {
    for (t, s) in target.iter_mut().zip(source) {
        *t -= s * gain;
    }
}

/// `target[i] += a[i] × b[i]`: a multiply-accumulate.
#[inline]
pub fn add_product(target: &mut [f32], a: &[f32], b: &[f32]) {
    for ((t, a), b) in target.iter_mut().zip(a).zip(b) {
        *t += a * b;
    }
}

/// `target[i] = a[i] × b[i]`.
#[inline]
pub fn multiply_into(target: &mut [f32], a: &[f32], b: &[f32]) {
    for ((t, a), b) in target.iter_mut().zip(a).zip(b) {
        *t = a * b;
    }
}

/// `target[i] += source[i] × g`, `g` moving linearly from `from` to `to` (the last sample
/// gets `to`): mixing in at a changing level without a click.
#[inline]
pub fn add_with_ramp(target: &mut [f32], source: &[f32], from: f32, to: f32) {
    let len = target.len().min(source.len());
    if len == 0 {
        return;
    }
    let step = (to - from) / len as f32;
    for (index, (t, s)) in target.iter_mut().zip(source).enumerate() {
        *t += s * (from + step * (index + 1) as f32);
    }
}

/// `samples[i] = -samples[i]`.
#[inline]
pub fn negate(samples: &mut [f32]) {
    for s in samples {
        *s = -*s;
    }
}

/// `samples[i] = |samples[i]|`.
#[inline]
pub fn abs(samples: &mut [f32]) {
    for s in samples {
        *s = s.abs();
    }
}

/// `samples[i] = min(samples[i], limit)`; a NaN sample becomes `limit`.
#[inline]
pub fn min_with(samples: &mut [f32], limit: f32) {
    for s in samples {
        *s = s.min(limit);
    }
}

/// `samples[i] = max(samples[i], limit)`; a NaN sample becomes `limit`.
#[inline]
pub fn max_with(samples: &mut [f32], limit: f32) {
    for s in samples {
        *s = s.max(limit);
    }
}

/// `target[i] = min(a[i], b[i])`.
#[inline]
pub fn min_of(target: &mut [f32], a: &[f32], b: &[f32]) {
    for ((t, a), b) in target.iter_mut().zip(a).zip(b) {
        *t = a.min(*b);
    }
}

/// `target[i] = max(a[i], b[i])`.
#[inline]
pub fn max_of(target: &mut [f32], a: &[f32], b: &[f32]) {
    for ((t, a), b) in target.iter_mut().zip(a).zip(b) {
        *t = a.max(*b);
    }
}

/// Limits every sample to `low..=high`; NaN becomes `low`. Never panics, unlike
/// `f32::clamp` (with `low > high` every sample becomes `high`).
#[inline]
pub fn clip(samples: &mut [f32], low: f32, high: f32) {
    for s in samples {
        *s = crate::limits::clamp(*s, low, high);
    }
}

/// The smallest sample (0 for an empty slice; NaN is ignored).
pub fn min(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.iter().fold(f32::INFINITY, |low, &s| low.min(s))
}

/// The largest sample (0 for an empty slice; NaN is ignored).
pub fn max(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    samples
        .iter()
        .fold(f32::NEG_INFINITY, |high, &s| high.max(s))
}

/// Integers to floats times `scale`: `i32` sample data with `scale = 1.0 / 2^31`. See
/// [`crate::convert`] for packed PCM bytes.
#[inline]
pub fn int_to_float(target: &mut [f32], source: &[i32], scale: f32) {
    for (t, s) in target.iter_mut().zip(source) {
        *t = *s as f32 * scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_operations() {
        let mut a = vec![1.0_f32; 4];
        add_scaled(&mut a, &[1.0, 2.0, 3.0, 4.0], 0.5);
        assert_eq!(a, [1.5, 2.0, 2.5, 3.0]);
        apply_gain(&mut a, 2.0);
        assert_eq!(a, [3.0, 4.0, 5.0, 6.0]);
        let mut ramp = vec![1.0_f32; 4];
        apply_gain_ramp(&mut ramp, 0.0, 1.0);
        assert_eq!(ramp, [0.25, 0.5, 0.75, 1.0]);
        multiply(&mut ramp, &[2.0, 2.0, 2.0, 2.0]);
        assert_eq!(ramp, [0.5, 1.0, 1.5, 2.0]);
        assert_eq!(peak(&[0.5, -2.0, 1.0]), 2.0);
        assert!((rms(&[1.0, -1.0, 1.0, -1.0]) - 1.0).abs() < 1e-6);
        assert_eq!(min_max(&[0.5, -2.0, 1.0]), (-2.0, 1.0));
        assert!(!is_finite(&[0.0, f32::NAN]));
        let mut mono = [9.0; 3];
        sum_to_mono(&[vec![1.0, 2.0, 3.0], vec![3.0, 2.0, 1.0]], &mut mono);
        assert_eq!(mono, [2.0, 2.0, 2.0]);
        let mut interleaved = [0.0; 6];
        interleave(&[[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]], &mut interleaved);
        assert_eq!(interleaved, [1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
        let mut channels = [[0.0_f32; 3]; 2];
        deinterleave(&interleaved, &mut channels);
        assert_eq!(channels, [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        let mut target = [0.0; 2];
        copy(&mut target, &[7.0, 8.0, 9.0]);
        assert_eq!(target, [7.0, 8.0]);
        clear(&mut target);
        assert_eq!(target, [0.0, 0.0]);
        let mut backwards = [1.0, 2.0, 3.0];
        reverse(&mut backwards);
        assert_eq!(backwards, [3.0, 2.0, 1.0]);
    }

    #[test]
    fn vector_operations() {
        let a = [1.0_f32, -2.0, 3.0, -4.0];
        let b = [0.5_f32, 0.5, -1.0, 2.0];
        let mut t = [0.0_f32; 4];
        fill(&mut t, 2.0);
        assert_eq!(t, [2.0; 4]);
        copy_scaled(&mut t, &a, 0.5);
        assert_eq!(t, [0.5, -1.0, 1.5, -2.0]);
        add_scalar(&mut t, 1.0);
        assert_eq!(t, [1.5, 0.0, 2.5, -1.0]);
        add_into(&mut t, &a, &b);
        assert_eq!(t, [1.5, -1.5, 2.0, -2.0]);
        subtract(&mut t, &b);
        assert_eq!(t, [1.0, -2.0, 3.0, -4.0]);
        subtract_into(&mut t, &a, &b);
        assert_eq!(t, [0.5, -2.5, 4.0, -6.0]);
        subtract_scaled(&mut t, &a, 0.5);
        assert_eq!(t, [0.0, -1.5, 2.5, -4.0]);
        add_product(&mut t, &a, &b);
        assert_eq!(t, [0.5, -2.5, -0.5, -12.0]);
        multiply_into(&mut t, &a, &b);
        assert_eq!(t, [0.5, -1.0, -3.0, -8.0]);
        negate(&mut t);
        assert_eq!(t, [-0.5, 1.0, 3.0, 8.0]);
        let mut m = a;
        abs(&mut m);
        assert_eq!(m, [1.0, 2.0, 3.0, 4.0]);
        min_with(&mut m, 2.5);
        assert_eq!(m, [1.0, 2.0, 2.5, 2.5]);
        max_with(&mut m, 2.0);
        assert_eq!(m, [2.0, 2.0, 2.5, 2.5]);
        min_of(&mut t, &a, &b);
        assert_eq!(t, [0.5, -2.0, -1.0, -4.0]);
        max_of(&mut t, &a, &b);
        assert_eq!(t, [1.0, 0.5, 3.0, 2.0]);
        let mut c = [f32::NAN, -3.0, 0.25, 9.0];
        clip(&mut c, -1.0, 1.0);
        assert_eq!(c, [-1.0, -1.0, 0.25, 1.0]);
        assert_eq!((min(&a), max(&a)), (-4.0, 3.0));
        assert_eq!((min(&[]), max(&[])), (0.0, 0.0));
        let mut ramped = [0.0_f32; 4];
        add_with_ramp(&mut ramped, &[1.0; 4], 0.0, 1.0);
        assert_eq!(ramped, [0.25, 0.5, 0.75, 1.0]);
        let mut floats = [0.0_f32; 3];
        int_to_float(&mut floats, &[i32::MIN, 0, 1 << 30], 1.0 / 2_147_483_648.0);
        assert_eq!(floats, [-1.0, 0.0, 0.5]);
    }
}
