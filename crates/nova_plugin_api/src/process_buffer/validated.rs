//! Keeping a buffer check's verdict across blocks.

use super::{AudioBufferError, AudioPortBuffer, AudioProcessBuffer, validate_buffers};

/// Proof that a call's audio ports passed the checks of
/// [`AudioProcessBuffer::from_raw_buffers`] for blocks of up to
/// [`frames_count`](Self::frames_count) samples.
///
/// The checks read only the ports' sample types, their channel pointers and the block
/// length, and channels that share no memory over a block share none over a shorter one.
/// A backend whose ports point where they did at the last check can therefore skip it
/// ([`AudioProcessBuffer::from_validated`]). The check compares every channel with every
/// other, which is what a wide layout would otherwise pay for on every block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidatedBuffers {
    frames_count: u32,
}

impl ValidatedBuffers {
    /// The longest block the proof covers.
    pub fn frames_count(self) -> u32 {
        self.frames_count
    }
}

impl<'a> AudioProcessBuffer<'a> {
    /// Checks a call's audio ports as [`from_raw_buffers`](Self::from_raw_buffers) does,
    /// without making the view.
    ///
    /// # Safety
    ///
    /// Every port's channel pointer arrays must hold `channel_count` pointers for the
    /// call.
    ///
    /// # Errors
    ///
    /// What `from_raw_buffers` answers for the same ports.
    pub unsafe fn validate(
        inputs: &[AudioPortBuffer],
        outputs: &[AudioPortBuffer],
        frames_count: u32,
    ) -> Result<ValidatedBuffers, AudioBufferError> {
        validate_buffers(inputs, outputs, frames_count)?;
        Ok(ValidatedBuffers { frames_count })
    }

    /// A view over ports that `proof` was made for, without checking them again.
    ///
    /// # Safety
    ///
    /// As [`from_raw_buffers`](Self::from_raw_buffers), and besides: every port has the
    /// sample type, the channel count and exactly the channel pointers it had when
    /// `proof` was made, and `frames_count` is no greater than
    /// [`proof.frames_count()`](ValidatedBuffers::frames_count).
    pub unsafe fn from_validated(
        inputs: &'a [AudioPortBuffer],
        outputs: &'a mut [AudioPortBuffer],
        frames_count: u32,
        proof: ValidatedBuffers,
    ) -> Self {
        debug_assert!(frames_count <= proof.frames_count);
        Self {
            inputs,
            outputs,
            frames_count,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::*;

    fn port(channels: &mut [*mut f32]) -> AudioPortBuffer {
        AudioPortBuffer {
            data32: channels.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: channels.len() as u32,
            latency: 0,
            constant_mask: 0,
        }
    }

    #[test]
    fn a_proof_stands_in_for_the_check_on_a_shorter_block() {
        let mut input = [1.0f32; 8];
        let mut output = [0.0f32; 8];
        let mut in_channels = [input.as_mut_ptr()];
        let mut out_channels = [output.as_mut_ptr()];
        let inputs = [port(&mut in_channels)];
        let mut outputs = [port(&mut out_channels)];
        // SAFETY: one channel pointer per port, each valid for 8 samples.
        let proof = unsafe { AudioProcessBuffer::validate(&inputs, &outputs, 8) }.unwrap();
        assert_eq!(proof.frames_count(), 8);
        // SAFETY: the ports are as they were validated, for a shorter block.
        let mut audio =
            unsafe { AudioProcessBuffer::from_validated(&inputs, &mut outputs, 4, proof) };
        assert_eq!(audio.frames_count(), 4);
        let mut pair = audio.port_pair(0).unwrap();
        let super::super::AudioPortChannels::F32(mut channels) = pair.channels().unwrap() else {
            panic!("32-bit ports");
        };
        channels
            .channel_pair(0)
            .unwrap()
            .map_samples(|sample| sample * 2.0);
        assert_eq!(output, [2.0, 2.0, 2.0, 2.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn ports_the_check_refuses_get_no_proof() {
        let mut samples = [0.0f32; 8];
        let mut twice = [samples.as_mut_ptr(), samples.as_mut_ptr()];
        let outputs = [port(&mut twice)];
        // SAFETY: two channel pointers, as the port states.
        let refused = unsafe { AudioProcessBuffer::validate(&[], &outputs, 8) };
        assert_eq!(refused, Err(AudioBufferError::AliasedOutputBuffer));
        let mut missing = [ptr::null_mut()];
        let outputs = [port(&mut missing)];
        // SAFETY: one channel pointer, as the port states.
        let refused = unsafe { AudioProcessBuffer::validate(&[], &outputs, 8) };
        assert_eq!(refused, Err(AudioBufferError::InvalidChannelBuffer));
    }
}
