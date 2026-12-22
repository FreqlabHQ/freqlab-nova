//! Reading the host's ports into the engine's buffers and writing them back.

use nova_plugin_api::{AudioChannelPair, AudioPortChannels, AudioProcessBuffer};

use crate::engine::all_finite;
use crate::engine::buffers::lanes_finite;
use crate::sample::Sample;

/// Reads the main input once: into `main_in` as the host sent it and, in the same pass,
/// into `work` mapped onto the output layout (channel `n` from input `n`, every channel
/// from a mono input, silence where the input has fewer channels). Missing host channels
/// read as silence. `port` is the main port's channels, resolved once for the chunk.
pub(super) fn read_main_input<S: Sample>(
    port: Option<&mut AudioPortChannels<'_>>,
    main_in: &mut [Vec<S>],
    work: &mut [Vec<S>],
    offset: usize,
    frames: usize,
) {
    match port {
        Some(AudioPortChannels::F32(channels)) => read_channels(
            channels.iter_mut(),
            main_in,
            work,
            offset,
            frames,
            S::from_f32,
        ),
        Some(AudioPortChannels::F64(channels)) => read_channels(
            channels.iter_mut(),
            main_in,
            work,
            offset,
            frames,
            S::from_f64,
        ),
        None => read_channels(
            std::iter::empty::<AudioChannelPair<'_, f32>>(),
            main_in,
            work,
            offset,
            frames,
            S::from_f32,
        ),
    }
    match main_in.len() {
        1 => {
            if let Some((first, rest)) = work.split_first_mut() {
                for channel in rest {
                    channel[..frames].copy_from_slice(&first[..frames]);
                }
            }
        }
        inputs => {
            for channel in work.iter_mut().skip(inputs) {
                channel[..frames].fill(S::ZERO);
            }
        }
    }
}

fn read_channels<'a, T: Copy + 'a, S: Sample>(
    mut host: impl Iterator<Item = AudioChannelPair<'a, T>>,
    main_in: &mut [Vec<S>],
    work: &mut [Vec<S>],
    offset: usize,
    frames: usize,
    convert: impl Fn(T) -> S,
) {
    for (index, input) in main_in.iter_mut().enumerate() {
        let pair = host.next();
        let source = pair
            .as_ref()
            .and_then(AudioChannelPair::input)
            .and_then(|samples| samples.get(offset..offset + frames));
        let input = &mut input[..frames];
        match (source, work.get_mut(index)) {
            (Some(source), Some(work)) => {
                for ((input, work), &value) in input.iter_mut().zip(&mut work[..frames]).zip(source)
                {
                    let value = convert(value);
                    *input = value;
                    *work = value;
                }
            }
            (Some(source), None) => {
                for (input, &value) in input.iter_mut().zip(source) {
                    *input = convert(value);
                }
            }
            (None, work) => {
                input.fill(S::ZERO);
                if let Some(work) = work {
                    work[..frames].fill(S::ZERO);
                }
            }
        }
    }
}

/// Copies `frames` of extra input port `port` from `offset` into `bus` (silence where the
/// host gave fewer channels or no buffer).
pub(super) fn read_port<S: Sample>(
    audio: &mut AudioProcessBuffer<'_>,
    port: usize,
    bus: &mut [Vec<S>],
    offset: usize,
    frames: usize,
) {
    let mut pair = audio.port_pair(port);
    match pair.as_mut().and_then(|pair| pair.channels().ok()) {
        Some(AudioPortChannels::F32(mut channels)) => read_channels(
            channels.iter_mut(),
            bus,
            &mut [],
            offset,
            frames,
            S::from_f32,
        ),
        Some(AudioPortChannels::F64(mut channels)) => read_channels(
            channels.iter_mut(),
            bus,
            &mut [],
            offset,
            frames,
            S::from_f64,
        ),
        None => {
            for channel in bus.iter_mut() {
                channel[..frames].fill(S::ZERO);
            }
        }
    }
}

/// Writes `frames` of `buffers` to host output port `port` at `offset`; see
/// [`write_channels_to`].
pub(super) fn write_port<S: Sample>(
    audio: &mut AudioProcessBuffer<'_>,
    port: usize,
    buffers: &[Vec<S>],
    offset: usize,
    frames: usize,
) -> bool {
    let mut pair = audio.port_pair(port);
    let mut channels = pair.as_mut().and_then(|pair| pair.channels().ok());
    write_channels_to(channels.as_mut(), buffers, offset, frames)
}

/// Writes `frames` of `buffers` to a host port's channels at `offset` and returns
/// whether every sample of `buffers` was finite. The finite test rides along with the
/// copy (see [`all_finite`]), so a block is read once on its way out.
///
/// A host port with more channels than the bus: a mono bus is heard on both channels of
/// a stereo pair, and every other channel the bus has nothing for is silent (a stereo
/// bus on a 5.1 port leaves centre, LFE and the surrounds empty).
pub(super) fn write_channels_to<S: Sample>(
    port: Option<&mut AudioPortChannels<'_>>,
    buffers: &[Vec<S>],
    offset: usize,
    frames: usize,
) -> bool {
    let written = match port {
        Some(AudioPortChannels::F32(channels)) => {
            write_channels(channels.iter_mut(), buffers, offset, frames, S::to_f32)
        }
        Some(AudioPortChannels::F64(channels)) => {
            write_channels(channels.iter_mut(), buffers, offset, frames, S::to_f64)
        }
        None => Written {
            channels: 0,
            finite: true,
        },
    };
    // Buffers the host had no channel for weren't read on the way out.
    written.finite
        && buffers
            .get(written.channels..)
            .is_none_or(|rest| all_finite(rest, frames))
}

struct Written {
    /// How many of the buffers were copied (and tested).
    channels: usize,
    finite: bool,
}

fn write_channels<'a, T: Sample, S: Sample>(
    host: impl Iterator<Item = AudioChannelPair<'a, T>>,
    buffers: &[Vec<S>],
    offset: usize,
    frames: usize,
    convert: impl Fn(S) -> T + Copy,
) -> Written {
    let mut written = Written {
        channels: 0,
        finite: true,
    };
    for (index, mut pair) in host.enumerate() {
        let Some(output) = pair
            .output_mut()
            .and_then(|output| output.get_mut(offset..offset + frames))
        else {
            continue;
        };
        match buffers.get(index) {
            Some(source) => {
                written.finite &= copy_checked(output, &source[..frames], convert);
                written.channels = index + 1;
            }
            // The second channel of a mono bus: the same signal, already tested.
            None if buffers.len() == 1 && index == 1 => {
                copy_checked(output, &buffers[0][..frames], convert);
            }
            None => output.fill(convert(S::ZERO)),
        }
    }
    written
}

/// `output = convert(source)` sample by sample, returning whether every sample written was
/// finite (the same lane sums as [`all_finite`], so it still vectorizes). The test is of
/// the converted value: an `f64` too large for a 32-bit host would arrive there as an
/// infinity.
#[expect(
    clippy::eq_op,
    reason = "`x - x` is the finiteness test: 0 for a finite x, NaN otherwise"
)]
#[inline]
fn copy_checked<T: Sample, S: Sample>(
    output: &mut [T],
    source: &[S],
    convert: impl Fn(S) -> T,
) -> bool {
    let mut lanes = [T::ZERO; 8];
    let mut outputs = output.chunks_exact_mut(8);
    let mut sources = source.chunks_exact(8);
    for (output, source) in (&mut outputs).zip(&mut sources) {
        for ((lane, sample), &value) in lanes.iter_mut().zip(output).zip(source) {
            *sample = convert(value);
            *lane += *sample - *sample;
        }
    }
    for ((lane, sample), &value) in lanes
        .iter_mut()
        .zip(outputs.into_remainder())
        .zip(sources.remainder())
    {
        *sample = convert(value);
        *lane += *sample - *sample;
    }
    lanes_finite(lanes)
}
