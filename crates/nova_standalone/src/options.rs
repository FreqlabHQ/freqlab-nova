//! The launch flags: `--option value` or `--option=value`. A value that is out of range or
//! malformed is ignored with a warning; unknown arguments are left alone (the OS adds some
//! of its own, such as macOS's `-psn_...`). The flags and the warnings' wording match the
//! wrapper standalone's, so a script written for one works with the other.

use std::ops::RangeInclusive;

use crate::settings::{PERIODS, SAMPLE_RATES};
use crate::transport::{MAX_TIME_SIGNATURE, TEMPO_RANGE};

/// What the command line asks for this run. Each flag overrides the saved settings for the
/// run, and is saved as the settings page would save it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaunchOptions {
    /// `--tempo <1..999>`, in beats per minute.
    pub tempo: Option<f64>,
    /// `--timesig <n/d>`: a whole numerator from 1 to 64 over a power of two up to 64.
    pub time_signature: Option<(u16, u16)>,
    /// `--stopped`: the transport starts stopped.
    pub stopped: bool,
    /// `--no-audio`: no device; the plugin is processed at the rate and period on a timer.
    pub no_audio: bool,
    /// `--sample-rate <8000..768000>`.
    pub sample_rate: Option<u32>,
    /// `--period-size <16..8192>`, frames per block.
    pub period_size: Option<u32>,
    /// `--audio-api <id>` (`coreaudio`, `wasapi`, `asio`, `jack`, `pipewire`, `alsa`).
    pub audio_api: Option<String>,
    /// `--input-device`: an ID or a name, as `--list-audio-devices` prints them. Linux's
    /// `--connect-jack-inputs [client]` sets it to the JACK client (`system` by default)
    /// and the API to JACK.
    pub input_device: Option<String>,
    /// `--output-device`, as `input_device`; `--connect-jack-outputs [client]` sets it.
    pub output_device: Option<String>,
    /// `--midi-input`, repeatable: ports by ID or name. When given, exactly these are
    /// opened; ports that appear later with these names connect then.
    pub midi_inputs: Vec<String>,
    /// `--midi-output`, repeatable: as `midi_inputs`, for output ports.
    pub midi_outputs: Vec<String>,
    /// `--dpi-scale <0.25..8>`: the editor's scale over the system's, where the editor is
    /// given one (not on macOS, which scales its view itself).
    pub dpi_scale: Option<f64>,
    /// `--report-param <name>`, repeatable: with `--no-audio`, about a second in, print the
    /// blocks processed, the transport and these parameters on stdout.
    pub report_params: Vec<String>,
    /// `--list-audio-devices`: print the APIs, devices and MIDI ports, then quit.
    pub list_devices: bool,
}

/// The `--dpi-scale` values taken.
const DPI_SCALES: RangeInclusive<f64> = 0.25..=8.0;

/// A range of whole numbers as one of `f64`s, for parsing.
fn widened(range: &RangeInclusive<u32>) -> RangeInclusive<f64> {
    f64::from(*range.start())..=f64::from(*range.end())
}

/// The numerators and denominators `--timesig` takes, before the power-of-two check.
const SIGNATURE_TERMS: RangeInclusive<f64> = 1.0..=MAX_TIME_SIGNATURE as f64;

/// Options taking a value.
const TAKING_VALUE: [&str; 11] = [
    "--tempo",
    "--timesig",
    "--sample-rate",
    "--period-size",
    "--audio-api",
    "--input-device",
    "--output-device",
    "--midi-input",
    "--midi-output",
    "--dpi-scale",
    "--report-param",
];

/// Parses `args` (without the program name). Returns the options and a warning for each
/// value that was ignored.
pub fn parse(args: &[String]) -> (LaunchOptions, Vec<String>) {
    let mut options = LaunchOptions::default();
    let mut warnings = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        index += 1;
        let (option, inline) = match argument.split_once('=') {
            Some((option, value)) if argument.starts_with("--") => {
                (option.to_string(), Some(value.to_string()))
            }
            _ => (argument.clone(), None),
        };
        // The next argument is this option's value unless it is another option.
        let next_is_value =
            |index: usize| args.get(index).is_some_and(|next| !next.starts_with("--"));

        match option.as_str() {
            "--stopped" => {
                options.stopped = true;
                continue;
            }
            "--no-audio" => {
                options.no_audio = true;
                continue;
            }
            "--list-audio-devices" => {
                options.list_devices = true;
                continue;
            }
            "--connect-jack-inputs" | "--connect-jack-outputs" if cfg!(target_os = "linux") => {
                let client = match inline {
                    Some(client) => client,
                    None if next_is_value(index) => {
                        index += 1;
                        args[index - 1].clone()
                    }
                    None => "system".to_string(),
                };
                options.audio_api = Some("jack".into());
                if option == "--connect-jack-inputs" {
                    options.input_device = Some(client);
                } else {
                    options.output_device = Some(client);
                }
                continue;
            }
            _ => {}
        }
        if !TAKING_VALUE.contains(&option.as_str()) {
            continue;
        }
        let value = match inline {
            Some(value) => value,
            None if next_is_value(index) => {
                index += 1;
                args[index - 1].clone()
            }
            None => {
                warnings.push(format!("{option} needs a value"));
                continue;
            }
        };
        let mut number = |range: RangeInclusive<f64>, text: &str| -> Option<f64> {
            match text.parse::<f64>() {
                Ok(value) if range.contains(&value) => Some(value),
                _ => {
                    // f64's Display prints bounds as C's `%g` does: `8000`, `0.25`.
                    warnings.push(format!(
                        "{option}: '{text}' is not a number from {} to {}",
                        range.start(),
                        range.end()
                    ));
                    None
                }
            }
        };
        match option.as_str() {
            "--tempo" => options.tempo = number(TEMPO_RANGE, &value).or(options.tempo),
            "--sample-rate" => {
                if let Some(rate) = number(widened(&SAMPLE_RATES), &value) {
                    options.sample_rate = Some(rate as u32);
                }
            }
            "--period-size" => {
                if let Some(frames) = number(widened(&PERIODS), &value) {
                    options.period_size = Some(frames as u32);
                }
            }
            "--dpi-scale" => options.dpi_scale = number(DPI_SCALES, &value).or(options.dpi_scale),
            "--timesig" => match value.split_once('/') {
                None => warnings.push(format!(
                    "--timesig: '{value}' is not <numerator>/<denominator>"
                )),
                Some((numerator, denominator)) => {
                    let (Some(numerator), Some(denominator)) = (
                        number(SIGNATURE_TERMS, numerator),
                        number(SIGNATURE_TERMS, denominator),
                    ) else {
                        continue;
                    };
                    let whole = numerator.fract() == 0.0 && denominator.fract() == 0.0;
                    if whole && (denominator as u16).is_power_of_two() {
                        options.time_signature = Some((numerator as u16, denominator as u16));
                    } else {
                        warnings.push(format!(
                            "--timesig: '{value}' is not a whole number over a power of two"
                        ));
                    }
                }
            },
            "--audio-api" => options.audio_api = Some(value),
            "--input-device" => options.input_device = Some(value),
            "--output-device" => options.output_device = Some(value),
            "--midi-input" => options.midi_inputs.push(value),
            "--midi-output" => options.midi_outputs.push(value),
            "--report-param" => options.report_params.push(value),
            _ => {}
        }
    }
    (options, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn every_flag_is_read_in_both_forms() {
        let (options, warnings) = parse(&args(
            "--tempo 90 --timesig=3/4 --stopped --no-audio --sample-rate 44100 --period-size=128 \
             --audio-api coreaudio --input-device Mic --output-device=Speakers --midi-input A \
             --midi-input=B --midi-output C --dpi-scale 1.5 --report-param Gain \
             --report-param=Mix",
        ));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            options,
            LaunchOptions {
                tempo: Some(90.0),
                time_signature: Some((3, 4)),
                stopped: true,
                no_audio: true,
                sample_rate: Some(44_100),
                period_size: Some(128),
                audio_api: Some("coreaudio".into()),
                input_device: Some("Mic".into()),
                output_device: Some("Speakers".into()),
                midi_inputs: vec!["A".into(), "B".into()],
                midi_outputs: vec!["C".into()],
                dpi_scale: Some(1.5),
                report_params: vec!["Gain".into(), "Mix".into()],
                list_devices: false,
            }
        );
    }

    /// Each case: the arguments and the warning the wrapper's `parseLaunchOptions` gives.
    #[test]
    fn bad_values_are_ignored_with_the_wrappers_warnings() {
        let cases = [
            ("--tempo 0", "--tempo: '0' is not a number from 1 to 999"),
            (
                "--tempo fast",
                "--tempo: 'fast' is not a number from 1 to 999",
            ),
            (
                "--sample-rate 4000",
                "--sample-rate: '4000' is not a number from 8000 to 768000",
            ),
            (
                "--period-size 9000",
                "--period-size: '9000' is not a number from 16 to 8192",
            ),
            (
                "--dpi-scale 0.1",
                "--dpi-scale: '0.1' is not a number from 0.25 to 8",
            ),
            (
                "--timesig 4",
                "--timesig: '4' is not <numerator>/<denominator>",
            ),
            (
                "--timesig 5/6",
                "--timesig: '5/6' is not a whole number over a power of two",
            ),
            (
                "--timesig 2.5/4",
                "--timesig: '2.5/4' is not a whole number over a power of two",
            ),
            (
                "--timesig 3/0",
                "--timesig: '0' is not a number from 1 to 64",
            ),
            ("--tempo", "--tempo needs a value"),
            ("--tempo --stopped", "--tempo needs a value"),
        ];
        for (arguments, warning) in cases {
            let (options, warnings) = parse(&args(arguments));
            assert_eq!(warnings, vec![warning.to_string()], "{arguments}");
            assert_eq!(options.tempo, None, "{arguments}");
            assert_eq!(options.time_signature, None, "{arguments}");
        }
    }

    #[test]
    fn unknown_arguments_are_left_alone() {
        let (options, warnings) = parse(&args("-psn_0_12345 --verbose file.nova --tempo 120"));
        assert!(warnings.is_empty());
        assert_eq!(options.tempo, Some(120.0));
    }

    #[test]
    fn a_later_flag_wins_and_a_bad_one_keeps_the_earlier() {
        let (options, warnings) = parse(&args("--tempo 100 --tempo 140 --tempo 2000"));
        assert_eq!(options.tempo, Some(140.0));
        assert_eq!(warnings.len(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn jack_connections_pick_the_jack_api_and_a_client() {
        let (options, _) = parse(&args("--connect-jack-inputs --connect-jack-outputs=ardour"));
        assert_eq!(options.audio_api.as_deref(), Some("jack"));
        assert_eq!(options.input_device.as_deref(), Some("system"));
        assert_eq!(options.output_device.as_deref(), Some("ardour"));
    }
}
