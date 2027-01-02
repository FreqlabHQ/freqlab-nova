//! Inputs that share memory with outputs other than their in-place partners.

use std::ptr;

/// Copies each input channel that shares memory with an output channel other than its
/// in-place partner (same port, same channel, same address) into its scratch, and points
/// it there. Hosts that render in one buffer do this (a VST3 host skipping a bus it
/// switched off; an LV2 host connecting ports to shared buffers); the plugin API takes only
/// in-place partners. `inputs` and `scratch` are the input ports' channel pointers and
/// scratch (one scratch channel per input channel, in port order), `outputs` the output
/// ports' pointers. Answers whether a channel moved. `[realtime-safe]`
///
/// # Safety
///
/// Every pointer is bound to `frames` readable samples, which no other thread writes.
pub unsafe fn copy_aliased_inputs<T: Copy>(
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
        assert!(unsafe { copy_aliased_inputs(&mut inputs, &mut scratch, &outputs, FRAMES) });
        assert_eq!(inputs[0][0], main, "the main input stays in place");
        assert_eq!(
            inputs[1][0],
            scratch[1].as_mut_ptr(),
            "the shifted one moves"
        );
        assert_eq!(scratch[1], [2.0; FRAMES], "with the host's samples");

        // SAFETY: as above.
        let again = unsafe { copy_aliased_inputs(&mut inputs, &mut scratch, &outputs, FRAMES) };
        assert!(!again, "a channel already on scratch stays");
    }
}
