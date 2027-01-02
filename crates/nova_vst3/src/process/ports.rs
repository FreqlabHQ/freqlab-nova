//! One bus direction's ports: the channel pointers the plugin reads and writes through,
//! bound each block to the host's buffers or to scratch memory.

use std::ops::Range;
use std::ptr;

use nova_plugin_api::{AudioPortBuffer, SampleFormat};
use vst3::Steinberg::Vst::AudioBusBuffers;

/// The channel pointers and scratch memory of one bus direction.
pub(super) struct Ports {
    is_input: bool,
    format: SampleFormat,
    channels: Vec<u32>,
    /// Zeroed (inputs) or discarded (outputs) memory for a bus the host switched off or
    /// didn't hand over, and for channels the host's bus lacks. Only the format's has any.
    scratch32: Vec<Vec<f32>>,
    scratch64: Vec<Vec<f64>>,
    pointers32: Vec<Vec<*mut f32>>,
    pointers64: Vec<Vec<*mut f64>>,
    /// Each port's channel array is its pointer vector of the format, set once: the
    /// vectors are never resized, so their storage stays where it is when the block moves.
    pub(super) buffers: Vec<AudioPortBuffer>,
    /// A host bus with another channel count was logged.
    mismatch_logged: bool,
}

impl Ports {
    pub(super) fn new(
        channels: Vec<u32>,
        max_block: usize,
        format: SampleFormat,
        is_input: bool,
    ) -> Self {
        fn scratch<T: Clone + Default>(channels: &[u32], max_block: usize) -> Vec<Vec<T>> {
            channels
                .iter()
                .flat_map(|&count| (0..count).map(|_| vec![T::default(); max_block]))
                .collect()
        }
        fn pointers<T>(channels: &[u32]) -> Vec<Vec<*mut T>> {
            channels
                .iter()
                .map(|&count| vec![ptr::null_mut(); count as usize])
                .collect()
        }
        let (scratch32, scratch64) = match format {
            SampleFormat::F32 => (scratch(&channels, max_block), Vec::new()),
            SampleFormat::F64 => (Vec::new(), scratch(&channels, max_block)),
        };
        let mut pointers32 = pointers::<f32>(&channels);
        let mut pointers64 = pointers::<f64>(&channels);
        let buffers = channels
            .iter()
            .enumerate()
            .map(|(port, &count)| AudioPortBuffer {
                data32: match format {
                    SampleFormat::F32 => pointers32[port].as_mut_ptr(),
                    SampleFormat::F64 => ptr::null_mut(),
                },
                data64: match format {
                    SampleFormat::F32 => ptr::null_mut(),
                    SampleFormat::F64 => pointers64[port].as_mut_ptr(),
                },
                channel_count: count,
                latency: 0,
                constant_mask: 0,
            })
            .collect();
        Self {
            is_input,
            format,
            channels,
            scratch32,
            scratch64,
            pointers32,
            pointers64,
            buffers,
            mismatch_logged: false,
        }
    }

    /// The host's bus for `port`, when the plugin's port can use it: active and handed
    /// over. Its channel count may differ from the port's
    /// (`quirks::channels_in_common`).
    ///
    /// # Safety
    ///
    /// `host` must be the host's bus array of `host_count` entries (or null).
    unsafe fn host_bus<'a>(
        &self,
        host: *const AudioBusBuffers,
        host_count: usize,
        active: &[bool],
        port: usize,
    ) -> Option<&'a AudioBusBuffers> {
        (port < self.channels.len()
            && !host.is_null()
            && port < host_count
            && active.get(port).copied().unwrap_or(true))
        // SAFETY: `port < host_count` entries of the host's array.
        .then(|| unsafe { &*host.add(port) })
    }

    /// Points every port at the host's bus from `offset` when it matches, else at
    /// scratch, and states which input channels are silent (the host's silence flags; a
    /// zeroed scratch channel is silent too). Answers whether any channel points
    /// elsewhere than it did.
    ///
    /// # Safety
    ///
    /// `host` must be the host's bus array of `host_count` entries (or null), valid for
    /// the call, with `offset + frames` samples per channel, in the sample size the ports
    /// were made for.
    pub(super) unsafe fn bind(
        &mut self,
        host: *const AudioBusBuffers,
        host_count: usize,
        active: &[bool],
        offset: usize,
        frames: usize,
    ) -> bool {
        let mut moved = false;
        let mut scratch_at = 0;
        for port in 0..self.channels.len() {
            let count = self.channels[port] as usize;
            // SAFETY: guaranteed by the caller.
            let host_bus = unsafe { self.host_bus(host, host_count, active, port) };
            let host_channels = host_bus.map_or(0, |bus| bus.numChannels.max(0) as usize);
            if host_bus.is_some() && host_channels != count && !self.mismatch_logged {
                self.mismatch_logged = true;
                nova_log::rtwarn!(
                    "vst3: the host's {} bus {port} has {host_channels} channels, the port \
                     {count}; the ones in common are used",
                    if self.is_input { "input" } else { "output" }
                );
            }
            let mapped = crate::quirks::channels_in_common(host_channels, count);
            let all_channels = super::all_channels(count);
            // SAFETY: the union holds the channel array of the sample size the ports were
            // made for (the caller's contract), with the bus's `host_channels` pointers
            // (at least `mapped`), each to `offset + frames` samples; the scratch range is
            // this port's channels.
            let scratch_channels = unsafe {
                match self.format {
                    SampleFormat::F32 => bind_channels(
                        &mut self.pointers32[port],
                        &mut self.scratch32[scratch_at..scratch_at + count],
                        host_channel_array(
                            host_bus.map(|bus| bus.__field0.channelBuffers32),
                            mapped,
                        ),
                        offset..offset + frames,
                        self.is_input,
                        &mut moved,
                    ),
                    SampleFormat::F64 => bind_channels(
                        &mut self.pointers64[port],
                        &mut self.scratch64[scratch_at..scratch_at + count],
                        host_channel_array(
                            host_bus.map(|bus| bus.__field0.channelBuffers64),
                            mapped,
                        ),
                        offset..offset + frames,
                        self.is_input,
                        &mut moved,
                    ),
                }
            };
            // Silent input channels: the ones the host flags, and zeroed scratch. The
            // plugin's outputs start with no claim.
            self.buffers[port].constant_mask = if self.is_input {
                (host_bus.map_or(0, |bus| bus.silenceFlags) | scratch_channels) & all_channels
            } else {
                0
            };
            scratch_at += count;
        }
        moved
    }

    /// Copies each input channel that shares memory with an output channel other than its
    /// in-place partner (same port, same channel, same address) into its scratch, and points
    /// it there. A host that renders in one buffer does this when it skips a bus it switched
    /// off: the channels of the busses after it land on other busses' memory. VST3 allows it;
    /// the plugin API takes only in-place partners. Answers whether a channel moved.
    ///
    /// # Safety
    ///
    /// After a [`bind`](Self::bind) of these inputs and of `outputs` for `frames` frames,
    /// within the same call.
    pub(super) unsafe fn copy_aliased_inputs(&mut self, outputs: &Ports, frames: usize) -> bool {
        // SAFETY: the caller's contract.
        unsafe {
            match self.format {
                SampleFormat::F32 => copy_aliased(
                    &mut self.pointers32,
                    &mut self.scratch32,
                    &outputs.pointers32,
                    frames,
                ),
                SampleFormat::F64 => copy_aliased(
                    &mut self.pointers64,
                    &mut self.scratch64,
                    &outputs.pointers64,
                    frames,
                ),
            }
        }
    }

    /// Zeros `frames` samples of every channel, through the pointers alone: for a block
    /// whose buffers were refused, which may be because channels share memory.
    ///
    /// # Safety
    ///
    /// After a [`bind`](Self::bind) of these ports for at least `frames` frames, within
    /// the same call.
    pub(super) unsafe fn silence(&self, frames: usize) {
        // SAFETY: `bind` pointed every channel of the ports' format at the host's samples
        // or the port's scratch, each valid for `frames` (the caller's contract).
        unsafe {
            match self.format {
                SampleFormat::F32 => {
                    for &channel in self.pointers32.iter().flatten() {
                        ptr::write_bytes(channel, 0, frames);
                    }
                }
                SampleFormat::F64 => {
                    for &channel in self.pointers64.iter().flatten() {
                        ptr::write_bytes(channel, 0, frames);
                    }
                }
            }
        }
    }

    /// Finishes each host output bus for `frames` frames from `offset`: clears the
    /// channels the plugin's port lacks (`quirks::channels_in_common`), and sets the
    /// silence flags to the channels left all zero, on the first chunk of a block, or kept
    /// only where every chunk is silent. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// As [`bind`](Self::bind), after a bind of these ports.
    pub(super) unsafe fn finish_host_outputs(
        &self,
        host: *mut AudioBusBuffers,
        host_count: usize,
        active: &[bool],
        offset: usize,
        frames: usize,
        first: bool,
    ) {
        for port in 0..self.channels.len() {
            // SAFETY: guaranteed by the caller.
            let Some(bus) = (unsafe { self.host_bus(host, host_count, active, port) }) else {
                continue;
            };
            let buffer = &self.buffers[port];
            let host_channels = bus.numChannels.max(0) as usize;
            let mapped =
                crate::quirks::channels_in_common(host_channels, self.channels[port] as usize);
            // SAFETY: the host's channels hold `offset + frames` samples of the ports'
            // format (the caller's contract); these are the ones the plugin has no
            // channel for, so nothing else writes them in this call.
            unsafe {
                match self.format {
                    SampleFormat::F32 => clear_channels(
                        bus.__field0.channelBuffers32,
                        mapped..host_channels,
                        offset,
                        frames,
                    ),
                    SampleFormat::F64 => clear_channels(
                        bus.__field0.channelBuffers64,
                        mapped..host_channels,
                        offset,
                        frames,
                    ),
                }
            }
            let mut silent = all_channels_from(mapped, host_channels);
            for channel in 0..mapped.min(64) {
                // SAFETY: the bound pointers hold `frames` samples of the host's channel.
                let quiet = unsafe {
                    if !buffer.data32.is_null() {
                        let data = *buffer.data32.add(channel);
                        std::slice::from_raw_parts(data, frames)
                            .iter()
                            .all(|&s| s == 0.0)
                    } else {
                        let data = *buffer.data64.add(channel);
                        std::slice::from_raw_parts(data, frames)
                            .iter()
                            .all(|&s| s == 0.0)
                    }
                };
                silent |= u64::from(quiet) << channel;
            }
            // SAFETY: `port < host_count` (checked by `host_bus`); the host's bus.
            let bus = unsafe { &mut *host.add(port) };
            bus.silenceFlags = if first {
                silent
            } else {
                bus.silenceFlags & silent
            };
        }
    }
}

/// Zeros `frames` samples from `offset` of each of the host's `channels` in `range`.
///
/// # Safety
///
/// `channels` must be null or the host's array holding every channel in `range`, each
/// null or valid for `offset + frames` samples.
unsafe fn clear_channels<T>(
    channels: *mut *mut T,
    range: Range<usize>,
    offset: usize,
    frames: usize,
) {
    if channels.is_null() {
        return;
    }
    for channel in range {
        // SAFETY: the caller's contract.
        unsafe {
            let data = *channels.add(channel);
            if !data.is_null() {
                ptr::write_bytes(data.add(offset), 0, frames);
            }
        }
    }
}

/// A silence mask with a bit for each channel from `from` to `to` (VST3 masks hold 64).
fn all_channels_from(from: usize, to: usize) -> u64 {
    super::all_channels(to) & !super::all_channels(from)
}

/// [`Ports::copy_aliased_inputs`] for one sample type: `inputs` and `scratch` are the input
/// ports' pointers and scratch (one scratch channel per input channel, in port order),
/// `outputs` the output ports' pointers.
///
/// # Safety
///
/// Every pointer is bound to `frames` readable samples, which no other thread writes.
unsafe fn copy_aliased<T: Copy>(
    inputs: &mut [Vec<*mut T>],
    scratch: &mut [Vec<T>],
    outputs: &[Vec<*mut T>],
    frames: usize,
) -> bool {
    let bytes = frames * size_of::<T>();
    let overlaps = |a: *mut T, b: *mut T| {
        let (a, b) = (a as usize, b as usize);
        a < b + bytes && b < a + bytes
    };
    let mut moved = false;
    let mut scratch_at = 0;
    for (port, channels) in inputs.iter_mut().enumerate() {
        for (channel, pointer) in channels.iter_mut().enumerate() {
            let own = &mut scratch[scratch_at + channel];
            if frames == 0 || *pointer == own.as_mut_ptr() {
                continue;
            }
            let aliased = outputs.iter().enumerate().any(|(out_port, out_channels)| {
                out_channels.iter().enumerate().any(|(out_channel, &out)| {
                    let partner = out_port == port && out_channel == channel && out == *pointer;
                    !partner && overlaps(*pointer, out)
                })
            });
            if aliased {
                // SAFETY: the pointer holds `frames` samples (the caller's contract) and the
                // scratch channel at least as many (`Ports::new` sizes it for the largest
                // block); they don't overlap, the scratch being this port's own memory.
                unsafe { ptr::copy_nonoverlapping(*pointer, own.as_mut_ptr(), frames) };
                *pointer = own.as_mut_ptr();
                moved = true;
            }
        }
        scratch_at += channels.len();
    }
    moved
}

/// The first `count` of a host bus's channel pointers; none for a bus the host didn't hand
/// over or whose array is null.
///
/// # Safety
///
/// `array` must be `None`, null, or the host's array of at least `count` pointers, live
/// for the call.
unsafe fn host_channel_array<'a, T>(array: Option<*mut *mut T>, count: usize) -> &'a [*mut T] {
    match array {
        // SAFETY: the caller's contract.
        Some(array) if !array.is_null() => unsafe { std::slice::from_raw_parts(array, count) },
        _ => &[],
    }
}

/// Points one port's channels at the host's `samples` range, where the host has the
/// channel, or at the port's scratch (zeroed first for an input), raising `moved` when a
/// channel points elsewhere than it did. Answers the channels that are on scratch, as a
/// mask.
///
/// # Safety
///
/// Each of `host_channels` must be null or valid for `samples.end` samples.
unsafe fn bind_channels<T: Copy + Default>(
    pointers: &mut [*mut T],
    scratch: &mut [Vec<T>],
    host_channels: &[*mut T],
    samples: Range<usize>,
    is_input: bool,
    moved: &mut bool,
) -> u64 {
    let (offset, frames) = (samples.start, samples.len());
    let mut on_scratch = 0u64;
    for (channel, (pointer, scratch)) in pointers.iter_mut().zip(scratch).enumerate() {
        let from_host = host_channels
            .get(channel)
            .copied()
            .unwrap_or(ptr::null_mut());
        let data = if from_host.is_null() {
            on_scratch |= 1 << channel.min(63);
            if is_input {
                scratch[..frames].fill(T::default());
            }
            scratch.as_mut_ptr()
        } else {
            // SAFETY: the host's channel holds `offset + frames` samples.
            unsafe { from_host.add(offset) }
        };
        *moved |= *pointer != data;
        *pointer = data;
    }
    on_scratch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_input_on_another_busses_output_memory_is_copied_and_an_in_place_partner_is_not() {
        const FRAMES: usize = 8;
        let mut host = [[1.0_f32; FRAMES], [2.0; FRAMES]];
        let [main, shifted] = host.each_mut().map(|channel| channel.as_mut_ptr());
        // A host rendering in one buffer, the second input bus landing on the main output's
        // second channel.
        let mut inputs = vec![vec![main], vec![shifted]];
        let mut scratch = vec![vec![0.0_f32; FRAMES]; 2];
        let outputs = vec![vec![main, shifted]];

        // SAFETY: every pointer holds `FRAMES` samples of `host`.
        assert!(unsafe { copy_aliased(&mut inputs, &mut scratch, &outputs, FRAMES) });
        assert_eq!(inputs[0][0], main, "the main input stays in place");
        assert_eq!(
            inputs[1][0],
            scratch[1].as_mut_ptr(),
            "the shifted one moves"
        );
        assert_eq!(scratch[1], [2.0; FRAMES], "with the host's samples");

        // SAFETY: as above.
        let again = unsafe { copy_aliased(&mut inputs, &mut scratch, &outputs, FRAMES) };
        assert!(!again, "a channel already on scratch stays");
    }
}
