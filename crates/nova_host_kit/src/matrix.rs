//! Channel mapping between a hosting plugin's fixed buses and whatever the hosted plugin
//! has: a gain matrix, sensible up- and down-mixes by default, and a graph node that
//! applies it without allocating.
//!
//! A rack declares one generous layout to its DAW (stereo in and out, a sidechain, aux
//! outputs) and never changes it when the hosted plugin changes, since most hosts only read
//! a plugin's buses once. The matrices in front of and after the hosted plugin adapt the
//! two.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use nova_graph::{Node, NodeLayout, ProcessContext};
use nova_plugin_host::{PortLayout, PortShape};
use nova_speakers::speaker;
use serde::{Deserialize, Serialize};

/// The most channels a matrix maps on either side, summed over that side's buses (one bus
/// has at most 64, a CLAP or VST3 speaker mask's width). A node works only on the cells
/// that aren't 0, so a wide matrix that routes little costs little.
pub const MAX_MATRIX_CHANNELS: usize = 128;

const MINUS_3_DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Errors from building or applying a matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixError {
    /// A side with more than [`MAX_MATRIX_CHANNELS`] channels (the count).
    TooManyChannels(usize),
    /// A matrix or a cell that doesn't fit the shape.
    Shape {
        /// The `(inputs, outputs)` needed: the node's, or the matrix's.
        expected: (usize, usize),
        /// What was given: a matrix's `(inputs, outputs)`, the shape a cell out of range
        /// needs, or a saved matrix's `(gain count, 1)`.
        got: (usize, usize),
    },
    /// A gain that isn't finite.
    BadGain,
}

impl std::fmt::Display for MatrixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyChannels(count) => {
                write!(
                    f,
                    "{count} channels: a matrix maps at most {MAX_MATRIX_CHANNELS}"
                )
            }
            Self::Shape { expected, got } => write!(
                f,
                "a {}x{} matrix for a {}x{} mapping",
                got.0, got.1, expected.0, expected.1
            ),
            Self::BadGain => f.write_str("a matrix gain isn't a finite number"),
        }
    }
}

impl std::error::Error for MatrixError {}

/// Gains from `inputs` channels to `outputs` channels: output `o` is the sum over `i` of
/// input `i` times `gain(i, o)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelMatrix {
    inputs: usize,
    outputs: usize,
    /// Row per output, column per input.
    gains: Vec<f32>,
}

/// 5.1 or 7.1, in CLAP order: L R C LFE ...
fn is_surround_with_centre(channels: usize) -> bool {
    matches!(channels, 6 | 8)
}

impl ChannelMatrix {
    /// All gains 0: silence.
    ///
    /// # Errors
    ///
    /// [`MatrixError::TooManyChannels`] when either side has more than [`MAX_MATRIX_CHANNELS`].
    pub fn zeros(inputs: usize, outputs: usize) -> Result<Self, MatrixError> {
        for count in [inputs, outputs] {
            if count > MAX_MATRIX_CHANNELS {
                return Err(MatrixError::TooManyChannels(count));
            }
        }
        Ok(Self {
            inputs,
            outputs,
            gains: vec![0.0; inputs * outputs],
        })
    }

    /// Channel `n` to channel `n`, for the channels both sides have.
    ///
    /// # Errors
    ///
    /// [`MatrixError::TooManyChannels`] when either side has more than [`MAX_MATRIX_CHANNELS`].
    pub fn identity(inputs: usize, outputs: usize) -> Result<Self, MatrixError> {
        let mut matrix = Self::zeros(inputs, outputs)?;
        for channel in 0..inputs.min(outputs) {
            matrix.gains[channel * inputs + channel] = 1.0;
        }
        Ok(matrix)
    }

    /// The default mix from one bus to another, by channel count (channels in CLAP order:
    /// L R C LFE Ls Rs ... for 5.1 and 7.1):
    ///
    /// - the same count: straight through;
    /// - mono to more: the mono channel to left and right;
    /// - to mono: the average of left and right (5.1/7.1: with the centre and surrounds at
    ///   -3 dB, LFE dropped);
    /// - stereo to more: left and right to the first two channels;
    /// - 5.1/7.1 to stereo: ITU-R BS.775 (centre and surrounds at -3 dB, LFE dropped);
    /// - other wider buses to stereo: even channels left, odd right, scaled to keep level;
    /// - anything else: channel `n` to channel `n`.
    ///
    /// # Errors
    ///
    /// [`MatrixError::TooManyChannels`] when either side has more than [`MAX_MATRIX_CHANNELS`].
    pub fn adapt(inputs: usize, outputs: usize) -> Result<Self, MatrixError> {
        let mut matrix = Self::zeros(inputs, outputs)?;
        if inputs == 0 || outputs == 0 || inputs == outputs {
            return Self::identity(inputs, outputs);
        }
        match (inputs, outputs) {
            (1, _) => {
                matrix.set(0, 0, 1.0)?;
                matrix.set(0, 1, 1.0)?;
            }
            (_, 1) => {
                matrix.set(0, 0, 0.5)?;
                matrix.set(1, 0, 0.5)?;
                if is_surround_with_centre(inputs) {
                    for input in (2..inputs).filter(|&i| i != 3) {
                        matrix.set(input, 0, 0.5 * MINUS_3_DB)?;
                    }
                }
            }
            (2, _) => {
                matrix.set(0, 0, 1.0)?;
                matrix.set(1, 1, 1.0)?;
            }
            (_, 2) if is_surround_with_centre(inputs) => {
                matrix.set(0, 0, 1.0)?;
                matrix.set(1, 1, 1.0)?;
                matrix.set(2, 0, MINUS_3_DB)?;
                matrix.set(2, 1, MINUS_3_DB)?;
                for input in 4..inputs {
                    matrix.set(input, (input - 4) % 2, MINUS_3_DB)?;
                }
            }
            (_, 2) => {
                let scale = (2.0 / inputs as f32).sqrt();
                for input in 0..inputs {
                    matrix.set(input, input % 2, scale)?;
                }
            }
            _ => return Self::identity(inputs, outputs),
        }
        Ok(matrix)
    }

    /// The default mix from one bus to another by what their channels carry:
    ///
    /// - the same layout: straight through;
    /// - speakers to speakers (stereo and surround): each speaker both have one to one,
    ///   the rest silent, except that a fold to stereo is ITU-R BS.775's (the centre and
    ///   every other speaker at -3 dB to its side, both sides for a centre speaker, LFE
    ///   dropped) and a fold to mono averages left and right with the rest at -3 dB;
    /// - mono to speakers: to left and right, else to the centre, else to the first;
    /// - ambisonics to ambisonics: the components both orders have (ACN), the rest silent;
    /// - between ambisonics and anything else: only the omnidirectional component (W),
    ///   sent to every channel or taken from them all;
    /// - anything else (a bare channel count): as [`adapt`](Self::adapt) does by count.
    ///
    /// # Errors
    ///
    /// [`MatrixError::TooManyChannels`] when either side has more than [`MAX_MATRIX_CHANNELS`].
    pub fn adapt_shape(from: &PortShape, to: &PortShape) -> Result<Self, MatrixError> {
        let (inputs, outputs) = (from.channels as usize, to.channels as usize);
        let mut matrix = Self::zeros(inputs, outputs)?;
        if inputs == 0 || outputs == 0 {
            return Ok(matrix);
        }
        if from == to {
            return Self::identity(inputs, outputs);
        }
        let ambisonic = |shape: &PortShape| matches!(shape.layout, PortLayout::Ambisonic { .. });
        let mono = |shape: &PortShape| shape.channels == 1;
        match (ambisonic(from), ambisonic(to)) {
            (true, true) => return Self::identity(inputs, outputs),
            (true, false) => {
                for output in 0..outputs {
                    matrix.set(0, output, 1.0)?;
                }
                return Ok(matrix);
            }
            (false, true) => {
                let share = 1.0 / inputs as f32;
                for input in 0..inputs {
                    matrix.set(input, 0, share)?;
                }
                return Ok(matrix);
            }
            (false, false) => {}
        }
        if mono(from)
            && let Some(to_positions) = to.positions()
        {
            let find = |position| to_positions.iter().position(|&p| p == position);
            match (find(speaker::FRONT_LEFT), find(speaker::FRONT_RIGHT)) {
                (Some(left), Some(right)) => {
                    matrix.set(0, left, 1.0)?;
                    matrix.set(0, right, 1.0)?;
                }
                _ => matrix.set(0, find(speaker::FRONT_CENTER).unwrap_or(0), 1.0)?,
            }
            return Ok(matrix);
        }
        let Some(from_positions) = from.positions() else {
            return Self::adapt(inputs, outputs);
        };
        if mono(to) {
            for (input, &position) in from_positions.iter().enumerate() {
                let gain = if position == speaker::LOW_FREQUENCY {
                    0.0
                } else if position == speaker::FRONT_LEFT || position == speaker::FRONT_RIGHT {
                    0.5
                } else {
                    0.5 * MINUS_3_DB
                };
                matrix.set(input, 0, gain)?;
            }
            return Ok(matrix);
        }
        let Some(to_positions) = to.positions() else {
            return Self::adapt(inputs, outputs);
        };
        if to_positions == [speaker::FRONT_LEFT, speaker::FRONT_RIGHT] {
            for (input, &position) in from_positions.iter().enumerate() {
                let front = position == speaker::FRONT_LEFT || position == speaker::FRONT_RIGHT;
                let gain = if front { 1.0 } else { MINUS_3_DB };
                match side(position) {
                    Side::Left => matrix.set(input, 0, gain)?,
                    Side::Right => matrix.set(input, 1, gain)?,
                    Side::Centre => {
                        matrix.set(input, 0, MINUS_3_DB)?;
                        matrix.set(input, 1, MINUS_3_DB)?;
                    }
                    Side::Low => {}
                }
            }
            return Ok(matrix);
        }
        for (input, position) in from_positions.iter().enumerate() {
            if let Some(output) = to_positions.iter().position(|p| p == position) {
                matrix.set(input, output, 1.0)?;
            }
        }
        Ok(matrix)
    }

    /// The default mix between two sets of buses, main first: bus `n` to bus `n` with
    /// [`adapt_shape`](Self::adapt_shape); buses only one side has are left out (a
    /// sidechain the hosted plugin doesn't take, aux outputs it doesn't have).
    ///
    /// # Errors
    ///
    /// [`MatrixError::TooManyChannels`] when either side's buses total more than
    /// [`MAX_MATRIX_CHANNELS`].
    pub fn for_shapes(inputs: &[PortShape], outputs: &[PortShape]) -> Result<Self, MatrixError> {
        let total = |buses: &[PortShape]| buses.iter().map(|bus| bus.channels as usize).sum();
        let mut matrix = Self::zeros(total(inputs), total(outputs))?;
        let (mut in_base, mut out_base) = (0, 0);
        for (from, to) in inputs.iter().zip(outputs) {
            let bus = Self::adapt_shape(from, to)?;
            for i in 0..from.channels as usize {
                for o in 0..to.channels as usize {
                    matrix.set(in_base + i, out_base + o, bus.gain(i, o))?;
                }
            }
            in_base += from.channels as usize;
            out_base += to.channels as usize;
        }
        Ok(matrix)
    }

    /// [`for_shapes`](Self::for_shapes) for buses known only by their channel counts
    /// ([`PortShape::of_channels`]).
    ///
    /// # Errors
    ///
    /// [`MatrixError::TooManyChannels`] when either side's buses total more than
    /// [`MAX_MATRIX_CHANNELS`].
    pub fn for_buses(inputs: &[u32], outputs: &[u32]) -> Result<Self, MatrixError> {
        let shapes = |buses: &[u32]| -> Vec<PortShape> {
            buses
                .iter()
                .map(|&channels| PortShape::of_channels(channels))
                .collect()
        };
        Self::for_shapes(&shapes(inputs), &shapes(outputs))
    }

    /// Input channels.
    pub fn inputs(&self) -> usize {
        self.inputs
    }

    /// Output channels.
    pub fn outputs(&self) -> usize {
        self.outputs
    }

    /// The linear gain from `input` to `output`; 0 outside the matrix.
    pub fn gain(&self, input: usize, output: usize) -> f32 {
        if input < self.inputs && output < self.outputs {
            self.gains[output * self.inputs + input]
        } else {
            0.0
        }
    }

    /// Sets the linear gain from `input` to `output`.
    ///
    /// # Errors
    ///
    /// - [`MatrixError::BadGain`]: `gain` isn't finite.
    /// - [`MatrixError::Shape`]: `input` or `output` is outside the matrix.
    pub fn set(&mut self, input: usize, output: usize, gain: f32) -> Result<(), MatrixError> {
        if !gain.is_finite() {
            return Err(MatrixError::BadGain);
        }
        if input >= self.inputs || output >= self.outputs {
            return Err(MatrixError::Shape {
                expected: (self.inputs, self.outputs),
                got: (input + 1, output + 1),
            });
        }
        self.gains[output * self.inputs + input] = gain;
        Ok(())
    }

    /// The user's edits of the default mix between `from` buses (input and output buses),
    /// carried to `to` buses: each cell where `self` differs from the default is set in
    /// `to`'s default when its bus and channel exist on both sides there. `None` when no
    /// edit still applies (the default is used as is).
    ///
    /// # Errors
    ///
    /// [`MatrixError::TooManyChannels`] when either side of `from` or `to` totals more than
    /// [`MAX_MATRIX_CHANNELS`].
    pub fn carry_edits(
        &self,
        from: (&[PortShape], &[PortShape]),
        to: (&[PortShape], &[PortShape]),
    ) -> Result<Option<Self>, MatrixError> {
        let old = Self::for_shapes(from.0, from.1)?;
        let mut new = Self::for_shapes(to.0, to.1)?;
        let counts =
            |buses: &[PortShape]| -> Vec<u32> { buses.iter().map(|bus| bus.channels).collect() };
        let (from_in, from_out) = (counts(from.0), counts(from.1));
        let (to_in, to_out) = (counts(to.0), counts(to.1));
        let mut carried = false;
        for input in 0..self.inputs.min(old.inputs) {
            for output in 0..self.outputs.min(old.outputs) {
                let gain = self.gain(input, output);
                if gain == old.gain(input, output) {
                    continue;
                }
                let moved_in = bus_channel(&from_in, input).and_then(|at| flat(&to_in, at));
                let moved_out = bus_channel(&from_out, output).and_then(|at| flat(&to_out, at));
                if let (Some(input), Some(output)) = (moved_in, moved_out) {
                    new.set(input, output, gain)?;
                    carried = true;
                }
            }
        }
        Ok(carried.then_some(new))
    }

    /// A matrix read from a state: the shape must fit and every gain be finite.
    ///
    /// # Errors
    ///
    /// - [`MatrixError::TooManyChannels`]: a side has more than [`MAX_MATRIX_CHANNELS`].
    /// - [`MatrixError::Shape`]: the gains don't fill `inputs` × `outputs`.
    /// - [`MatrixError::BadGain`]: a gain isn't finite.
    pub fn validated(self) -> Result<Self, MatrixError> {
        if self.inputs > MAX_MATRIX_CHANNELS || self.outputs > MAX_MATRIX_CHANNELS {
            return Err(MatrixError::TooManyChannels(self.inputs.max(self.outputs)));
        }
        if self.gains.len() != self.inputs * self.outputs {
            return Err(MatrixError::Shape {
                expected: (self.inputs, self.outputs),
                got: (self.gains.len(), 1),
            });
        }
        if self.gains.iter().any(|gain| !gain.is_finite()) {
            return Err(MatrixError::BadGain);
        }
        Ok(self)
    }
}

/// Which side of the listener a speaker position is on, for a fold to stereo.
enum Side {
    Left,
    Right,
    Centre,
    Low,
}

fn side(position: u8) -> Side {
    use speaker::*;
    match position {
        FRONT_LEFT | BACK_LEFT | FRONT_LEFT_OF_CENTER | SIDE_LEFT | TOP_FRONT_LEFT
        | TOP_BACK_LEFT | TOP_SIDE_LEFT | WIDE_LEFT => Side::Left,
        FRONT_RIGHT
        | BACK_RIGHT
        | FRONT_RIGHT_OF_CENTER
        | SIDE_RIGHT
        | TOP_FRONT_RIGHT
        | TOP_BACK_RIGHT
        | TOP_SIDE_RIGHT
        | WIDE_RIGHT => Side::Right,
        LOW_FREQUENCY => Side::Low,
        _ => Side::Centre,
    }
}

/// The bus and channel within it of flat channel `index` over `buses`.
fn bus_channel(buses: &[u32], mut index: usize) -> Option<(usize, usize)> {
    for (bus, &channels) in buses.iter().enumerate() {
        if index < channels as usize {
            return Some((bus, index));
        }
        index -= channels as usize;
    }
    None
}

/// The flat channel of `bus`'s channel `channel` over `buses`, if it has one.
fn flat(buses: &[u32], (bus, channel): (usize, usize)) -> Option<usize> {
    let channels = *buses.get(bus)? as usize;
    (channel < channels).then(|| buses[..bus].iter().map(|&c| c as usize).sum::<usize>() + channel)
}

/// Changes a [`MatrixNode`]'s gains from any thread; the node glides to them over its
/// next block.
#[derive(Clone)]
pub struct MatrixHandle {
    shape: (usize, usize),
    gains: Arc<[AtomicU32]>,
    generation: Arc<AtomicU64>,
}

impl std::fmt::Debug for MatrixHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixHandle")
            .field("shape", &self.shape)
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl MatrixHandle {
    /// Sends `matrix`'s gains to the node. Doesn't allocate or lock.
    ///
    /// # Errors
    ///
    /// [`MatrixError::Shape`] when `matrix`'s shape isn't the node's.
    pub fn set(&self, matrix: &ChannelMatrix) -> Result<(), MatrixError> {
        if (matrix.inputs, matrix.outputs) != self.shape {
            return Err(MatrixError::Shape {
                expected: self.shape,
                got: (matrix.inputs, matrix.outputs),
            });
        }
        for (cell, gain) in self.gains.iter().zip(&matrix.gains) {
            cell.store(gain.to_bits(), Ordering::Relaxed);
        }
        self.generation.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// The node's `(inputs, outputs)`.
    pub fn shape(&self) -> (usize, usize) {
        self.shape
    }
}

/// Applies a [`ChannelMatrix`] in a graph (audio only).
pub struct MatrixNode {
    shape: (usize, usize),
    shared: Arc<[AtomicU32]>,
    generation: Arc<AtomicU64>,
    seen: u64,
    current: Vec<f32>,
    target: Vec<f32>,
    /// The cells that are not 0 in `current` or `target`, in output-major order: the only
    /// ones a block touches. Its capacity is every cell, so refilling it never allocates.
    live: Vec<usize>,
}

impl std::fmt::Debug for MatrixNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixNode")
            .field("shape", &self.shape)
            .field("seen", &self.seen)
            .finish_non_exhaustive()
    }
}

impl MatrixNode {
    /// Refills [`live`](Self::live) from `current` and `target`, within its capacity.
    fn find_live(&mut self) {
        self.live.clear();
        for cell in 0..self.target.len() {
            if self.current[cell] != 0.0 || self.target[cell] != 0.0 {
                self.live.push(cell);
            }
        }
    }

    /// A node applying `matrix`, and the handle that changes its gains later.
    pub fn new(matrix: &ChannelMatrix) -> (Self, MatrixHandle) {
        let shared: Arc<[AtomicU32]> = matrix
            .gains
            .iter()
            .map(|gain| AtomicU32::new(gain.to_bits()))
            .collect();
        let generation = Arc::new(AtomicU64::new(0));
        let shape = (matrix.inputs, matrix.outputs);
        let mut node = Self {
            shape,
            shared: shared.clone(),
            generation: generation.clone(),
            seen: 0,
            current: matrix.gains.clone(),
            target: matrix.gains.clone(),
            live: Vec::with_capacity(matrix.gains.len()),
        };
        node.find_live();
        (
            node,
            MatrixHandle {
                shape,
                gains: shared,
                generation,
            },
        )
    }
}

impl Node for MatrixNode {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(self.shape.0 as u32, self.shape.1 as u32)
    }

    fn name(&self) -> &str {
        "channel matrix"
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let generation = self.generation.load(Ordering::Acquire);
        let changed = generation != self.seen;
        if changed {
            self.seen = generation;
            for (target, cell) in self.target.iter_mut().zip(self.shared.iter()) {
                *target = f32::from_bits(cell.load(Ordering::Relaxed));
            }
            self.find_live();
        }
        let frames = context.frames();
        let inputs = self.shape.0;
        // Outputs start silent: each live cell adds its input in.
        let parts = context.parts();
        for &cell in &self.live {
            let (output, input) = (cell / inputs, cell % inputs);
            let (from, to) = (self.current[cell], self.target[cell]);
            let out = &mut parts.outputs[output][..frames];
            let samples = &parts.inputs[input][..frames];
            if from == to {
                for (y, x) in out.iter_mut().zip(samples) {
                    *y += x * to;
                }
            } else {
                // A gain change glides over the block instead of clicking.
                let step = (to - from) / frames.max(1) as f32;
                for (n, (y, x)) in out.iter_mut().zip(samples).enumerate() {
                    *y += x * (from + step * (n + 1) as f32);
                }
            }
        }
        if changed {
            self.current.copy_from_slice(&self.target);
            // The glide is done: the cells it took to 0 drop out.
            self.find_live();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_graph::EventBuffer;

    #[test]
    fn edits_follow_their_bus_and_channel_into_new_buses() {
        // The rack's stereo main and sidechain into a plugin's stereo input: the user sent
        // the sidechain's left into the plugin's right too.
        let shapes = |counts: &[u32]| -> Vec<PortShape> {
            counts.iter().map(|&c| PortShape::of_channels(c)).collect()
        };
        let rack = &shapes(&[2, 2])[..];
        let (stereo, mono, two) = (&shapes(&[2])[..], &shapes(&[1])[..], &shapes(&[2, 2])[..]);
        let mut edited = ChannelMatrix::for_buses(&[2, 2], &[2]).unwrap();
        edited.set(2, 1, 1.0).unwrap();
        // The next build takes a stereo sidechain as well: the edit still applies.
        let carried = edited
            .carry_edits((rack, stereo), (rack, two))
            .unwrap()
            .unwrap();
        assert_eq!(carried.outputs(), 4);
        assert_eq!(carried.gain(2, 1), 1.0, "the edit");
        assert_eq!(
            carried.gain(2, 2),
            1.0,
            "the new default: sidechain to sidechain"
        );
        // A mono build has no right input: nothing of the edit applies.
        assert_eq!(
            edited.carry_edits((rack, stereo), (rack, mono)).unwrap(),
            None
        );
        // An untouched matrix carries nothing.
        let default = ChannelMatrix::for_buses(&[2, 2], &[2]).unwrap();
        assert_eq!(
            default.carry_edits((rack, stereo), (rack, two)).unwrap(),
            None
        );
    }

    fn run(node: &mut MatrixNode, inputs: &[Vec<f32>], outputs: usize) -> Vec<Vec<f32>> {
        let frames = inputs.first().map_or(4, Vec::len);
        let mut out = vec![vec![0.0; frames]; outputs];
        let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
        let mut context =
            ProcessContext::new(frames, inputs, &mut out, &events_in, &mut events_out, None);
        nova_alloc_check::assert_no_alloc(|| node.process(&mut context));
        out
    }

    #[test]
    fn the_wide_pair_folds_to_its_own_side() {
        assert!(matches!(side(speaker::WIDE_LEFT), Side::Left));
        assert!(matches!(side(speaker::WIDE_RIGHT), Side::Right));
    }

    #[test]
    fn default_mixes_by_channel_count() {
        let stereo_to_mono = ChannelMatrix::adapt(2, 1).unwrap();
        assert_eq!(
            (stereo_to_mono.gain(0, 0), stereo_to_mono.gain(1, 0)),
            (0.5, 0.5)
        );
        let mono_to_stereo = ChannelMatrix::adapt(1, 2).unwrap();
        assert_eq!(
            (mono_to_stereo.gain(0, 0), mono_to_stereo.gain(0, 1)),
            (1.0, 1.0)
        );
        let surround_down = ChannelMatrix::adapt(6, 2).unwrap();
        // L, R, C at -3 dB to both, LFE dropped, Ls left, Rs right.
        assert_eq!(surround_down.gain(0, 0), 1.0);
        assert_eq!(surround_down.gain(2, 1), MINUS_3_DB);
        assert_eq!(
            (surround_down.gain(3, 0), surround_down.gain(3, 1)),
            (0.0, 0.0)
        );
        assert_eq!(
            (surround_down.gain(4, 0), surround_down.gain(5, 1)),
            (MINUS_3_DB, MINUS_3_DB)
        );
        let stereo_up = ChannelMatrix::adapt(2, 8).unwrap();
        assert_eq!(
            (
                stereo_up.gain(0, 0),
                stereo_up.gain(1, 1),
                stereo_up.gain(0, 2)
            ),
            (1.0, 1.0, 0.0)
        );
        assert!(ChannelMatrix::adapt(MAX_MATRIX_CHANNELS + 1, 2).is_err());
    }

    #[test]
    fn buses_map_bus_by_bus_and_extra_buses_drop_out() {
        // Rack: stereo main + stereo sidechain in; plugin: mono main only.
        let matrix = ChannelMatrix::for_buses(&[2, 2], &[1]).unwrap();
        assert_eq!((matrix.inputs(), matrix.outputs()), (4, 1));
        assert_eq!((matrix.gain(0, 0), matrix.gain(1, 0)), (0.5, 0.5));
        assert_eq!((matrix.gain(2, 0), matrix.gain(3, 0)), (0.0, 0.0));
        // A plugin with a sidechain gets it.
        let matrix = ChannelMatrix::for_buses(&[2, 2], &[2, 2]).unwrap();
        assert_eq!(matrix, ChannelMatrix::identity(4, 4).unwrap());
    }

    #[test]
    fn the_node_mixes_and_glides_to_new_gains() {
        let (mut node, handle) = MatrixNode::new(&ChannelMatrix::adapt(2, 1).unwrap());
        let input = vec![vec![1.0; 4], vec![0.5; 4]];
        assert_eq!(run(&mut node, &input, 1), vec![vec![0.75; 4]]);
        let mut left_only = ChannelMatrix::zeros(2, 1).unwrap();
        left_only.set(0, 0, 1.0).unwrap();
        handle.set(&left_only).unwrap();
        // From 0.75 to 1.0 over the block, then steady.
        let glide = run(&mut node, &input, 1);
        assert!(glide[0][0] > 0.75 && glide[0][0] < 1.0);
        assert_eq!(glide[0][3], 1.0);
        assert_eq!(run(&mut node, &input, 1), vec![vec![1.0; 4]]);
        assert!(handle.set(&ChannelMatrix::identity(2, 2).unwrap()).is_err());
    }

    #[test]
    fn a_wide_node_works_only_on_the_cells_it_routes() {
        let wide = MAX_MATRIX_CHANNELS;
        assert!(ChannelMatrix::zeros(wide + 1, 2).is_err());
        let (mut node, handle) = MatrixNode::new(&ChannelMatrix::identity(wide, wide).unwrap());
        assert_eq!(node.live.len(), wide);
        let input: Vec<Vec<f32>> = (0..wide).map(|channel| vec![channel as f32; 4]).collect();
        assert_eq!(run(&mut node, &input, wide), input);
        // One channel turned off glides out, then leaves the cells the node visits.
        let mut fewer = ChannelMatrix::identity(wide, wide).unwrap();
        fewer.set(5, 5, 0.0).unwrap();
        handle.set(&fewer).unwrap();
        let glide = run(&mut node, &input, wide);
        assert!(glide[5][0] > 0.0 && glide[5][3] == 0.0);
        assert_eq!(node.live.len(), wide - 1);
        assert_eq!(run(&mut node, &input, wide)[5], vec![0.0; 4]);
    }

    #[test]
    fn matrices_from_a_state_are_checked() {
        let good = ChannelMatrix::identity(2, 2).unwrap();
        let json = serde_json::to_string(&good).unwrap();
        let back: ChannelMatrix = serde_json::from_str(&json).unwrap();
        assert_eq!(back.validated().unwrap(), good);
        let short: ChannelMatrix =
            serde_json::from_str(r#"{"inputs":2,"outputs":2,"gains":[1.0]}"#).unwrap();
        assert!(short.validated().is_err());
        let huge: ChannelMatrix =
            serde_json::from_str(r#"{"inputs":129,"outputs":0,"gains":[]}"#).unwrap();
        assert!(huge.validated().is_err());
        let mut bad = good;
        assert_eq!(bad.set(0, 0, f32::NAN), Err(MatrixError::BadGain));
    }
}
