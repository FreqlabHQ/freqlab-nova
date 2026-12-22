//! Every fuzz target as a bolero harness, and every checked-in seed through its target.
//! `cargo test` runs each harness on random inputs for a second
//! (`BOLERO_RANDOM_TEST_TIME_MS` or `BOLERO_RANDOM_ITERATIONS` change that; a failure
//! prints the `BOLERO_RANDOM_SEED` that reproduces it); `cargo bolero test <name>` fuzzes
//! it with libFuzzer like `cargo fuzz run`.

use std::path::Path;

/// Runs `target` on each file in `dir` (relative to the repository) and returns how many
/// there were.
fn run_files(dir: &str, target: fn(&[u8])) -> usize {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(dir);
    let mut count = 0;
    for entry in
        std::fs::read_dir(&dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
    {
        let path = entry.unwrap().path();
        if path.is_file() {
            target(&std::fs::read(&path).unwrap());
            count += 1;
        }
    }
    count
}

/// The seeds are inputs exactly as the targets take them: a seed a target stopped
/// accepting, or a directory that went missing, fails here rather than quietly leaving
/// the fuzzers to start from nothing.
#[test]
fn seeds_run_through_their_targets() {
    let audio: [fn(&[u8]); 5] = [
        nova_fuzz::audio_load,
        nova_fuzz::audio_stream,
        nova_fuzz::audio_streaming,
        nova_fuzz::audio_metadata,
        nova_fuzz::audio_mapped,
    ];
    for target in audio {
        assert!(run_files("fuzz/seeds/audio_load", target) >= 10);
        assert!(run_files("crates/nova_audio_io/tests/fixtures", target) >= 10);
    }
    assert!(run_files("fuzz/seeds/audio_encode", nova_fuzz::audio_encode) >= 2);
    assert!(run_files("fuzz/seeds/audio_encode", nova_fuzz::audio_write) >= 2);
    assert!(run_files("fuzz/seeds/host_snapshot", nova_fuzz::host_snapshot) >= 1);
    assert!(run_files("fuzz/seeds/osc_decode", nova_fuzz::osc_decode) >= 2);
    assert!(run_files("fuzz/seeds/osc_pattern", nova_fuzz::osc_pattern) >= 2);
    assert!(run_files("fuzz/seeds/midi_ci", nova_fuzz::midi_ci) >= 5);
    assert!(run_files("fuzz/seeds/midi_ump", nova_fuzz::midi_ump) >= 2);
    assert!(run_files("fuzz/seeds/midi_file", nova_fuzz::midi_file) >= 1);
    assert!(run_files("fuzz/seeds/state_load", nova_fuzz::state_load) >= 1);
    assert!(run_files("fuzz/seeds/vstpreset", nova_fuzz::vstpreset) >= 1);
    assert!(run_files("fuzz/seeds/ableton_template", nova_fuzz::ableton_template) >= 1);
    assert!(
        run_files(
            "crates/nova_export/tests/fixtures/plugin/templates/ableton/fixture",
            nova_fuzz::ableton_template
        ) >= 2
    );
    assert!(run_files("fuzz/seeds/ui_archive", nova_fuzz::ui_archive) >= 1);
}

#[test]
fn audio_load() {
    bolero::check!().for_each(nova_fuzz::audio_load);
}

#[test]
fn audio_stream() {
    bolero::check!().for_each(nova_fuzz::audio_stream);
}

#[test]
fn audio_encode() {
    bolero::check!().for_each(nova_fuzz::audio_encode);
}

#[test]
fn audio_mapped() {
    bolero::check!().for_each(nova_fuzz::audio_mapped);
}

#[test]
fn audio_streaming() {
    bolero::check!().for_each(nova_fuzz::audio_streaming);
}

#[test]
fn audio_write() {
    bolero::check!().for_each(nova_fuzz::audio_write);
}

#[test]
fn ableton_template() {
    bolero::check!().for_each(nova_fuzz::ableton_template);
}

#[test]
fn osc_pattern() {
    bolero::check!().for_each(nova_fuzz::osc_pattern);
}

#[test]
fn vstpreset() {
    bolero::check!().for_each(nova_fuzz::vstpreset);
}

#[test]
fn audio_metadata() {
    bolero::check!().for_each(nova_fuzz::audio_metadata);
}

#[test]
fn host_snapshot() {
    bolero::check!().for_each(nova_fuzz::host_snapshot);
}

#[test]
fn midi_ci() {
    bolero::check!().for_each(nova_fuzz::midi_ci);
}

#[test]
fn midi_ump() {
    bolero::check!().for_each(nova_fuzz::midi_ump);
}

#[test]
fn midi_file() {
    bolero::check!().for_each(nova_fuzz::midi_file);
}

#[test]
fn osc_decode() {
    bolero::check!().for_each(nova_fuzz::osc_decode);
}

#[test]
fn state_load() {
    bolero::check!().for_each(nova_fuzz::state_load);
}

#[test]
fn ui_archive() {
    bolero::check!().for_each(nova_fuzz::ui_archive);
}
