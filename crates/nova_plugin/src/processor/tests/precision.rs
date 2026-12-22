//! A DSP that processes in `f64` gets the host's 64-bit buffers, and the offline runner
//! converts at its `f32` boundary.

use super::bare_shared;
use crate::processor::NovaProcessor;

/// Adds a third to every sample: exact in neither precision, and different in each.
struct Thirds;
impl crate::Dsp for Thirds {
    type Sample = f64;

    fn new(_: &crate::DspContext, _: &[f32]) -> Self {
        Self
    }
    fn process(&mut self, block: &mut crate::Block<'_, f64>) {
        block.for_each_channel(|_, samples| {
            for sample in samples {
                *sample += 1.0 / 3.0;
            }
        });
    }
}

#[test]
fn a_dsp_with_f64_samples_processes_the_hosts_64_bit_buffers_itself() {
    use nova_plugin_api::{
        ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEvents,
        OutputEvents, ProcessContext,
    };

    let mut processor = NovaProcessor::<Thirds>::new(bare_shared(), 48_000.0, 64, None);
    let mut input = [[0.25_f64; 64]; 2];
    let mut output = [[0.0_f64; 64]; 2];
    let mut inputs = [input[0].as_mut_ptr(), input[1].as_mut_ptr()];
    let mut outputs = [output[0].as_mut_ptr(), output[1].as_mut_ptr()];
    let port = |pointers: &mut [*mut f64; 2]| AudioPortBuffer {
        data32: std::ptr::null_mut(),
        data64: pointers.as_mut_ptr(),
        channel_count: 2,
        latency: 0,
        constant_mask: 0,
    };
    let in_ports = [port(&mut inputs)];
    let mut out_ports = [port(&mut outputs)];
    // SAFETY: two channels of 64 samples per port, alive for the call.
    let audio =
        unsafe { AudioProcessBuffer::from_raw_buffers(&in_ports, &mut out_ports, 64) }.unwrap();
    let mut sent = EventBuffer::with_capacity(16, 0);
    let lists = EventLists {
        input: InputEvents::from_slice(&[]),
        output: OutputEvents::from_buffer(&mut sent),
    };
    processor
        .process(ProcessContext::new(64, audio, lists, None))
        .unwrap();
    // The sum as f64 arithmetic gives it, which f32 arithmetic can't.
    assert_eq!(output[0], [0.25_f64 + 1.0 / 3.0; 64]);
    assert_eq!(output[1], output[0]);
}

#[test]
fn the_offline_runner_runs_an_f64_dsp_and_converts_at_its_f32_boundary() {
    let mut runner =
        crate::offline::OfflineRunner::<Thirds>::new(&crate::offline::tests::INFO, 48_000.0, 64, 2);
    let mut block = vec![vec![0.25_f32; 64]; 2];
    runner.process_block(&mut block, &[]);
    assert_eq!(block[0], [(0.25_f64 + 1.0 / 3.0) as f32; 64]);
}

/// Writes a value only `f64` can hold.
struct Huge;
impl crate::Dsp for Huge {
    type Sample = f64;

    fn new(_: &crate::DspContext, _: &[f32]) -> Self {
        Self
    }
    fn process(&mut self, block: &mut crate::Block<'_, f64>) {
        block.for_each_channel(|_, samples| samples.fill(1e39));
    }
}

#[test]
fn a_value_too_large_for_a_32_bit_host_is_silenced_not_sent_as_infinity() {
    use nova_plugin_api::{
        ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEvents,
        OutputEvents, ProcessContext,
    };

    let mut processor = NovaProcessor::<Huge>::new(bare_shared(), 48_000.0, 64, None);
    let mut input = [[0.25_f32; 64]; 2];
    let mut output = [[1.0_f32; 64]; 2];
    let mut inputs = [input[0].as_mut_ptr(), input[1].as_mut_ptr()];
    let mut outputs = [output[0].as_mut_ptr(), output[1].as_mut_ptr()];
    let port = |pointers: &mut [*mut f32; 2]| AudioPortBuffer {
        data32: pointers.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channel_count: 2,
        latency: 0,
        constant_mask: 0,
    };
    let in_ports = [port(&mut inputs)];
    let mut out_ports = [port(&mut outputs)];
    // SAFETY: two channels of 64 samples per port, alive for the call.
    let audio =
        unsafe { AudioProcessBuffer::from_raw_buffers(&in_ports, &mut out_ports, 64) }.unwrap();
    let mut sent = EventBuffer::with_capacity(16, 0);
    let lists = EventLists {
        input: InputEvents::from_slice(&[]),
        output: OutputEvents::from_buffer(&mut sent),
    };
    processor
        .process(ProcessContext::new(64, audio, lists, None))
        .unwrap();
    assert_eq!(output, [[0.0_f32; 64]; 2]);
}

#[test]
fn the_offline_runner_silences_a_value_too_large_for_its_f32_output() {
    let mut runner =
        crate::offline::OfflineRunner::<Huge>::new(&crate::offline::tests::INFO, 48_000.0, 64, 2);
    let mut block = vec![vec![0.25_f32; 64]; 2];
    runner.process_block(&mut block, &[]);
    assert_eq!(block, [[0.0_f32; 64]; 2]);
    assert_eq!(runner.silenced_blocks(), 1);
}
