//! A sampler: sounds loaded from files, mapped across keys and velocities, played by a
//! fixed set of voices.

use crate::error::AudioIoError;
use std::path::Path;
use std::sync::Arc;

use nova_dsp::{Adsr, Interpolation, Loop, SamplePlayer};

use crate::metadata::DEFAULT_ROOT_KEY;
use crate::{AudioFile, LoopKind, Metadata};

/// Most output channels [`Sampler::render_adding`] fills.
const MAX_OUTPUTS: usize = 64;

/// The largest gain or cut, in decibels, taken from a file's instrument metadata.
const MAX_FILE_GAIN_DB: i16 = 48;

/// A sample, the keys and velocities it answers, and how it plays. The audio is shared
/// (`Arc`): cloning a sound doesn't copy it.
#[derive(Debug, Clone)]
pub struct SamplerSound {
    audio: Arc<AudioFile>,
    root_key: f32,
    keys: (u8, u8),
    velocities: (u8, u8),
    /// Linear gain.
    gain: f32,
    looping: Option<Loop>,
    /// Attack, decay, sustain level, release (ms, ms, 0..=1, ms).
    envelope: (f32, f32, f32, f32),
}

impl SamplerSound {
    /// `audio` playing at its own pitch on `root_key`, answering every key and velocity,
    /// with no loop and a short envelope (1 ms attack, full sustain, 50 ms release).
    pub fn new(audio: AudioFile, root_key: u8) -> Self {
        Self {
            audio: Arc::new(audio),
            root_key: f32::from(root_key.min(127)),
            keys: (0, 127),
            velocities: (0, 127),
            gain: 1.0,
            looping: None,
            envelope: (1.0, 0.0, 1.0, 50.0),
        }
    }

    /// Loads `path` whole ([`crate::load()`]) and takes what its metadata says: the root
    /// key and fine tuning (default key 60), the first forward loop, the key and velocity
    /// ranges and gain ([`crate::Instrument`]). Not real-time safe.
    ///
    /// # Errors
    ///
    /// As [`crate::load()`]: the file can't be read or decoded, or holds more than
    /// [`crate::MAX_SAMPLES`]. Damaged metadata is not an error.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, AudioIoError> {
        let path = path.as_ref();
        let audio = crate::load(path)?;
        let metadata = crate::read_metadata(path)?;
        Ok(Self::with_metadata(audio, &metadata))
    }

    /// [`new`](Self::new) set up from `metadata`, as [`from_file`](Self::from_file) does.
    pub fn with_metadata(audio: AudioFile, metadata: &Metadata) -> Self {
        let mut sound = Self::new(audio, metadata.root_key.unwrap_or(DEFAULT_ROOT_KEY));
        // The sample sounds `fine_tune_cents` above its root key (smpl, INST).
        sound.root_key += metadata.fine_tune_cents / 100.0;
        if let Some(instrument) = metadata.instrument {
            // A file can claim any 16-bit gain; past this range it is damage, not a level.
            let gain_db = instrument
                .gain_db
                .clamp(-MAX_FILE_GAIN_DB, MAX_FILE_GAIN_DB);
            sound = sound
                .with_keys(instrument.low_note, instrument.high_note)
                .with_velocities(instrument.low_velocity, instrument.high_velocity)
                .with_gain(10f32.powf(f32::from(gain_db) / 20.0));
        }
        if let Some(found) = metadata
            .loops
            .iter()
            .find(|sample_loop| sample_loop.kind == LoopKind::Forward)
        {
            let clamp = |frame: u64| usize::try_from(frame).unwrap_or(usize::MAX);
            sound = sound.with_loop(Some((clamp(found.start), clamp(found.end))), 0);
        }
        sound
    }

    /// Answers keys `low..=high` only.
    pub fn with_keys(mut self, low: u8, high: u8) -> Self {
        self.keys = (low.min(high), high.max(low));
        self
    }

    /// Answers velocities `low..=high` (MIDI 0..=127) only: velocity layers.
    pub fn with_velocities(mut self, low: u8, high: u8) -> Self {
        self.velocities = (low.min(high), high.max(low));
        self
    }

    /// Loops `start..end` (frames) while the note sounds, release included, with a
    /// crossfade of `crossfade` frames; `None` plays the sample once.
    pub fn with_loop(mut self, looping: Option<(usize, usize)>, crossfade: usize) -> Self {
        self.looping = looping
            .filter(|(start, end)| end > start)
            .map(|(start, end)| Loop {
                start,
                end,
                crossfade,
            });
        self
    }

    /// Attack, decay and release in milliseconds, sustain 0..=1.
    pub fn with_envelope(
        mut self,
        attack_ms: f32,
        decay_ms: f32,
        sustain: f32,
        release_ms: f32,
    ) -> Self {
        self.envelope = (attack_ms, decay_ms, sustain, release_ms);
        self
    }

    /// Linear gain. A value that isn't finite leaves the gain as it was.
    pub fn with_gain(mut self, gain: f32) -> Self {
        if gain.is_finite() {
            self.gain = gain;
        }
        self
    }

    /// The decoded audio, shared with every voice playing it.
    pub fn audio(&self) -> &AudioFile {
        &self.audio
    }

    /// True if this sound plays for `note` at MIDI `velocity`.
    pub fn applies_to(&self, note: u8, velocity: u8) -> bool {
        (self.keys.0..=self.keys.1).contains(&note)
            && (self.velocities.0..=self.velocities.1).contains(&velocity)
    }
}

#[derive(Debug, Clone)]
struct Voice {
    player: SamplePlayer,
    envelope: Adsr,
    sound: usize,
    note: u8,
    gain: f32,
    /// When the voice started (for stealing the oldest).
    started: u64,
    held: bool,
}

/// Plays [`SamplerSound`]s with a fixed number of voices. `note_on`, `note_off`,
/// `set_pitch_bend` and `render_adding` are real-time safe (no allocation, locking or I/O);
/// building it and `set_sample_rate` aren't.
///
/// A note starts one voice for every sound that applies to it (layers); with no free
/// voice the oldest is taken. Voices play the sample at the note's pitch relative to the
/// sound's root key (and its sample rate relative to the output's), shaped by the
/// sound's envelope and scaled by velocity.
#[derive(Debug, Clone)]
pub struct Sampler {
    sounds: Vec<SamplerSound>,
    voices: Vec<Voice>,
    sample_rate: f64,
    bend_semitones: f32,
    clock: u64,
    frame: Vec<f32>,
}

impl Sampler {
    /// `voices` voices (at least one) playing `sounds` at `sample_rate`, with Hermite
    /// interpolation.
    pub fn new(sounds: Vec<SamplerSound>, voices: usize, sample_rate: f64) -> Self {
        Self::with_interpolation(sounds, voices, sample_rate, Interpolation::Hermite)
    }

    /// [`new`](Self::new) with another interpolation (sinc for the cleanest
    /// transposition, linear for the cheapest).
    pub fn with_interpolation(
        sounds: Vec<SamplerSound>,
        voices: usize,
        sample_rate: f64,
        interpolation: Interpolation,
    ) -> Self {
        let voice = Voice {
            player: SamplePlayer::new(interpolation),
            envelope: Adsr::default(),
            sound: 0,
            note: 0,
            gain: 0.0,
            started: 0,
            held: false,
        };
        let mut sampler = Self {
            sounds,
            voices: vec![voice; voices.max(1)],
            sample_rate,
            bend_semitones: 0.0,
            clock: 0,
            frame: vec![0.0; MAX_OUTPUTS],
        };
        sampler.set_sample_rate(sample_rate);
        sampler
    }

    /// The output rate. Stops every voice.
    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        self.sample_rate = sample_rate.max(1.0);
        for voice in &mut self.voices {
            voice.player.stop();
            voice.envelope.reset();
        }
    }

    /// The sounds, in the order they were added.
    pub fn sounds(&self) -> &[SamplerSound] {
        &self.sounds
    }

    /// Voices sounding (held or releasing). `[audio-thread]`
    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|voice| is_active(voice)).count()
    }

    /// Starts `note` at MIDI `velocity` (1..=127; 0 is a note-off). `[audio-thread]`
    pub fn note_on(&mut self, note: u8, velocity: u8) {
        if velocity == 0 {
            self.note_off(note);
            return;
        }
        for index in 0..self.sounds.len() {
            if !self.sounds[index].applies_to(note, velocity) {
                continue;
            }
            let slot = self
                .voices
                .iter()
                .position(|voice| !is_active(voice))
                .unwrap_or_else(|| {
                    (0..self.voices.len())
                        .min_by_key(|&v| self.voices[v].started)
                        .unwrap_or(0)
                });
            self.clock += 1;
            let sound = &self.sounds[index];
            let (attack, decay, sustain, release) = sound.envelope;
            let ratio = self.ratio(sound, note);
            let voice = &mut self.voices[slot];
            voice.sound = index;
            voice.note = note;
            voice.gain = sound.gain * f32::from(velocity.min(127)) / 127.0;
            voice.started = self.clock;
            voice.held = true;
            voice.player.set_loop(sound.looping);
            voice.player.set_ratio(ratio);
            voice.player.start(0.0);
            voice
                .envelope
                .set(attack, decay, sustain, release, self.sample_rate);
            voice.envelope.reset();
            voice.envelope.note_on();
        }
    }

    /// Releases every voice playing `note`. `[audio-thread]`
    pub fn note_off(&mut self, note: u8) {
        for voice in &mut self.voices {
            if voice.held && voice.note == note {
                voice.held = false;
                voice.envelope.note_off();
            }
        }
    }

    /// Releases every voice. `[audio-thread]`
    pub fn all_notes_off(&mut self) {
        for voice in &mut self.voices {
            voice.held = false;
            voice.envelope.note_off();
        }
    }

    /// Transposes every voice by `semitones` (pitch bend). `[audio-thread]`
    pub fn set_pitch_bend(&mut self, semitones: f32) {
        self.bend_semitones = semitones;
        // An idle voice's `sound` is stale (or, with no sounds loaded, names nothing);
        // `note_on` sets the ratio afresh when the voice next starts.
        for index in 0..self.voices.len() {
            let voice = &self.voices[index];
            if !is_active(voice) {
                continue;
            }
            let ratio = self.ratio(&self.sounds[voice.sound], voice.note);
            self.voices[index].player.set_ratio(ratio);
        }
    }

    fn ratio(&self, sound: &SamplerSound, note: u8) -> f32 {
        SamplePlayer::pitch_ratio(
            f32::from(note) + self.bend_semitones,
            sound.root_key,
            f64::from(sound.audio.sample_rate),
            self.sample_rate,
        )
    }

    /// Adds the voices into `out` (one buffer per channel, as many frames as the shortest
    /// holds; up to 64 channels). A mono sound fills every channel. `[audio-thread]`
    pub fn render_adding<C: AsMut<[f32]>>(&mut self, out: &mut [C]) {
        let frames = out
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let outputs = out.len().min(MAX_OUTPUTS);
        let frame = &mut self.frame[..outputs];
        for voice in &mut self.voices {
            if !is_active(voice) {
                continue;
            }
            let source = &self.sounds[voice.sound].audio.channels;
            for n in 0..frames {
                if !voice.player.next_frame(source, frame) {
                    voice.envelope.reset();
                    break;
                }
                let level = voice.envelope.next_sample() * voice.gain;
                for (channel, sample) in out.iter_mut().zip(frame.iter()) {
                    channel.as_mut()[n] += sample * level;
                }
                if !voice.envelope.is_active() {
                    voice.player.stop();
                    break;
                }
            }
        }
    }
}

fn is_active(voice: &Voice) -> bool {
    voice.player.is_playing() && voice.envelope.is_active()
}
