//! The probe delays by exactly its reported latency.

use nova::plugin::offline::OfflineRunner;
use nova::prelude::Dsp;
use nova_latency_probe::{LatencyProbe, nova_generated::PLUGIN};

#[test]
fn delays_by_the_reported_latency() {
    for frames in [0.0, 1.0, 64.0, 1000.0] {
        let mut runner = OfflineRunner::<LatencyProbe>::new(&PLUGIN, 48_000.0, 256, 2);
        runner.set_param("latency_frames", frames);
        let mut input = vec![0.0; 4096];
        input[10] = 1.0;
        let (output, _) = runner.render(&[input.clone(), input], &[], false);
        let peak = output[0].iter().position(|s| *s == 1.0).unwrap();
        assert_eq!(peak, 10 + frames as usize);
        assert_eq!(runner.dsp().latency(), frames as u32);
    }
}
