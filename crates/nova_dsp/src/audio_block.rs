//! Multi-channel buffers and views.
//!
//! [`AudioBuffer`] owns its channels; [`AudioBlock`] and [`AudioBlockMut`] borrow any
//! channels (`&mut [Vec<f32>]`, `&mut [&mut [f32]]`, `&mut [[f32; N]]`, a buffer's) over a
//! frame range, so the same code works on a plugin `Block`'s storage, on an owned scratch
//! buffer and on a part of either. Views narrow to a sub-range of frames
//! ([`sub_block`](AudioBlockMut::sub_block)), a subset of channels
//! ([`channels`](AudioBlockMut::channels)) or one channel, and do whole-block arithmetic
//! with the [`buffer`] operations. Nothing but [`AudioBuffer::new`] and a growing
//! [`AudioBuffer::set_size`] allocates.
//!
//! ```
//! use nova_dsp::{AudioBlockMut, AudioBuffer};
//!
//! let mut scratch = AudioBuffer::new(2, 512);
//! let mut host = vec![vec![0.5_f32; 512]; 2];
//! let mut output = AudioBlockMut::new(&mut host);
//! scratch.block_mut().copy_from(&output.as_block());
//! scratch.block_mut().apply_gain(0.5);
//! output.sub_block(0, 256).add_from(&scratch.block().sub_block(0, 256));
//! assert_eq!(output.channel(1)[0], 0.75);
//! assert_eq!(output.channel(1)[300], 0.5);
//! ```

use crate::buffer;

/// Clamps `start..start + len` to `available` frames.
#[inline]
fn clamp_range(available: usize, start: usize, len: usize) -> (usize, usize) {
    let start = start.min(available);
    (start, len.min(available - start))
}

/// The shortest channel's length (0 without channels).
pub(crate) fn shortest<C: AsRef<[f32]>>(channels: &[C]) -> usize {
    channels
        .iter()
        .map(|channel| channel.as_ref().len())
        .min()
        .unwrap_or(0)
}

/// [`shortest`] of channels that are only [`AsMut`].
pub(crate) fn shortest_mut<C: AsMut<[f32]>>(channels: &mut [C]) -> usize {
    channels
        .iter_mut()
        .map(|channel| channel.as_mut().len())
        .min()
        .unwrap_or(0)
}

/// A read-only view of channels over a frame range.
#[derive(Debug)]
pub struct AudioBlock<'a, C> {
    channels: &'a [C],
    start: usize,
    len: usize,
}

impl<C> Clone for AudioBlock<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C> Copy for AudioBlock<'_, C> {}

impl<'a, C: AsRef<[f32]>> AudioBlock<'a, C> {
    /// Every frame of every channel (the shortest channel's length).
    pub fn new(channels: &'a [C]) -> Self {
        Self {
            len: shortest(channels),
            channels,
            start: 0,
        }
    }

    /// Frames `start..start + len`, clamped to the shortest channel.
    pub fn with_range(channels: &'a [C], start: usize, len: usize) -> Self {
        let (start, len) = clamp_range(shortest(channels), start, len);
        Self {
            channels,
            start,
            len,
        }
    }

    /// Channels in the view.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Frames per channel.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True with no channels or no frames.
    pub fn is_empty(&self) -> bool {
        self.len == 0 || self.channels.is_empty()
    }

    /// Channel `index`'s frames.
    ///
    /// # Panics
    ///
    /// Past the last channel.
    pub fn channel(&self, index: usize) -> &'a [f32] {
        &self.channels[index].as_ref()[self.start..self.start + self.len]
    }

    /// Frames `start..start + len` of this view, clamped to it.
    pub fn sub_block(&self, start: usize, len: usize) -> Self {
        let (offset, len) = clamp_range(self.len, start, len);
        Self {
            channels: self.channels,
            start: self.start + offset,
            len,
        }
    }

    /// Channels `first..first + count` (clamped).
    pub fn channels(&self, first: usize, count: usize) -> Self {
        let (first, count) = clamp_range(self.channels.len(), first, count);
        Self {
            channels: &self.channels[first..first + count],
            start: self.start,
            len: self.len,
        }
    }

    /// One channel as a block.
    pub fn single_channel(&self, index: usize) -> Self {
        self.channels(index, 1)
    }

    /// Each channel's frames, in order.
    pub fn iter(&self) -> impl Iterator<Item = &'a [f32]> + '_ {
        (0..self.channels.len()).map(|index| self.channel(index))
    }

    /// The largest absolute sample over every channel.
    pub fn peak(&self) -> f32 {
        self.iter().map(buffer::peak).fold(0.0, f32::max)
    }

    /// RMS over every channel together.
    pub fn rms(&self) -> f32 {
        if self.is_empty() {
            return 0.0;
        }
        let sum: f64 = self
            .iter()
            .flatten()
            .map(|&s| f64::from(s) * f64::from(s))
            .sum();
        (sum / (self.len * self.channels.len()) as f64).sqrt() as f32
    }

    /// The smallest and largest sample over every channel; `(0, 0)` when empty.
    pub fn min_max(&self) -> (f32, f32) {
        if self.is_empty() {
            return (0.0, 0.0);
        }
        self.iter()
            .map(buffer::min_max)
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), (l, h)| {
                (lo.min(l), hi.max(h))
            })
    }

    /// Copies into `target` channel by channel, over the common channels and frames.
    pub fn copy_to<D: AsRef<[f32]> + AsMut<[f32]>>(&self, target: &mut AudioBlockMut<'_, D>) {
        target.copy_from(self);
    }
}

/// A mutable view of channels over a frame range.
#[derive(Debug)]
pub struct AudioBlockMut<'a, C> {
    channels: &'a mut [C],
    start: usize,
    len: usize,
}

impl<'a, C: AsRef<[f32]> + AsMut<[f32]>> AudioBlockMut<'a, C> {
    /// Every frame of every channel (the shortest channel's length).
    pub fn new(channels: &'a mut [C]) -> Self {
        Self {
            len: shortest(channels),
            channels,
            start: 0,
        }
    }

    /// Frames `start..start + len`, clamped to the shortest channel: exactly what a plugin
    /// `Block` holds (its buffers and its span).
    pub fn with_range(channels: &'a mut [C], start: usize, len: usize) -> Self {
        let (start, len) = clamp_range(shortest(channels), start, len);
        Self {
            channels,
            start,
            len,
        }
    }

    /// Channels in the view.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Frames in the view.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True with no channels or no frames.
    pub fn is_empty(&self) -> bool {
        self.len == 0 || self.channels.is_empty()
    }

    /// Channel `index`'s frames.
    ///
    /// # Panics
    ///
    /// Past the last channel.
    pub fn channel(&self, index: usize) -> &[f32] {
        &self.channels[index].as_ref()[self.start..self.start + self.len]
    }

    /// Channel `index`'s frames, to write.
    ///
    /// # Panics
    ///
    /// Past the last channel.
    pub fn channel_mut(&mut self, index: usize) -> &mut [f32] {
        let (start, len) = (self.start, self.len);
        &mut self.channels[index].as_mut()[start..start + len]
    }

    /// A read-only view of the same frames.
    pub fn as_block(&self) -> AudioBlock<'_, C> {
        AudioBlock {
            channels: self.channels,
            start: self.start,
            len: self.len,
        }
    }

    /// Frames `start..start + len` of this view, clamped to it.
    pub fn sub_block(&mut self, start: usize, len: usize) -> AudioBlockMut<'_, C> {
        let (offset, len) = clamp_range(self.len, start, len);
        AudioBlockMut {
            channels: self.channels,
            start: self.start + offset,
            len,
        }
    }

    /// Channels `first..first + count` (clamped).
    pub fn channels(&mut self, first: usize, count: usize) -> AudioBlockMut<'_, C> {
        let (first, count) = clamp_range(self.channels.len(), first, count);
        AudioBlockMut {
            channels: &mut self.channels[first..first + count],
            start: self.start,
            len: self.len,
        }
    }

    /// One channel as a block.
    pub fn single_channel(&mut self, index: usize) -> AudioBlockMut<'_, C> {
        self.channels(index, 1)
    }

    /// Calls `f` with each channel's index and frames.
    pub fn for_each_channel(&mut self, mut f: impl FnMut(usize, &mut [f32])) {
        let (start, len) = (self.start, self.len);
        for (index, channel) in self.channels.iter_mut().enumerate() {
            f(index, &mut channel.as_mut()[start..start + len]);
        }
    }

    /// Two channels at once (`None` if either is out of range or they're the same).
    pub fn pair_mut(&mut self, a: usize, b: usize) -> Option<(&mut [f32], &mut [f32])> {
        let (start, len) = (self.start, self.len);
        if a == b || a.max(b) >= self.channels.len() {
            return None;
        }
        let (low, high) = (a.min(b), a.max(b));
        let (head, tail) = self.channels.split_at_mut(high);
        let (first, second) = (
            &mut head[low].as_mut()[start..start + len],
            &mut tail[0].as_mut()[start..start + len],
        );
        Some(if a < b {
            (first, second)
        } else {
            (second, first)
        })
    }

    /// Silence in every channel.
    pub fn clear(&mut self) {
        self.for_each_channel(|_, c| buffer::clear(c));
    }

    /// Every sample set to `value`.
    pub fn fill(&mut self, value: f32) {
        self.for_each_channel(|_, c| buffer::fill(c, value));
    }

    /// Every sample times `gain`.
    pub fn apply_gain(&mut self, gain: f32) {
        self.for_each_channel(|_, c| buffer::apply_gain(c, gain));
    }

    /// A gain moving linearly from `from` to `to` over the block, on every channel.
    pub fn apply_gain_ramp(&mut self, from: f32, to: f32) {
        self.for_each_channel(|_, c| buffer::apply_gain_ramp(c, from, to));
    }

    /// Adds `value` to every sample.
    pub fn add_scalar(&mut self, value: f32) {
        self.for_each_channel(|_, c| buffer::add_scalar(c, value));
    }

    /// Flips the polarity of every sample.
    pub fn negate(&mut self) {
        self.for_each_channel(|_, c| buffer::negate(c));
    }

    /// Replaces every sample with its absolute value.
    pub fn abs(&mut self) {
        self.for_each_channel(|_, c| buffer::abs(c));
    }

    /// Limits every sample to `low..=high`.
    pub fn clip(&mut self, low: f32, high: f32) {
        self.for_each_channel(|_, c| buffer::clip(c, low, high));
    }

    /// Reverses the frames of every channel.
    pub fn reverse(&mut self) {
        self.for_each_channel(|_, c| buffer::reverse(c));
    }

    /// Runs `op(target, source)` over the common channels and frames.
    fn zip_with<D: AsRef<[f32]>>(
        &mut self,
        source: &AudioBlock<'_, D>,
        op: impl Fn(&mut [f32], &[f32]),
    ) {
        let len = self.len.min(source.len);
        let count = self.channels.len().min(source.channels.len());
        for index in 0..count {
            op(
                &mut self.channel_mut(index)[..len],
                &source.channel(index)[..len],
            );
        }
    }

    /// Copies `source` in over the common channels and frames.
    pub fn copy_from<D: AsRef<[f32]>>(&mut self, source: &AudioBlock<'_, D>) {
        self.zip_with(source, buffer::copy);
    }

    /// Adds `source` over the common channels and frames.
    pub fn add_from<D: AsRef<[f32]>>(&mut self, source: &AudioBlock<'_, D>) {
        self.zip_with(source, buffer::add);
    }

    /// `self += source × gain`.
    pub fn add_scaled_from<D: AsRef<[f32]>>(&mut self, source: &AudioBlock<'_, D>, gain: f32) {
        self.zip_with(source, |t, s| buffer::add_scaled(t, s, gain));
    }

    /// Subtracts `source` over the common channels and frames.
    pub fn subtract_from<D: AsRef<[f32]>>(&mut self, source: &AudioBlock<'_, D>) {
        self.zip_with(source, buffer::subtract);
    }

    /// `self ×= source`, sample by sample.
    pub fn multiply_by<D: AsRef<[f32]>>(&mut self, source: &AudioBlock<'_, D>) {
        self.zip_with(source, buffer::multiply);
    }

    /// The largest absolute sample over every channel.
    pub fn peak(&self) -> f32 {
        self.as_block().peak()
    }

    /// The RMS level over every channel and frame.
    pub fn rms(&self) -> f32 {
        self.as_block().rms()
    }

    /// The smallest and largest sample over every channel; `(0, 0)` when empty.
    pub fn min_max(&self) -> (f32, f32) {
        self.as_block().min_max()
    }
}

/// An owned multi-channel buffer: scratch space, a pre-rendered sample, an IR. Shrinking
/// with [`set_size`](Self::set_size) keeps the memory, so it can be resized on the audio
/// thread within what it has held before.
#[derive(Debug, Clone, Default)]
pub struct AudioBuffer {
    /// At least `channels` vectors, each at least `len` long.
    data: Vec<Vec<f32>>,
    channels: usize,
    len: usize,
}

impl PartialEq for AudioBuffer {
    /// Same shape and samples (spare capacity doesn't count).
    fn eq(&self, other: &Self) -> bool {
        self.channels == other.channels
            && self.len == other.len
            && (0..self.channels).all(|index| self.channel(index) == other.channel(index))
    }
}

impl AudioBuffer {
    /// Silence, `channels × len`. Allocates.
    pub fn new(channels: usize, len: usize) -> Self {
        Self {
            data: vec![vec![0.0; len]; channels],
            channels,
            len,
        }
    }

    /// Takes ownership of channel vectors (all cut to the shortest).
    pub fn from_channels(data: Vec<Vec<f32>>) -> Self {
        let len = shortest(&data);
        Self {
            channels: data.len(),
            data,
            len,
        }
    }

    /// Channels in the buffer.
    pub fn channel_count(&self) -> usize {
        self.channels
    }

    /// Frames per channel.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True with no channels or no frames.
    pub fn is_empty(&self) -> bool {
        self.len == 0 || self.channels == 0
    }

    /// Resizes to `channels × len`, keeping the existing samples where they fit; new
    /// samples are silent. Allocates only to grow beyond the largest size held so far.
    pub fn set_size(&mut self, channels: usize, len: usize) {
        if self.data.len() < channels {
            self.data.resize_with(channels, Vec::new);
        }
        for (index, channel) in self.data.iter_mut().enumerate().take(channels) {
            let kept = if index < self.channels { self.len } else { 0 };
            if channel.len() < len {
                channel.resize(len, 0.0);
            }
            channel[kept.min(len)..len].fill(0.0);
        }
        self.channels = channels;
        self.len = len;
    }

    /// Channel `index`'s frames.
    ///
    /// # Panics
    ///
    /// Past the last channel.
    pub fn channel(&self, index: usize) -> &[f32] {
        // Sliced to the channels in use: a buffer shrunk by `set_size` keeps the storage
        // of the channels it dropped.
        &self.data[..self.channels][index][..self.len]
    }

    /// Channel `index`'s frames, to write.
    ///
    /// # Panics
    ///
    /// Past the last channel.
    pub fn channel_mut(&mut self, index: usize) -> &mut [f32] {
        &mut self.data[..self.channels][index][..self.len]
    }

    /// A read-only view of the whole buffer.
    pub fn block(&self) -> AudioBlock<'_, Vec<f32>> {
        AudioBlock {
            channels: &self.data[..self.channels],
            start: 0,
            len: self.len,
        }
    }

    /// A mutable view of the whole buffer.
    pub fn block_mut(&mut self) -> AudioBlockMut<'_, Vec<f32>> {
        AudioBlockMut {
            channels: &mut self.data[..self.channels],
            start: 0,
            len: self.len,
        }
    }

    /// Silence in every channel; the size stays.
    pub fn clear(&mut self) {
        self.block_mut().clear();
    }

    /// The channel vectors, each cut to [`len`](Self::len) (the spare capacity is
    /// dropped).
    pub fn into_channels(mut self) -> Vec<Vec<f32>> {
        self.data.truncate(self.channels);
        for channel in &mut self.data {
            channel.truncate(self.len);
        }
        self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_narrow_and_do_arithmetic() {
        let mut storage = vec![vec![1.0_f32, 2.0, 3.0, 4.0], vec![-1.0, -2.0, -3.0, -4.0]];
        let mut block = AudioBlockMut::with_range(&mut storage, 1, 10);
        assert_eq!((block.channel_count(), block.len()), (2, 3));
        assert_eq!(block.channel(0), [2.0, 3.0, 4.0]);
        block.sub_block(1, 1).apply_gain(10.0);
        assert_eq!(block.channel(0), [2.0, 30.0, 4.0]);
        assert_eq!(block.channel(1), [-2.0, -30.0, -4.0]);
        block.single_channel(1).negate();
        assert_eq!(block.channel(1), [2.0, 30.0, 4.0]);
        assert_eq!(block.peak(), 30.0);
        assert_eq!(block.min_max(), (2.0, 30.0));
        block.channels(5, 2).clear(); // out of range: no channels, nothing happens
        block.reverse();
        assert_eq!(block.channel(0), [4.0, 30.0, 2.0]);
        block.add_scalar(-2.0);
        block.clip(-1.0, 20.0);
        assert_eq!(block.channel(0), [2.0, 20.0, 0.0]);
        let (a, b) = block.pair_mut(1, 0).unwrap();
        a[0] = 7.0;
        b[0] = 8.0;
        assert!(block.pair_mut(0, 0).is_none() && block.pair_mut(0, 2).is_none());
        assert_eq!(storage[0][..2], [1.0, 8.0]);
        assert_eq!(storage[1][..2], [-1.0, 7.0]);

        // Arithmetic between blocks of different shapes uses the common part.
        let source = [[1.0_f32; 2]];
        let mut target = vec![vec![0.5_f32; 3]; 2];
        let mut view = AudioBlockMut::new(&mut target);
        view.add_from(&AudioBlock::new(&source));
        assert_eq!(view.channel(0), [1.5, 1.5, 0.5]);
        assert_eq!(view.channel(1), [0.5, 0.5, 0.5]);
        view.subtract_from(&AudioBlock::new(&source));
        view.add_scaled_from(&AudioBlock::new(&source), 3.0);
        view.multiply_by(&AudioBlock::new(&[[2.0_f32; 3]]));
        assert_eq!(view.channel(0), [7.0, 7.0, 1.0]);
        let rms = AudioBlock::new(&[[1.0_f32, -1.0], [3.0, -3.0]]).rms();
        assert!((rms - 5.0_f32.sqrt()).abs() < 1e-6);
        assert_eq!(AudioBlock::<[f32; 0]>::new(&[]).rms(), 0.0);
    }

    #[test]
    #[should_panic(expected = "index out of bounds: the len is 1 but the index is 1")]
    fn a_channel_dropped_by_a_shrink_is_out_of_range() {
        let mut buffer = AudioBuffer::new(2, 4);
        buffer.set_size(1, 4);
        let _ = buffer.channel(1);
    }

    #[test]
    #[should_panic(expected = "index out of bounds: the len is 1 but the index is 1")]
    fn a_channel_dropped_by_a_shrink_can_t_be_written() {
        let mut buffer = AudioBuffer::new(2, 4);
        buffer.set_size(1, 4);
        let _ = buffer.channel_mut(1);
    }

    #[test]
    fn audio_buffers_resize_without_losing_samples() {
        let mut buffer = AudioBuffer::new(1, 4);
        buffer.block_mut().fill(1.0);
        buffer.set_size(2, 6);
        assert_eq!(buffer.channel(0), [1.0, 1.0, 1.0, 1.0, 0.0, 0.0]);
        assert_eq!(buffer.channel(1), [0.0; 6]);
        buffer.set_size(1, 2);
        assert_eq!(buffer.channel(0), [1.0, 1.0]);
        // Growing back within what it held is silent beyond the kept part.
        buffer.set_size(2, 5);
        assert_eq!(buffer.channel(0), [1.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(buffer.channel(1), [0.0; 5]);
        let mut copy = AudioBuffer::new(2, 5);
        buffer.block().copy_to(&mut copy.block_mut());
        assert_eq!(copy, {
            let mut expected = AudioBuffer::new(2, 5);
            expected.channel_mut(0)[..2].fill(1.0);
            expected
        });
        let channels = AudioBuffer::from_channels(vec![vec![1.0; 3], vec![2.0; 2]]);
        assert_eq!(channels.into_channels(), [vec![1.0; 2], vec![2.0; 2]]);
    }
}
