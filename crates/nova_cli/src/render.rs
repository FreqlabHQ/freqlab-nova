//! `nova render`: audio through the built CLAP plugin, offline, the same binary a DAW
//! loads. Effects take an audio file (any format `nova_audio_io` reads); instruments take
//! notes as JSON or a MIDI file. The result is a 32-bit float WAV.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nova_audio_io::{AudioFile, WavFormat};
use nova_graph::{Event, EventBuffer, EventKind, NoteTarget};
use nova_plugin_host::{
    ClapInstance, HostError, HostInfo, HostRequest, PluginFault, PresetLocation, ProcessStatus,
};
use serde::{Deserialize, Serialize};

use crate::errors::{CliError, CliResult, ErrorCode};

const BLOCK: usize = 512;
const DEFAULT_SAMPLE_RATE: u32 = 48_000;
/// The longest render: an hour, which is already gigabytes of audio in memory.
const MAX_SECONDS: f64 = 3600.0;

/// One note in a `--notes` file. Times in seconds.
#[derive(Debug, Deserialize)]
pub struct NoteSpec {
    /// When the note starts, from the start of the render: 0 to 3600.
    pub time: f64,
    /// The MIDI key, 0 to 127.
    pub key: i16,
    /// 0 to 1; 0.8 when left out.
    #[serde(default = "default_velocity")]
    pub velocity: f64,
    /// How long the note is held: 0 to 3600; 0.5 when left out.
    #[serde(default = "default_length")]
    pub length: f64,
}

impl NoteSpec {
    /// A note a plugin can be sent: a MIDI key, and times that are numbers inside the
    /// longest render.
    fn check(&self, index: usize) -> CliResult<()> {
        let problem = if !(0..=127).contains(&self.key) {
            Some(format!("key {} is not a MIDI key (0 to 127)", self.key))
        } else if !(self.time.is_finite() && (0.0..=MAX_SECONDS).contains(&self.time)) {
            Some(format!(
                "time {} is not between 0 and {MAX_SECONDS} seconds",
                self.time
            ))
        } else if !(self.length.is_finite() && (0.0..=MAX_SECONDS).contains(&self.length)) {
            Some(format!(
                "length {} is not between 0 and {MAX_SECONDS} seconds",
                self.length
            ))
        } else if !(self.velocity.is_finite() && (0.0..=1.0).contains(&self.velocity)) {
            Some(format!("velocity {} is not between 0 and 1", self.velocity))
        } else {
            None
        };
        match problem {
            Some(problem) => Err(CliError::new(
                ErrorCode::Usage,
                format!("--notes: note {}: {problem}", index + 1),
            )),
            None => Ok(()),
        }
    }
}

/// What `nova render` reports.
#[derive(Debug, Serialize)]
pub struct RenderReport {
    /// The WAV file written.
    pub out: PathBuf,
    /// Length in sample frames (the settling run before it isn't counted).
    pub frames: usize,
    /// In Hz: the input file's, else 48000.
    pub sample_rate: u32,
    /// The main output's channel count.
    pub channels: usize,
    /// The largest absolute sample, linear (1.0 is full scale).
    pub peak: f32,
    /// RMS over every sample of every channel, linear.
    pub rms: f64,
    /// The mean of every sample of every channel (DC offset), linear.
    pub dc: f64,
    /// Whether every output sample is a number.
    pub finite: bool,
    /// Read-only parameters (meters) the plugin reported, by key.
    pub outputs: BTreeMap<String, ReportedOutput>,
    /// Each `--param` as the plugin displays the value it took.
    pub params: BTreeMap<String, String>,
    /// Whether the CLAP bundle was rebuilt first.
    pub built: bool,
    /// Reasons the render may be silence that looks like a pass.
    pub warnings: Vec<String>,
    /// One line for the terminal.
    pub summary: String,
}

/// A read-only parameter's last value during the render.
#[derive(Debug, Serialize)]
pub struct ReportedOutput {
    /// The plain value.
    pub value: f64,
    /// The value as the plugin displays it; empty when it gives no text.
    pub text: String,
}

fn is_midi_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mid" | "midi" | "smf"
            )
        })
}

/// A MIDI file's notes: each note on paired with the next note off for its key and
/// channel. Notes left hanging get the default length.
fn notes_from_midi(file: &nova_midi::file::MidiFile) -> Vec<NoteSpec> {
    // Notes waiting for their note-off, per (channel, key), oldest first: a hostile file
    // with every note on one key stays linear.
    let mut open: std::collections::HashMap<(u8, u8), std::collections::VecDeque<(f64, f64)>> =
        std::collections::HashMap::new();
    let mut notes = Vec::new();
    for (time, [status, key, velocity]) in file.messages() {
        let channel = status & 0x0f;
        match status & 0xf0 {
            0x90 if velocity > 0 => open
                .entry((channel, key))
                .or_default()
                .push_back((time, nova_midi::message::unit_from_7bit(velocity))),
            0x80 | 0x90 => {
                if let Some((start, velocity)) = open
                    .get_mut(&(channel, key))
                    .and_then(|waiting| waiting.pop_front())
                {
                    notes.push(NoteSpec {
                        time: start,
                        key: i16::from(key),
                        velocity,
                        length: (time - start).max(0.0),
                    });
                }
            }
            _ => {}
        }
    }
    for ((_, key), waiting) in open {
        notes.extend(waiting.into_iter().map(|(time, velocity)| NoteSpec {
            time,
            key: i16::from(key),
            velocity,
            length: default_length(),
        }));
    }
    notes.sort_by(|a, b| a.time.total_cmp(&b.time));
    notes
}

fn default_velocity() -> f64 {
    0.8
}

fn default_length() -> f64 {
    0.5
}

/// What to render, and with which plugin.
#[derive(Debug)]
pub struct RenderRequest<'a> {
    /// The built `.clap` bundle.
    pub bundle: &'a Path,
    /// The plugin's CLAP ID within the bundle.
    pub plugin_id: &'a str,
    /// An audio file for the main input; `None` for silence.
    pub input: Option<&'a Path>,
    /// Notes to play: a MIDI file (`.mid`, `.midi`, `.smf`), else a JSON array of
    /// [`NoteSpec`]s.
    pub notes: Option<&'a Path>,
    /// Length in seconds, 0 to 3600; `None` for the input's length, else 4 seconds.
    pub seconds: Option<f64>,
    /// The WAV file to write (32-bit float).
    pub out: &'a Path,
    /// `key=value` settings, values as typed in a host ("2kHz", "-6 dB", "Warm").
    pub params: &'a [String],
    /// A factory preset (its file name, e.g. `01-warm-pad`) or a `.novapreset` file.
    pub preset: Option<&'a str>,
    /// Every parameter's key, ID and whether it is read-only, for `--param` and for
    /// reporting read-only outputs.
    pub param_keys: &'a [(String, u32, bool)],
    /// The longest `smoothing_ms` among the parameters, to size the warm-up.
    pub longest_smoothing_ms: f32,
}

/// Silence run (and discarded) after applying settings, so the render starts at the
/// requested sound: ten smoothing time constants (the smoothers land within -80 dB after
/// about nine), at least 200 ms, at most 10 s.
#[expect(
    clippy::manual_clamp,
    reason = "max and min drop a NaN; clamp would keep it"
)]
fn settle_seconds(longest_smoothing_ms: f32) -> f64 {
    (f64::from(longest_smoothing_ms) * 0.01).max(0.2).min(10.0)
}

fn failed(message: impl std::fmt::Display) -> CliError {
    CliError::new(ErrorCode::RenderFailed, message.to_string())
}

/// Why `--preset` didn't load: a preset the plugin refuses is none it has; a plugin that
/// can't load presets at all is the render's failure.
fn preset_error(preset: &str, error: HostError) -> CliError {
    match error {
        HostError::Refused(_) => CliError::new(
            ErrorCode::Usage,
            format!(
                "--preset {preset}: no such factory preset (a presets/*.json file name) or .novapreset file"
            ),
        ),
        HostError::InvalidArgument(_) => {
            CliError::new(ErrorCode::Usage, format!("--preset {preset}: {error}"))
        }
        error => failed(format!("--preset {preset}: {error}")),
    }
}

/// The loadable binary inside a `.clap` bundle (macOS) or the `.clap` itself.
pub fn binary_of(bundle: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        let stem = bundle.file_stem().unwrap_or_default();
        bundle.join("Contents").join("MacOS").join(stem)
    } else {
        bundle.to_path_buf()
    }
}

/// Loads the plugin, applies the preset and `--param` settings, runs silence until they
/// have settled, then renders `request` offline in 512-frame blocks and writes the WAV.
/// Holds the whole render in memory.
///
/// # Errors
///
/// - [`ErrorCode::BuildFailed`] when the bundle's binary doesn't exist.
/// - [`ErrorCode::Usage`] for `seconds` outside 0 to 3600, a note out of range, an
///   unknown preset, or a `--param` that isn't `key=value`, names no parameter or has a
///   value the plugin can't read.
/// - [`ErrorCode::Io`] when the notes file can't be read.
/// - [`ErrorCode::RenderFailed`] when the input or notes file doesn't parse, the plugin
///   doesn't load or activate, overruns a buffer or has no audio output, or the WAV
///   can't be written.
pub fn render(request: &RenderRequest<'_>) -> CliResult<RenderReport> {
    let binary = binary_of(request.bundle);
    if !binary.exists() {
        return Err(CliError::new(
            ErrorCode::BuildFailed,
            format!(
                "{} not found: run `nova build --target clap` (or render without --no-build)",
                binary.display()
            ),
        ));
    }
    if let Some(seconds) = request.seconds
        && !(seconds.is_finite() && (0.0..=MAX_SECONDS).contains(&seconds))
    {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!("--seconds {seconds}: give a number of seconds from 0 to {MAX_SECONDS}"),
        ));
    }
    let (input, sample_rate) = match request.input {
        Some(path) => {
            let file = nova_audio_io::load(path).map_err(failed)?;
            (Some(file.channels), file.sample_rate)
        }
        None => (None, DEFAULT_SAMPLE_RATE),
    };
    let notes: Vec<NoteSpec> = match request.notes {
        Some(path) if is_midi_file(path) => {
            let file = nova_midi::file::MidiFile::parse(&std::fs::read(path)?)
                .map_err(|error| failed(format!("{}: {error}", path.display())))?;
            notes_from_midi(&file)
        }
        Some(path) => serde_json::from_str(&std::fs::read_to_string(path)?)
            .map_err(|error| failed(format!("{}: {error}", path.display())))?,
        None => Vec::new(),
    };
    for (index, note) in notes.iter().enumerate() {
        note.check(index)?;
    }
    let input_frames = input
        .as_ref()
        .and_then(|channels| channels.first())
        .map(Vec::len);
    let total = match (request.seconds, input_frames) {
        (Some(seconds), _) => (seconds * sample_rate as f64) as usize,
        (None, Some(frames)) => frames,
        (None, None) => 4 * sample_rate as usize,
    };

    let mut plugin = ClapInstance::load(request.bundle, request.plugin_id, &HostInfo::default())
        .map_err(|error| failed(format!("{}: {error}", binary.display())))?;
    let mut processor = plugin
        .activate(f64::from(sample_rate), 1, BLOCK as u32)
        .map_err(failed)?;

    if let Some(preset) = request.preset {
        let loaded = if preset.ends_with(".novapreset") {
            plugin.load_preset(&PresetLocation::File(preset.into()), "")
        } else {
            plugin.load_preset(&PresetLocation::Plugin, preset)
        };
        loaded.map_err(|error| preset_error(preset, error))?;
    }
    // --param key=value: applied at the first sample, through the plugin's own parser.
    let mut settings = Vec::new();
    for setting in request.params {
        let Some((key, text)) = setting.split_once('=') else {
            return Err(CliError::new(
                ErrorCode::Usage,
                format!("--param {setting}: use key=value"),
            ));
        };
        let Some((_, id, _)) = request.param_keys.iter().find(|(k, _, _)| k == key.trim()) else {
            let keys: Vec<&str> = request
                .param_keys
                .iter()
                .map(|(key, _, _)| key.as_str())
                .collect();
            return Err(CliError::new(
                ErrorCode::Usage,
                format!(
                    "--param {setting}: no parameter {:?} (one of {})",
                    key.trim(),
                    keys.join(", ")
                ),
            ));
        };
        let Some(value) = plugin.text_to_param(*id, text.trim()) else {
            return Err(CliError::new(
                ErrorCode::Usage,
                format!(
                    "--param {setting}: the plugin can't read {:?} for {}",
                    text.trim(),
                    key.trim()
                ),
            ));
        };
        settings.push(EventKind::ParamValue {
            param_id: *id,
            note: NoteTarget::ALL,
            value,
        });
    }

    // Audio goes through the main ports; any others get silence and are not written.
    let main_channels = |input: bool| {
        plugin
            .audio_ports(input)
            .first()
            .map_or(0, |port| port.channels) as usize
    };
    let (in_channels, out_channels) = (main_channels(true), main_channels(false));
    let all_outputs: usize = plugin
        .audio_ports(false)
        .iter()
        .map(|port| port.channels as usize)
        .sum();
    // Notes as sample-timed on/off events, in time order.
    let mut events: Vec<(usize, EventKind)> = Vec::new();
    for (index, note) in notes.iter().enumerate() {
        let target = NoteTarget {
            note_id: index as i32,
            ..NoteTarget::key(note.key)
        };
        let on = (note.time * sample_rate as f64) as usize;
        let off = ((note.time + note.length) * sample_rate as f64) as usize;
        events.push((
            on,
            EventKind::NoteOn {
                note: target,
                velocity: note.velocity,
            },
        ));
        events.push((
            off.max(on + 1),
            EventKind::NoteOff {
                note: target,
                velocity: 0.0,
            },
        ));
    }
    events.sort_by_key(|(at, _)| *at);

    let mut run = Run {
        plugin: &mut plugin,
        events_in: EventBuffer::default(),
        events_out: EventBuffer::default(),
        block_output: vec![vec![0.0_f32; BLOCK]; all_outputs],
        outputs: BTreeMap::new(),
        non_finite_blocks: 0,
        dropped_events: 0,
        refused: false,
    };

    // Settings glide to their values: run silence first (see `settle_seconds`).
    if !settings.is_empty() || request.preset.is_some() {
        let silence = vec![vec![0.0_f32; BLOCK]; in_channels];
        for kind in settings.drain(..) {
            run.events_in.push(Event { time: 0, kind });
        }
        let settle = (settle_seconds(request.longest_smoothing_ms) * sample_rate as f64) as usize;
        for _ in 0..settle.div_ceil(BLOCK) {
            run.block(&mut processor, BLOCK, &silence)?;
        }
    }
    let mut output: Vec<Vec<f32>> = vec![Vec::with_capacity(total); out_channels];
    let mut block_input = vec![vec![0.0_f32; BLOCK]; in_channels];
    let mut start = 0;
    let mut next_event = 0;
    while start < total {
        let frames = BLOCK.min(total - start);
        for (channel, samples) in block_input.iter_mut().enumerate() {
            // A mono file feeds every input channel.
            let source = input
                .as_ref()
                .and_then(|channels| channels.get(channel).or_else(|| channels.first()));
            for (frame, sample) in samples[..frames].iter_mut().enumerate() {
                *sample = source
                    .and_then(|source| source.get(start + frame))
                    .copied()
                    .unwrap_or(0.0);
            }
        }
        while let Some((at, kind)) = events.get(next_event) {
            if *at >= start + frames {
                break;
            }
            run.events_in.push(Event {
                time: (at - start) as u32,
                kind: *kind,
            });
            next_event += 1;
        }
        run.block(&mut processor, frames, &block_input)?;
        for (target, channel) in output.iter_mut().zip(&run.block_output) {
            target.extend_from_slice(&channel[..frames]);
        }
        start += frames;
    }
    let Run {
        outputs,
        non_finite_blocks,
        dropped_events,
        refused,
        ..
    } = run;
    plugin.deactivate(processor).map_err(failed)?;
    if output.is_empty() {
        return Err(failed("the plugin has no audio output"));
    }
    let mut warnings = Vec::new();
    if non_finite_blocks > 0 {
        warnings.push(format!(
            "the plugin output NaN or infinite samples in {non_finite_blocks} block(s); those blocks were written as silence"
        ));
    }
    if dropped_events > 0 {
        warnings.push(format!(
            "{dropped_events} event(s) didn't fit in their block and were not sent"
        ));
    }
    if refused {
        warnings.push(
            "the plugin reported a processing error; the blocks it refused are silent".into(),
        );
    }
    let rendered = AudioFile {
        channels: output,
        sample_rate,
    };
    nova_audio_io::write_wav(request.out, &rendered, WavFormat::Float32).map_err(failed)?;
    let samples = || rendered.channels.iter().flatten().copied();
    let count = samples().count().max(1) as f64;
    let peak = samples().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    let rms = (samples().map(|s| f64::from(s) * f64::from(s)).sum::<f64>() / count).sqrt();
    let dc = samples().map(f64::from).sum::<f64>() / count;
    let reported = request
        .param_keys
        .iter()
        .filter(|(_, _, readonly)| *readonly)
        .filter_map(|(key, id, _)| {
            let value = *outputs.get(id)?;
            let text = plugin.param_to_text(*id, value).unwrap_or_default();
            Some((key.clone(), ReportedOutput { value, text }))
        })
        .collect();
    let applied = request
        .params
        .iter()
        .filter_map(|setting| setting.split_once('='))
        .filter_map(|(key, _)| {
            let (_, id, _) = request
                .param_keys
                .iter()
                .find(|(k, _, _)| k == key.trim())?;
            let value = plugin.param_value(*id)?;
            Some((
                key.trim().to_string(),
                plugin.param_to_text(*id, value).unwrap_or_default(),
            ))
        })
        .collect();
    Ok(RenderReport {
        out: request.out.to_path_buf(),
        frames: total,
        sample_rate,
        channels: rendered.channels.len(),
        peak,
        rms,
        dc,
        finite: non_finite_blocks == 0 && samples().all(f32::is_finite),
        outputs: reported,
        params: applied,
        built: false,
        warnings,
        summary: format!(
            "rendered {:.2} s to {} (peak {:.3})",
            total as f64 / sample_rate as f64,
            request.out.display(),
            peak
        ),
    })
}

/// One render's plugin, buffers and what the plugin reported along the way.
struct Run<'a> {
    plugin: &'a mut ClapInstance,
    /// The next block's events; emptied by [`Run::block`].
    events_in: EventBuffer,
    events_out: EventBuffer,
    /// The last block, every output port's channels in order.
    block_output: Vec<Vec<f32>>,
    /// Read-only parameters (meters) the plugin reported, latest value by ID.
    outputs: BTreeMap<u32, f64>,
    non_finite_blocks: u32,
    dropped_events: u32,
    /// The plugin returned an error from a block, or wouldn't start processing.
    refused: bool,
}

impl Run<'_> {
    /// Processes one block of `frames` frames with the queued events, then runs the
    /// plugin's main-thread work and collects what it reported.
    fn block(
        &mut self,
        processor: &mut nova_plugin_host::ClapProcessor,
        frames: usize,
        input: &[Vec<f32>],
    ) -> CliResult<()> {
        self.dropped_events += self.events_in.dropped();
        self.events_out.clear();
        // Every block reaches the plugin: its smoothers settle during the warm-up, and
        // the file holds what it does with silence, not the host's shortcut for a
        // sleeping plugin.
        processor.wake();
        let status = processor.process_block(
            frames,
            input,
            &mut self.block_output,
            (&self.events_in, &mut self.events_out),
            None,
        );
        self.events_in.clear();
        self.refused |= status == ProcessStatus::Error;
        for request in self.plugin.poll() {
            match request {
                HostRequest::ParamChanged { id, value } => {
                    self.outputs.insert(id, value);
                }
                HostRequest::Fault(PluginFault::NonFiniteOutput { blocks }) => {
                    self.non_finite_blocks += blocks;
                }
                HostRequest::Fault(fault @ PluginFault::BufferOverrun { .. }) => {
                    return Err(failed(fault.to_string()));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_plugin_without_preset_loading_fails_the_render_rather_than_the_preset() {
        use super::*;
        let refused = preset_error("Warm", HostError::Refused("preset-load.from_location"));
        assert_eq!(refused.code, ErrorCode::Usage);
        assert!(refused.message.contains("no such factory preset"));
        let unsupported = preset_error("Warm", HostError::Unsupported("clap.preset-load"));
        assert_eq!(unsupported.code, ErrorCode::RenderFailed);
        assert!(
            unsupported.message.contains("clap.preset-load"),
            "{}",
            unsupported.message
        );
    }

    #[test]
    fn midi_files_become_notes() {
        use nova_midi::file::{Division, MidiFile, TimedEvent, TrackEvent};
        let event = |tick, bytes| TimedEvent {
            tick,
            event: TrackEvent::Midi(bytes),
        };
        let file = MidiFile {
            format: 0,
            division: Division::Ppq(480),
            tracks: vec![vec![
                event(0, [0x90, 60, 127]),
                event(240, [0x90, 64, 64]),
                event(480, [0x80, 60, 0]),
                event(960, [0x90, 64, 0]),
                event(960, [0x90, 67, 100]),
            ]],
        };
        let notes = super::notes_from_midi(&file);
        let summary: Vec<(f64, i16, f64)> =
            notes.iter().map(|n| (n.time, n.key, n.length)).collect();
        // 120 BPM: a quarter is 0.5 s.
        assert_eq!(summary, [(0.0, 60, 0.5), (0.25, 64, 0.75), (1.0, 67, 0.5)]);
        assert_eq!(notes[0].velocity, 1.0);
        assert!(super::is_midi_file(std::path::Path::new("a/Song.MID")));
    }

    #[test]
    fn notes_a_plugin_cannot_be_sent_are_refused() {
        let note = |time: f64, key: i16, velocity: f64, length: f64| super::NoteSpec {
            time,
            key,
            velocity,
            length,
        };
        assert!(note(0.0, 60, 0.8, 0.5).check(0).is_ok());
        assert!(note(3600.0, 127, 1.0, 0.0).check(0).is_ok());
        for bad in [
            note(0.0, 128, 0.8, 0.5),
            note(0.0, -1, 0.8, 0.5),
            note(1e300, 60, 0.8, 0.5),
            note(f64::NAN, 60, 0.8, 0.5),
            note(-1.0, 60, 0.8, 0.5),
            note(0.0, 60, 0.8, f64::INFINITY),
            note(0.0, 60, 2.0, 0.5),
        ] {
            let error = bad.check(2).unwrap_err();
            assert_eq!(error.code, crate::errors::ErrorCode::Usage);
            assert!(
                error.message.starts_with("--notes: note 3: "),
                "{}",
                error.message
            );
        }
    }

    #[test]
    fn the_warm_up_covers_the_longest_smoothing() {
        assert_eq!(super::settle_seconds(0.0), 0.2);
        assert_eq!(super::settle_seconds(20.0), 0.2);
        assert!((super::settle_seconds(100.0) - 1.0).abs() < 1e-9);
        assert_eq!(super::settle_seconds(f32::NAN), 0.2);
        assert_eq!(super::settle_seconds(1e6), 10.0);
    }
}
