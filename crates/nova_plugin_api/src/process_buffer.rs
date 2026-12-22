use std::error::Error;
use std::fmt::{Display, Formatter};
use std::slice::Iter;

/// One audio port's channels for a call, as a backend hands them over: non-interleaved,
/// one pointer per channel, in 32-bit or 64-bit samples.
///
/// The layout is CLAP's `clap_audio_buffer`, so the CLAP adapter passes the host's array
/// through as it is. Backends of other formats fill an array of these, sized at
/// activation, from VST3 `AudioBusBuffers` or an AU `AudioBufferList` each block.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AudioPortBuffer {
    /// One pointer per channel, or null when the port's samples are 64-bit.
    pub data32: *mut *mut f32,
    /// One pointer per channel, or null when the port's samples are 32-bit.
    pub data64: *mut *mut f64,
    /// How many channel pointers the non-null array holds.
    pub channel_count: u32,
    /// The port's latency relative to the plugin's, in samples. 0 where the format has
    /// no such thing.
    pub latency: u32,
    /// Bit `n` set: channel `n` holds one value for the whole block (VST3 and AU silence
    /// flags arrive here).
    pub constant_mask: u64,
}

mod validated;

pub use validated::ValidatedBuffers;

/// Why a call's audio buffers were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioBufferError {
    /// A port's buffer could not be used.
    InvalidPortBuffer,
    /// A port with channels has no channel pointer array, or a channel pointer is null.
    InvalidChannelBuffer,
    /// A port's input and output have no sample type in common.
    MismatchedSampleType,
    /// Two output channels overlap in memory.
    AliasedOutputBuffer,
    /// An input channel overlaps an output channel in memory without being exactly its
    /// in-place partner (same port, same channel, same address).
    AliasedInputBuffer,
}

impl Display for AudioBufferError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPortBuffer => f.write_str("invalid audio port buffer"),
            Self::InvalidChannelBuffer => f.write_str("invalid audio channel buffer"),
            Self::MismatchedSampleType => {
                f.write_str("input and output audio buffers use different sample types")
            }
            Self::AliasedOutputBuffer => f.write_str("output audio buffers alias each other"),
            Self::AliasedInputBuffer => f.write_str(
                "an input audio buffer aliases an output other than its in-place partner",
            ),
        }
    }
}

impl Error for AudioBufferError {}

/// Audio buffer borrowed for a single `process()` call.
///
/// Audio is non-interleaved, port → channel → samples. Raw pointers are held for the
/// call; in-place aliasing is detected and resolved into safe slices when descending to
/// individual channels.
///
/// The port structs and their channel-pointer arrays are only ever read, through shared
/// references, so a host may pass one array as both a port's input and its output.
/// Exclusive access to the output samples comes from the `&mut` borrows taken on the way
/// down to a channel, not from the arrays.
#[derive(Debug)]
pub struct AudioProcessBuffer<'a> {
    inputs: &'a [AudioPortBuffer],
    outputs: &'a [AudioPortBuffer],
    frames_count: u32,
}

impl<'a> AudioProcessBuffer<'a> {
    /// A view over a call's audio ports, after checking them: every channel pointer
    /// non-null, one sample type per port pair, and no overlap between channels' memory
    /// (partial overlap included) except an input that is exactly its in-place partner
    /// (same port, same channel, same address).
    ///
    /// # Safety
    ///
    /// For `'a`: every port's channel pointer arrays must hold `channel_count` pointers
    /// that nothing writes, every input channel must be valid for reads of `frames_count`
    /// samples, and every output channel for reads and writes of them with nothing else
    /// reading or writing its samples. An input's pointer array may be its output's.
    ///
    /// # Errors
    ///
    /// The [`AudioBufferError`] for the first port that fails a check. The caller then
    /// owns the block: no slice over the buffers was made.
    pub unsafe fn from_raw_buffers(
        inputs: &'a [AudioPortBuffer],
        outputs: &'a mut [AudioPortBuffer],
        frames_count: u32,
    ) -> Result<Self, AudioBufferError> {
        validate_buffers(inputs, outputs, frames_count)?;
        Ok(Self {
            inputs,
            // Nothing writes a port struct; the exclusive borrow only keeps the caller
            // from using the outputs while this view lives.
            outputs: &*outputs,
            frames_count,
        })
    }

    /// Samples per channel in this call.
    pub fn frames_count(&self) -> u32 {
        self.frames_count
    }

    /// How many input ports the host passed in this call; not always the output count.
    pub fn input_port_count(&self) -> usize {
        self.inputs.len()
    }

    /// How many output ports the host passed in this call.
    pub fn output_port_count(&self) -> usize {
        self.outputs.len()
    }

    /// The larger of the two port counts: port `n`'s input and output form pair `n`, and
    /// either side may be missing.
    pub fn port_pair_count(&self) -> usize {
        self.input_port_count().max(self.output_port_count())
    }

    /// Port `index`'s input and output, or `None` when neither exists.
    pub fn port_pair(&mut self, index: usize) -> Option<AudioPortPair<'_>> {
        AudioPortPair::new(
            self.inputs.get(index),
            self.outputs.get(index),
            self.frames_count,
        )
    }

    /// Every port pair, in order.
    pub fn port_pairs(&mut self) -> AudioPortPairs<'_> {
        AudioPortPairs {
            inputs: self.inputs.iter(),
            outputs: self.outputs.iter(),
            frames_count: self.frames_count,
        }
    }
}

impl<'a> IntoIterator for &'a mut AudioProcessBuffer<'_> {
    type Item = AudioPortPair<'a>;
    type IntoIter = AudioPortPairs<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.port_pairs()
    }
}

/// Iterator over a call's port pairs ([`AudioProcessBuffer::port_pairs`]).
#[derive(Debug)]
pub struct AudioPortPairs<'a> {
    inputs: Iter<'a, AudioPortBuffer>,
    outputs: Iter<'a, AudioPortBuffer>,
    frames_count: u32,
}

impl<'a> Iterator for AudioPortPairs<'a> {
    type Item = AudioPortPair<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        AudioPortPair::new(self.inputs.next(), self.outputs.next(), self.frames_count)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len(), Some(self.len()))
    }
}

impl ExactSizeIterator for AudioPortPairs<'_> {
    fn len(&self) -> usize {
        self.inputs.len().max(self.outputs.len())
    }
}

/// One port's input and output buffers; either may be missing.
#[derive(Debug)]
pub struct AudioPortPair<'a> {
    input: Option<&'a AudioPortBuffer>,
    output: Option<&'a AudioPortBuffer>,
    frames_count: u32,
}

impl<'a> AudioPortPair<'a> {
    fn new(
        input: Option<&'a AudioPortBuffer>,
        output: Option<&'a AudioPortBuffer>,
        frames_count: u32,
    ) -> Option<Self> {
        match (input, output) {
            (None, None) => None,
            (input, output) => Some(Self {
                input,
                output,
                frames_count,
            }),
        }
    }

    /// The larger of the input's and the output's channel counts.
    pub fn channel_pair_count(&self) -> usize {
        let inputs = self.input.map(|buffer| buffer.channel_count).unwrap_or(0);
        let outputs = self.output.map(|buffer| buffer.channel_count).unwrap_or(0);
        inputs.max(outputs) as usize
    }

    /// Samples per channel in this call.
    pub fn frames_count(&self) -> u32 {
        self.frames_count
    }

    /// The port's channels in the sample type both sides share (64-bit when both offer
    /// it).
    ///
    /// # Errors
    ///
    /// [`AudioBufferError::MismatchedSampleType`] when the two sides share no sample
    /// type, and [`AudioBufferError::InvalidChannelBuffer`] when a side with channels
    /// has no pointer array of that type.
    #[inline]
    pub fn channels(&mut self) -> Result<AudioPortChannels<'_>, AudioBufferError> {
        let frames_count = self.frames_count;
        match common_sample_type(self.input, self.output)? {
            AudioSampleFormat::F32 => Ok(AudioPortChannels::F32(AudioPairedChannels {
                input_data: channel_array(self.input, |buffer| buffer.data32)?,
                output_data: channel_array(self.output, |buffer| buffer.data32)?,
                frames_count,
            })),
            AudioSampleFormat::F64 => Ok(AudioPortChannels::F64(AudioPairedChannels {
                input_data: channel_array(self.input, |buffer| buffer.data64)?,
                output_data: channel_array(self.output, |buffer| buffer.data64)?,
                frames_count,
            })),
        }
    }
}

/// A port's channels, by sample type.
#[derive(Debug)]
pub enum AudioPortChannels<'a> {
    /// Both sides in 32-bit samples.
    F32(AudioPairedChannels<'a, f32>),
    /// Both sides in 64-bit samples: chosen when both offer them.
    F64(AudioPairedChannels<'a, f64>),
}

/// A port's input and output channels, paired by index.
///
/// Both pointer arrays are shared slices: they may be one array, and nothing writes
/// them. The `&mut self` on the accessors is what keeps two views of one channel's
/// samples from existing together.
pub struct AudioPairedChannels<'a, T> {
    input_data: &'a [*mut T],
    output_data: &'a [*mut T],
    frames_count: u32,
}

impl<T> std::fmt::Debug for AudioPairedChannels<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Counts, not the host's pointers.
        f.debug_struct("AudioPairedChannels")
            .field("input_channels", &self.input_data.len())
            .field("output_channels", &self.output_data.len())
            .field("frames_count", &self.frames_count)
            .finish()
    }
}

impl<'a, T> AudioPairedChannels<'a, T> {
    /// How many input channels the port has; 0 when it has no input side.
    pub fn input_channel_count(&self) -> usize {
        self.input_data.len()
    }

    /// How many output channels the port has; 0 when it has no output side.
    pub fn output_channel_count(&self) -> usize {
        self.output_data.len()
    }

    /// The larger of the two channel counts: channel `n`'s input and output form pair
    /// `n`, and either side may be missing.
    pub fn channel_pair_count(&self) -> usize {
        self.input_channel_count().max(self.output_channel_count())
    }

    /// Samples per channel in this call.
    pub fn frames_count(&self) -> u32 {
        self.frames_count
    }

    /// Channel `index`'s input and output, or `None` when neither exists.
    pub fn channel_pair(&mut self, index: usize) -> Option<AudioChannelPair<'_, T>> {
        let input = self.input_data.get(index).copied();
        let output = self.output_data.get(index).copied();
        // SAFETY: the pointers come from this call's validated buffers, and `&mut self`
        // keeps a second pair for the same channel from existing meanwhile.
        unsafe { AudioChannelPair::from_raw(input, output, self.frames_count as usize) }
    }

    /// Every channel pair, in order.
    pub fn iter_mut(&mut self) -> AudioPairedChannelsIter<'_, T> {
        AudioPairedChannelsIter {
            input_iter: self.input_data.iter(),
            output_iter: self.output_data.iter(),
            frames_count: self.frames_count,
        }
    }
}

impl<'a, T> IntoIterator for AudioPairedChannels<'a, T> {
    type Item = AudioChannelPair<'a, T>;
    type IntoIter = AudioPairedChannelsIter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        AudioPairedChannelsIter {
            input_iter: self.input_data.iter(),
            output_iter: self.output_data.iter(),
            frames_count: self.frames_count,
        }
    }
}

/// Iterator over a port's channel pairs.
pub struct AudioPairedChannelsIter<'a, T> {
    input_iter: Iter<'a, *mut T>,
    output_iter: Iter<'a, *mut T>,
    frames_count: u32,
}

impl<T> std::fmt::Debug for AudioPairedChannelsIter<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioPairedChannelsIter")
            .field("remaining", &self.len())
            .field("frames_count", &self.frames_count)
            .finish()
    }
}

impl<'a, T> Iterator for AudioPairedChannelsIter<'a, T> {
    type Item = AudioChannelPair<'a, T>;

    fn next(&mut self) -> Option<Self::Item> {
        let input = self.input_iter.next().copied();
        let output = self.output_iter.next().copied();
        // SAFETY: the pointers come from this call's validated buffers, and the iterator
        // yields each channel once while it borrows the port's channels exclusively.
        unsafe { AudioChannelPair::from_raw(input, output, self.frames_count as usize) }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len(), Some(self.len()))
    }
}

impl<T> ExactSizeIterator for AudioPairedChannelsIter<'_, T> {
    fn len(&self) -> usize {
        self.input_iter.len().max(self.output_iter.len())
    }
}

/// One channel's samples for a call.
pub enum AudioChannelPair<'a, T> {
    /// The output has no such channel.
    InputOnly(&'a [T]),
    /// The input has no such channel.
    OutputOnly(&'a mut [T]),
    /// Separate input and output memory.
    InputOutput(&'a [T], &'a mut [T]),
    /// The host processes in place: one buffer is both the input and the output.
    InPlace(&'a mut [T]),
}

impl<T> std::fmt::Debug for AudioChannelPair<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Which kind of pair and how long, not a block of samples.
        let (kind, frames) = match self {
            Self::InputOnly(input) => ("InputOnly", input.len()),
            Self::OutputOnly(output) => ("OutputOnly", output.len()),
            Self::InputOutput(_, output) => ("InputOutput", output.len()),
            Self::InPlace(buffer) => ("InPlace", buffer.len()),
        };
        f.debug_struct(kind).field("frames", &frames).finish()
    }
}

impl<'a, T> AudioChannelPair<'a, T> {
    /// # Safety
    ///
    /// Each pointer is valid for `len` samples for `'a`; the two are the same address or
    /// don't overlap (what `validate_buffers` checked); and nothing else reads or writes
    /// the output's samples, or writes the input's, for `'a`.
    unsafe fn from_raw(input: Option<*mut T>, output: Option<*mut T>, len: usize) -> Option<Self> {
        // SAFETY: the caller's contract, for every arm. An in-place pair becomes one
        // `&mut`, never a `&` and a `&mut` over the same samples.
        unsafe {
            match (input, output) {
                (None, None) => None,
                (Some(input), None) => Some(Self::InputOnly(slice_from_external_parts(
                    input.cast_const(),
                    len,
                ))),
                (None, Some(output)) => {
                    Some(Self::OutputOnly(slice_from_external_parts_mut(output, len)))
                }
                (Some(input), Some(output)) if input == output => {
                    Some(Self::InPlace(slice_from_external_parts_mut(output, len)))
                }
                (Some(input), Some(output)) => Some(Self::InputOutput(
                    slice_from_external_parts(input.cast_const(), len),
                    slice_from_external_parts_mut(output, len),
                )),
            }
        }
    }

    /// The input samples (an in-place buffer's current contents).
    pub fn input(&self) -> Option<&[T]> {
        match self {
            Self::InputOnly(input) | Self::InputOutput(input, _) => Some(input),
            Self::OutputOnly(_) => None,
            Self::InPlace(buffer) => Some(buffer),
        }
    }

    /// The output samples (an in-place buffer itself).
    pub fn output_mut(&mut self) -> Option<&mut [T]> {
        match self {
            Self::OutputOnly(output) | Self::InputOutput(_, output) | Self::InPlace(output) => {
                Some(output)
            }
            Self::InputOnly(_) => None,
        }
    }

    /// Writes `f(input)` to the output; an output without an input is silenced.
    pub fn map_samples(&mut self, mut f: impl FnMut(T) -> T)
    where
        T: Copy + Default,
    {
        match self {
            Self::InputOnly(_) => {}
            Self::OutputOnly(output) => output.fill(T::default()),
            Self::InputOutput(input, output) => {
                let copy_len = input.len().min(output.len());
                for index in 0..copy_len {
                    output[index] = f(input[index]);
                }
                output[copy_len..].fill(T::default());
            }
            Self::InPlace(buffer) => {
                for sample in buffer.iter_mut() {
                    *sample = f(*sample);
                }
            }
        }
    }

    /// As [`map_samples`](Self::map_samples) for `len` samples from `start` (clamped to
    /// the buffers).
    pub fn map_samples_range(&mut self, start: usize, len: usize, mut f: impl FnMut(T) -> T)
    where
        T: Copy + Default,
    {
        let end = start.saturating_add(len);
        match self {
            Self::InputOnly(_) => {}
            Self::OutputOnly(output) => {
                let start = start.min(output.len());
                let end = end.min(output.len());
                output[start..end].fill(T::default());
            }
            Self::InputOutput(input, output) => {
                let start = start.min(input.len()).min(output.len());
                let end = end.min(input.len()).min(output.len());
                for index in start..end {
                    output[index] = f(input[index]);
                }
            }
            Self::InPlace(buffer) => {
                let start = start.min(buffer.len());
                let end = end.min(buffer.len());
                for sample in &mut buffer[start..end] {
                    *sample = f(*sample);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioSampleFormat {
    F32,
    F64,
}

fn common_sample_type(
    input: Option<&AudioPortBuffer>,
    output: Option<&AudioPortBuffer>,
) -> Result<AudioSampleFormat, AudioBufferError> {
    let input = input.map(sample_mask).transpose()?;
    let output = output.map(sample_mask).transpose()?;
    let common = match (input, output) {
        (Some(input), Some(output)) => input & output,
        (Some(input), None) => input,
        (None, Some(output)) => output,
        (None, None) => 0,
    };

    if common & SAMPLE_F64 != 0 {
        Ok(AudioSampleFormat::F64)
    } else if common & SAMPLE_F32 != 0 {
        Ok(AudioSampleFormat::F32)
    } else {
        Err(AudioBufferError::MismatchedSampleType)
    }
}

const SAMPLE_F32: u8 = 0b01;
const SAMPLE_F64: u8 = 0b10;

fn sample_mask(buffer: &AudioPortBuffer) -> Result<u8, AudioBufferError> {
    let mut mask = 0;
    if !buffer.data32.is_null() {
        mask |= SAMPLE_F32;
    }
    if !buffer.data64.is_null() {
        mask |= SAMPLE_F64;
    }
    if mask == 0 && buffer.channel_count > 0 {
        Err(AudioBufferError::InvalidChannelBuffer)
    } else if mask == 0 {
        Ok(SAMPLE_F32 | SAMPLE_F64)
    } else {
        Ok(mask)
    }
}

/// One side's channel pointers of one sample type, empty for a missing side.
fn channel_array<T>(
    buffer: Option<&AudioPortBuffer>,
    data: impl Fn(&AudioPortBuffer) -> *mut *mut T,
) -> Result<&[*mut T], AudioBufferError> {
    let Some(buffer) = buffer else {
        return Ok(&[]);
    };
    let pointers = data(buffer);
    if pointers.is_null() && buffer.channel_count > 0 {
        return Err(AudioBufferError::InvalidChannelBuffer);
    }
    // SAFETY: a non-null channel array holds `channel_count` pointers that nothing
    // writes (the contract of `from_raw_buffers`); a null one was refused above unless
    // the port has no channels. Shared for inputs and outputs alike, so one array
    // serving both is two `&` to the same memory.
    Ok(unsafe { slice_from_external_parts(pointers.cast_const(), buffer.channel_count as usize) })
}

fn validate_buffers(
    inputs: &[AudioPortBuffer],
    outputs: &[AudioPortBuffer],
    frames_count: u32,
) -> Result<(), AudioBufferError> {
    for buffer in inputs {
        sample_mask(buffer)?;
    }
    for buffer in outputs {
        sample_mask(buffer)?;
    }
    if frames_count == 0 {
        return Ok(());
    }
    // Every channel pointer non-null before any aliasing is judged
    // (`silence_refused_outputs` relies on that).
    for buffer in inputs {
        validate_buffer_channels(buffer)?;
    }
    for buffer in outputs {
        validate_buffer_channels(buffer)?;
    }
    let frames = frames_count as usize;
    check_aliasing(inputs, outputs, frames, |buffer| buffer.data32)?;
    check_aliasing(inputs, outputs, frames, |buffer| buffer.data64)
}

/// One sample type's channel pointer array of `buffer`, empty without one. Only after
/// [`validate_buffer_channels`] accepted the buffer.
#[inline]
fn channel_pointers<T>(
    buffer: &AudioPortBuffer,
    data: impl Fn(&AudioPortBuffer) -> *mut *mut T,
) -> &[*mut T] {
    let pointers = data(buffer);
    if pointers.is_null() {
        &[]
    } else {
        // SAFETY: a non-null channel array holds `channel_count` pointers (the caller's
        // contract on `from_raw_buffers`).
        unsafe { slice_from_external_parts(pointers.cast_const(), buffer.channel_count as usize) }
    }
}

/// Whether two channels of `frames` samples share any memory.
#[inline]
fn overlaps<T>(a: *mut T, b: *mut T, frames: usize) -> bool {
    let bytes = frames * std::mem::size_of::<T>();
    let (a, b) = (a as usize, b as usize);
    a.abs_diff(b) < bytes
}

/// No two output channels share memory, and no input channel shares memory with an
/// output unless it is exactly that output's in-place partner (same port, same channel,
/// same address). Ranges are compared, not just addresses: a channel that starts inside
/// another is refused too. In-place pairs are handled by the channel pairs; any other
/// overlap would hand safe code a `&[T]` and a `&mut [T]` over the same samples, so the
/// block is refused instead: the backend zeroes the outputs through the raw pointers and
/// reports an error to the host.
fn check_aliasing<T>(
    inputs: &[AudioPortBuffer],
    outputs: &[AudioPortBuffer],
    frames: usize,
    data: impl Fn(&AudioPortBuffer) -> *mut *mut T + Copy,
) -> Result<(), AudioBufferError> {
    let shares = |channels: &[*mut T], pointer: *mut T| {
        channels
            .iter()
            .any(|&other| overlaps(other, pointer, frames))
    };
    for (port, buffer) in outputs.iter().enumerate() {
        let channels = channel_pointers(buffer, data);
        for (channel, &pointer) in channels.iter().enumerate() {
            if shares(&channels[channel + 1..], pointer) {
                return Err(AudioBufferError::AliasedOutputBuffer);
            }
        }
        for later in &outputs[port + 1..] {
            let later = channel_pointers(later, data);
            if channels.iter().any(|&pointer| shares(later, pointer)) {
                return Err(AudioBufferError::AliasedOutputBuffer);
            }
        }
    }
    for (input_port, buffer) in inputs.iter().enumerate() {
        let channels = channel_pointers(buffer, data);
        if channels.is_empty() {
            continue;
        }
        for (output_port, output) in outputs.iter().enumerate() {
            let others = channel_pointers(output, data);
            for (input_channel, &pointer) in channels.iter().enumerate() {
                for (output_channel, &other) in others.iter().enumerate() {
                    let in_place = other == pointer
                        && output_port == input_port
                        && output_channel == input_channel;
                    if !in_place && overlaps(other, pointer, frames) {
                        return Err(AudioBufferError::AliasedInputBuffer);
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_buffer_channels(buffer: &AudioPortBuffer) -> Result<(), AudioBufferError> {
    if !buffer.data32.is_null() {
        validate_channel_pointer_array(buffer.data32.cast_const(), buffer.channel_count)?;
    }
    if !buffer.data64.is_null() {
        validate_channel_pointer_array(buffer.data64.cast_const(), buffer.channel_count)?;
    }
    Ok(())
}

fn validate_channel_pointer_array<T>(
    data: *const *mut T,
    channel_count: u32,
) -> Result<(), AudioBufferError> {
    // SAFETY: a non-null channel array holds `channel_count` pointers (the contract of
    // `from_raw_buffers`).
    let pointers = unsafe { slice_from_external_parts(data, channel_count as usize) };
    if pointers.iter().any(|pointer| pointer.is_null()) {
        return Err(AudioBufferError::InvalidChannelBuffer);
    }
    Ok(())
}

/// `std::slice::from_raw_parts` that accepts any pointer (null included) for an empty
/// slice, as hosts pass for ports without channels and blocks without frames.
///
/// # Safety
///
/// When `len > 0`: `data` is valid for reads of `len` values for `'a`, and nothing writes
/// them meanwhile.
unsafe fn slice_from_external_parts<'a, T>(data: *const T, len: usize) -> &'a [T] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: the caller's contract.
        unsafe { std::slice::from_raw_parts(data, len) }
    }
}

/// As [`slice_from_external_parts`], mutable.
///
/// # Safety
///
/// When `len > 0`: `data` is valid for reads and writes of `len` values for `'a`, and
/// nothing else reads or writes them meanwhile.
unsafe fn slice_from_external_parts_mut<'a, T>(data: *mut T, len: usize) -> &'a mut [T] {
    if len == 0 {
        &mut []
    } else {
        // SAFETY: the caller's contract.
        unsafe { std::slice::from_raw_parts_mut(data, len) }
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::{
        AudioBufferError, AudioChannelPair, AudioPortBuffer, AudioPortChannels, AudioProcessBuffer,
    };

    fn buffer32(channels: &mut [*mut f32]) -> AudioPortBuffer {
        AudioPortBuffer {
            data32: channels.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: channels.len() as u32,
            latency: 0,
            constant_mask: 0,
        }
    }

    #[test]
    fn separate_buffers_support_more_than_two_channels() {
        let mut input_l = [1.0_f32, 2.0];
        let mut input_r = [3.0_f32, 4.0];
        let mut input_c = [5.0_f32, 6.0];
        let mut input_channels = [
            input_l.as_mut_ptr(),
            input_r.as_mut_ptr(),
            input_c.as_mut_ptr(),
        ];
        let inputs = [buffer32(&mut input_channels)];

        let mut output_l = [0.0_f32; 2];
        let mut output_r = [0.0_f32; 2];
        let mut output_c = [0.0_f32; 2];
        let mut output_channels = [
            output_l.as_mut_ptr(),
            output_r.as_mut_ptr(),
            output_c.as_mut_ptr(),
        ];
        let mut outputs = [buffer32(&mut output_channels)];

        {
            let mut audio =
                unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) }.unwrap();
            assert_eq!(audio.port_pair_count(), 1);
            let mut port = audio.port_pair(0).unwrap();
            let AudioPortChannels::F32(channels) = port.channels().unwrap() else {
                panic!("expected f32 channels");
            };
            assert_eq!(channels.channel_pair_count(), 3);

            for mut channel in channels {
                assert!(matches!(channel, AudioChannelPair::InputOutput(_, _)));
                channel.map_samples(|sample| sample * 2.0);
            }
        }

        assert_eq!(output_l, [2.0, 4.0]);
        assert_eq!(output_r, [6.0, 8.0]);
        assert_eq!(output_c, [10.0, 12.0]);
    }

    #[test]
    fn in_place_alias_is_exposed_without_separate_input_slice() {
        let mut left = [1.0_f32, 2.0];
        let mut right = [3.0_f32, 4.0];
        let mut input_channels = [left.as_mut_ptr(), right.as_mut_ptr()];
        let inputs = [buffer32(&mut input_channels)];
        let mut output_channels = [left.as_mut_ptr(), right.as_mut_ptr()];
        let mut outputs = [buffer32(&mut output_channels)];

        {
            let mut audio =
                unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) }.unwrap();
            let mut port = audio.port_pair(0).unwrap();
            let AudioPortChannels::F32(channels) = port.channels().unwrap() else {
                panic!("expected f32 channels");
            };

            for mut channel in channels {
                assert!(matches!(channel, AudioChannelPair::InPlace(_)));
                channel.map_samples(|sample| sample * 3.0);
            }
        }

        assert_eq!(left, [3.0, 6.0]);
        assert_eq!(right, [9.0, 12.0]);
    }

    // A host that processes in place may hand over one channel-pointer array as both the
    // input's and the output's. CI's Miri job runs this.
    #[test]
    fn one_pointer_array_may_serve_as_both_input_and_output() {
        let mut left = [1.0_f32, 2.0];
        let mut right = [3.0_f32, 4.0];
        let mut shared_channels = [left.as_mut_ptr(), right.as_mut_ptr()];
        // One borrow of the array, copied into both ports, as a host's one pointer would be.
        let port = buffer32(&mut shared_channels);
        let inputs = [port];
        let mut outputs = [port];

        {
            let mut audio =
                unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) }.unwrap();
            let mut port = audio.port_pair(0).unwrap();
            let AudioPortChannels::F32(mut channels) = port.channels().unwrap() else {
                panic!("expected f32 channels");
            };
            assert_eq!(channels.channel_pair_count(), 2);
            for mut channel in channels.iter_mut() {
                assert!(matches!(channel, AudioChannelPair::InPlace(_)));
                channel.map_samples(|sample| sample + 1.0);
            }
            let mut first = channels.channel_pair(0).unwrap();
            first.map_samples(|sample| sample * 2.0);
        }

        assert_eq!(left, [4.0, 6.0]);
        assert_eq!(right, [4.0, 5.0]);
    }

    #[test]
    fn output_only_channels_are_silenced_by_map_samples() {
        let inputs = [];
        let mut output = [1.0_f32, 2.0, 3.0];
        let mut output_channels = [output.as_mut_ptr()];
        let mut outputs = [buffer32(&mut output_channels)];

        {
            let mut audio =
                unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 3) }.unwrap();
            let mut port = audio.port_pair(0).unwrap();
            let AudioPortChannels::F32(mut channels) = port.channels().unwrap() else {
                panic!("expected f32 channels");
            };
            let mut channel = channels.channel_pair(0).unwrap();
            assert!(matches!(channel, AudioChannelPair::OutputOnly(_)));
            channel.map_samples(|sample| sample * 10.0);
        }

        assert_eq!(output, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn an_input_aliasing_a_different_output_channel_is_rejected() {
        let mut shared = [0.5_f32; 2];
        let mut other = [0.0_f32; 2];
        // Input channel 0 is the same memory as output channel 1.
        let mut input_channels = [shared.as_mut_ptr(), other.as_mut_ptr()];
        let mut output_channels = [other.as_mut_ptr().wrapping_add(0), shared.as_mut_ptr()];
        // Output 0 must differ from input 1 too for this to isolate the cross case.
        let mut separate = [0.0_f32; 2];
        output_channels[0] = separate.as_mut_ptr();
        let inputs = [buffer32(&mut input_channels)];
        let mut outputs = [buffer32(&mut output_channels)];
        let result = unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) };
        assert_eq!(result.err(), Some(AudioBufferError::AliasedInputBuffer));

        // In place (input c is output c) is fine.
        let mut a = [0.5_f32; 2];
        let mut b = [0.5_f32; 2];
        let mut in_place_inputs = [a.as_mut_ptr(), b.as_mut_ptr()];
        let mut in_place_outputs = [a.as_mut_ptr(), b.as_mut_ptr()];
        let inputs = [buffer32(&mut in_place_inputs)];
        let mut outputs = [buffer32(&mut in_place_outputs)];
        assert!(unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) }.is_ok());
    }

    #[test]
    fn channels_that_overlap_at_an_offset_are_rejected() {
        // One allocation, two "channels" of 4 frames that share its middle two samples.
        let mut memory = [0.0_f32; 6];
        let (first, second) = (memory.as_mut_ptr(), memory.as_mut_ptr().wrapping_add(2));
        let mut separate = [0.0_f32; 4];

        let mut output_channels = [first, second];
        let mut outputs = [buffer32(&mut output_channels)];
        let result = unsafe { AudioProcessBuffer::from_raw_buffers(&[], &mut outputs, 4) };
        assert_eq!(result.err(), Some(AudioBufferError::AliasedOutputBuffer));

        // An input that starts inside its own partner's output is not in place.
        let mut input_channels = [second];
        let mut output_channels = [first];
        let inputs = [buffer32(&mut input_channels)];
        let mut outputs = [buffer32(&mut output_channels)];
        let result = unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 4) };
        assert_eq!(result.err(), Some(AudioBufferError::AliasedInputBuffer));

        // Adjacent channels in one allocation don't overlap.
        let mut input_channels = [separate.as_mut_ptr()];
        let mut output_channels = [first, memory.as_mut_ptr().wrapping_add(3)];
        let inputs = [buffer32(&mut input_channels)];
        let mut outputs = [buffer32(&mut output_channels)];
        assert!(unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 3) }.is_ok());
    }

    #[test]
    fn duplicate_output_channel_pointer_is_rejected() {
        let inputs = [];
        let mut output = [0.0_f32; 2];
        let mut output_channels = [output.as_mut_ptr(), output.as_mut_ptr()];
        let mut outputs = [buffer32(&mut output_channels)];

        let result = unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) };
        assert_eq!(result.err(), Some(AudioBufferError::AliasedOutputBuffer));
    }

    #[test]
    fn aliasing_across_ports_is_rejected() {
        let mut a = [0.0_f32; 2];
        let mut b = [0.0_f32; 2];
        let mut c = [0.0_f32; 2];
        // Output port 1 repeats output port 0's second channel.
        let mut first = [a.as_mut_ptr(), b.as_mut_ptr()];
        let mut second = [c.as_mut_ptr(), b.as_mut_ptr()];
        let mut outputs = [buffer32(&mut first), buffer32(&mut second)];
        let result = unsafe { AudioProcessBuffer::from_raw_buffers(&[], &mut outputs, 2) };
        assert_eq!(result.err(), Some(AudioBufferError::AliasedOutputBuffer));

        // Input port 1, channel 0 is output port 0, channel 0: the same channel index,
        // but not its in-place partner.
        let mut d = [0.0_f32; 2];
        let mut outputs_0 = [a.as_mut_ptr()];
        let mut outputs_1 = [c.as_mut_ptr()];
        let mut inputs_0 = [d.as_mut_ptr()];
        let mut inputs_1 = [a.as_mut_ptr()];
        let inputs = [buffer32(&mut inputs_0), buffer32(&mut inputs_1)];
        let mut outputs = [buffer32(&mut outputs_0), buffer32(&mut outputs_1)];
        let result = unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) };
        assert_eq!(result.err(), Some(AudioBufferError::AliasedInputBuffer));

        // Each input in place with its own port's output is fine.
        let mut inputs_1 = [c.as_mut_ptr()];
        let mut inputs_0 = [a.as_mut_ptr()];
        let inputs = [buffer32(&mut inputs_0), buffer32(&mut inputs_1)];
        let mut outputs = [buffer32(&mut outputs_0), buffer32(&mut outputs_1)];
        assert!(unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) }.is_ok());
    }

    #[test]
    fn asymmetric_port_count_is_visible_as_port_pairs() {
        let mut input = [1.0_f32, 2.0];
        let mut input_channels = [input.as_mut_ptr()];
        let inputs = [buffer32(&mut input_channels)];

        let mut output_a = [0.0_f32; 2];
        let mut output_b = [0.0_f32; 2];
        let mut output_channels_a = [output_a.as_mut_ptr()];
        let mut output_channels_b = [output_b.as_mut_ptr()];
        let mut outputs = [
            buffer32(&mut output_channels_a),
            buffer32(&mut output_channels_b),
        ];

        let mut audio =
            unsafe { AudioProcessBuffer::from_raw_buffers(&inputs, &mut outputs, 2) }.unwrap();
        assert_eq!(audio.port_pair_count(), 2);

        let mut pairs = audio.port_pairs();
        let first = pairs.next().unwrap();
        assert_eq!(first.channel_pair_count(), 1);
        let second = pairs.next().unwrap();
        assert_eq!(second.channel_pair_count(), 1);
        assert!(pairs.next().is_none());
    }
}
