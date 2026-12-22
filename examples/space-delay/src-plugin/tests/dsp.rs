//! Space Delay DSP tests, run offline through nova_plugin's runner.

use nova::plugin::offline::{OfflineRunner, TimedEvent};
use nova::plugin::testing::peak;
use nova_space_delay::{SpaceDelay, nova_generated::PLUGIN};

const SR: f64 = 48_000.0;

fn runner(params: &[(&str, f64)]) -> OfflineRunner<SpaceDelay> {
    let mut runner = OfflineRunner::<SpaceDelay>::new(&PLUGIN, SR, 256, 2);
    for (key, value) in params {
        assert!(runner.set_param(key, *value), "unknown param {key}");
    }
    runner
}

fn impulse(len: usize) -> Vec<Vec<f32>> {
    let mut left = vec![0.0; len];
    left[0] = 1.0;
    vec![left.clone(), left]
}

fn peak_near(samples: &[f32], at: usize, window: usize) -> f32 {
    peak(&samples[at.saturating_sub(window)..(at + window).min(samples.len())])
}

#[test]
fn echoes_arrive_at_the_delay_time_and_decay() {
    // Settle the smoothers on the test values first, so the impulse sees them.
    let params = [
        ("time", 100.0),
        ("feedback", 0.5),
        ("mix", 1.0),
        ("spread", 0.0),
        ("drift", 0.0),
        ("damping", 18_000.0),
    ];
    let mut runner = runner(&params);
    let _ = runner.render(&vec![vec![0.0; 48_000]; 2], &[], false);
    let (output, _) = runner.render(&impulse(48_000), &[], false);
    let delay = (0.1 * SR) as usize;
    let first = peak_near(&output[0], delay, 8);
    let second = peak_near(&output[0], delay * 2, 8);
    let third = peak_near(&output[0], delay * 3, 8);
    assert!(first > 0.8, "first echo {first}");
    assert!(
        (second / first - 0.5).abs() < 0.1,
        "second/first {}",
        second / first
    );
    assert!(third < second, "echoes decay");
    // Nothing before the first echo with a fully wet mix.
    assert!(peak_near(&output[0], delay / 2, delay / 2 - 10) < 1e-3);
}

#[test]
fn a_loaded_damping_is_in_place_from_the_first_sample() {
    let params = [
        ("time", 100.0),
        ("feedback", 0.5),
        ("mix", 1.0),
        ("spread", 0.0),
        ("drift", 0.0),
        ("damping", 800.0),
    ];
    let mut settled = runner(&params);
    let _ = settled.render(&vec![vec![0.0; 48_000]; 2], &[], false);
    let (expected, _) = settled.render(&impulse(24_000), &[], false);
    // The low-pass in the feedback path smears the second echo: far below half the first.
    let delay = (0.1 * SR) as usize;
    let first = peak_near(&expected[0], delay, 8);
    let second = peak_near(&expected[0], delay * 2, 8);
    assert!(second < 0.1 * first, "first {first}, second {second}");

    // A loaded state doesn't glide: the same echoes with no time to settle.
    let mut loaded = runner(&[]);
    loaded.load_state(&params);
    let (output, _) = loaded.render(&impulse(24_000), &[], false);
    assert_eq!(output, expected);
}

#[test]
fn full_spread_ping_pongs_between_sides() {
    let params = [
        ("time", 50.0),
        ("feedback", 0.7),
        ("mix", 1.0),
        ("spread", 1.0),
        ("drift", 0.0),
        ("damping", 18_000.0),
    ];
    let mut runner = runner(&params);
    let _ = runner.render(&vec![vec![0.0; 48_000]; 2], &[], false);
    let (output, _) = runner.render(&impulse(24_000), &[], false);
    let delay = (0.05 * SR) as usize;
    // First repeat on the left, second on the right, third on the left.
    assert!(peak_near(&output[0], delay, 8) > 4.0 * peak_near(&output[1], delay, 8));
    assert!(peak_near(&output[1], delay * 2, 8) > 4.0 * peak_near(&output[0], delay * 2, 8));
    assert!(peak_near(&output[0], delay * 3, 8) > 4.0 * peak_near(&output[1], delay * 3, 8));
}

#[test]
fn dry_mix_passes_the_input_through() {
    let mut runner = runner(&[("mix", 0.0)]);
    // The DSP starts at the default mix; let it settle to fully dry.
    let _ = runner.render(&vec![vec![0.0; 24_000]; 2], &[], false);
    let input: Vec<Vec<f32>> = (0..2)
        .map(|_| (0..4_800).map(|i| (i as f32 * 0.01).sin()).collect())
        .collect();
    let (output, _) = runner.render(&input, &[], false);
    for (out, inp) in output[0].iter().zip(&input[0]) {
        assert!((out - inp).abs() < 1e-5);
    }
}

#[test]
fn stays_bounded_at_maximum_feedback_with_loud_input() {
    let mut runner = runner(&[
        ("feedback", 0.95),
        ("mix", 1.0),
        ("time", 20.0),
        ("drift", 1.0),
    ]);
    let loud: Vec<Vec<f32>> = (0..2)
        .map(|_| {
            (0..96_000)
                .map(|i| if i % 3_000 < 50 { 4.0 } else { 0.0 })
                .collect()
        })
        .collect();
    let (output, _) = runner.render(&loud, &[], false);
    // Input is never clipped; feedback is limited to ±1.5. So |out| <= 4.0 + 1.5.
    for channel in &output {
        for sample in channel {
            assert!(sample.is_finite());
            assert!(sample.abs() <= 5.5, "{sample}");
        }
        // And it doesn't keep growing: the last second is no louder than the first.
        assert!(peak(&channel[48_000..]) <= peak(&channel[..48_000]) * 1.05);
    }
}

#[test]
fn time_automation_is_sample_accurate_and_click_free() {
    let mut runner = runner(&[("mix", 0.5), ("feedback", 0.3)]);
    let input: Vec<Vec<f32>> = (0..2)
        .map(|_| (0..48_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect())
        .collect();
    let events = [TimedEvent::Param {
        sample: 12_345,
        key: "time".into(),
        value: 900.0,
    }];
    let (output, _) = runner.render(&input, &events, false);
    // Smoothing keeps the step between samples small even when the delay time jumps.
    let largest_step = output[0]
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max);
    assert!(largest_step < 0.2, "largest step {largest_step}");
}

#[test]
fn records_every_declared_signal() {
    let mut runner = runner(&[]);
    let input: Vec<Vec<f32>> = (0..2)
        .map(|_| (0..24_000).map(|i| (i as f32 * 0.03).sin() * 0.3).collect())
        .collect();
    let (_, recording) = runner.render(&input, &[], true);
    let recording = recording.unwrap();
    let keys: Vec<&str> = recording.signals.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "input.peak",
            "output.peak",
            "output.rms",
            "output.spectrum",
            "output.waveform"
        ]
    );
    assert!(recording.frames.len() >= 29);
    let json = serde_json::to_value(&recording).unwrap();
    assert_eq!(json["format"], "nova-recording");
}

#[test]
fn tail_follows_feedback() {
    use nova::prelude::{Dsp, Tail};
    let mut short = runner(&[("time", 100.0), ("feedback", 0.5)]);
    let _ = short.render(&vec![vec![0.0; 24_000]; 2], &[], false);
    let Tail::Samples(samples) = short.dsp().tail() else {
        panic!("finite")
    };
    // 0.5^n = 1e-4 after ~13.3 repeats of 100 ms (plus drift headroom).
    assert!((60_000..80_000).contains(&samples), "{samples}");
    // Maximum feedback (0.95) at 2 s: long but finite, about 180 repeats.
    let mut long = runner(&[("time", 2_000.0), ("feedback", 0.95)]);
    let _ = long.render(&vec![vec![0.0; 96_000]; 2], &[], false);
    let Tail::Samples(samples) = long.dsp().tail() else {
        panic!("finite at 0.95")
    };
    assert!(samples > 48_000 * 300, "{samples}");
}
