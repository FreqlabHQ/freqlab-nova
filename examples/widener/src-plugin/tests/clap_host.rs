//! Nova Widener through its real CLAP entry: mono in, stereo out.

use nova_plugin::testing::ClapTestHost;

fn host() -> ClapTestHost {
    nova_plugin::test_host!(nova_widener)
}

#[test]
fn has_no_editor() {
    let host = host();
    assert!(!host.has_gui(), "option = \"none\": no GUI extension");
}

#[test]
fn stereo_by_default_and_mono_in_stereo_out_on_request() {
    let mut host = host();
    assert_eq!(host.input_ports(), &[2]);
    assert_eq!(host.output_ports(), &[2]);
    // A host on a mono track: one channel in, two out.
    assert!(host.configure_main_ports_split(1, 2));
    assert_eq!(host.input_ports(), &[1]);
    assert_eq!(host.output_ports(), &[2]);
    let impulse: Vec<f32> = (0..512).map(|n| if n == 0 { 1.0 } else { 0.0 }).collect();
    let out = host.process(512, &[impulse], &[], None);
    assert_eq!(out.audio.len(), 2);
    // Left has the impulse now; right about 12 ms (576 samples) later is outside this
    // block, so the two channels differ: the mono input became stereo.
    assert!(out.audio[0][0] > 0.5);
    assert!(out.audio[1][0] < out.audio[0][0]);
    // Mono out isn't offered.
    assert!(!host.configure_main_ports_split(1, 1));
}

#[test]
fn offers_64_bit_buffers() {
    use nova_plugin::testing::clap_sys::ext::audio_ports::{
        CLAP_AUDIO_PORT_PREFERS_64BITS, CLAP_AUDIO_PORT_SUPPORTS_64BITS,
    };
    let host = host();
    let flags = host.port_flags(false, 0);
    assert!(
        flags & CLAP_AUDIO_PORT_SUPPORTS_64BITS != 0 && flags & CLAP_AUDIO_PORT_PREFERS_64BITS != 0
    );
}

/// The double-precision path end to end: a host that sends 64-bit buffers (as hosts do
/// when the ports offer them) gets the same audio as one sending 32-bit buffers.
#[test]
fn processes_64_bit_buffers_like_32_bit_ones() {
    let input = vec![
        (0..256)
            .map(|n| (n as f32 * 0.07).sin() * 0.5)
            .collect::<Vec<f32>>(),
    ];
    let render = |double: bool| {
        let mut host = host();
        host.set_double_precision(double);
        let mut out = Vec::new();
        for _ in 0..8 {
            out = host.process(256, &input, &[], None).audio;
        }
        out
    };
    let (narrow, wide) = (render(false), render(true));
    assert_eq!(wide.len(), 2, "stereo out");
    assert!(
        wide.iter().flatten().any(|s| s.abs() > 0.01),
        "it makes sound"
    );
    for (a, b) in narrow.iter().flatten().zip(wide.iter().flatten()) {
        assert!((a - b).abs() < 1e-6, "{a} vs {b}");
    }
}
