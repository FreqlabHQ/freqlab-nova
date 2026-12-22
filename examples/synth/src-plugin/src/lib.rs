//! A small polyphonic subtractive synth. Each voice is an `Oscillator`, an `Adsr` and a
//! resonant `Svf` low-pass; `Polyphony` does the voice management (stealing, MPE, note
//! expressions, per-voice modulation, note ends).

nova::include_generated!();

use nova::plugin::dsp::{Adsr, Oscillator, Svf, SvfMode, Waveform, pitch::note_to_hz};
use nova::plugin::{Mpe, NoteStart, Polyphony, Voice};
use nova::prelude::{Block, Dsp, DspContext, Message, Smoother, Tail, db_to_gain, message_tag};
use nova_generated::choice::Wave;
use nova_generated::param_index as p;

/// The most voices the `voices` parameter can ask for.
pub const MAX_VOICES: usize = 16;
/// Editor → DSP: stop every voice now.
const PANIC: u32 = message_tag("panic");
/// DSP → editor: how many voices are sounding.
const VOICES: u32 = message_tag("voices");
/// A stolen voice fades out over this long instead of clicking.
const STEAL_FADE_MS: f32 = 3.0;
/// Output scale per voice, so a 16-note chord stays below full scale.
const VOICE_GAIN: f32 = 0.3;

/// What one note sounds like; copied whole when a stolen note fades out.
#[derive(Debug, Clone, Copy)]
struct Sound {
    osc: Oscillator,
    envelope: Adsr,
    filter: Svf,
    /// The cutoff and Q the filter was last set to, so it's recomputed only when one moves.
    filter_setting: (f32, f32),
    key: u8,
    velocity: f32,
}

impl Sound {
    fn silent() -> Self {
        Self {
            osc: Oscillator::new(Waveform::Saw),
            envelope: Adsr::default(),
            filter: Svf::default(),
            filter_setting: (f32::NAN, f32::NAN),
            key: 0,
            velocity: 0.0,
        }
    }

    /// Tunes the oscillator to `pitch` (a note number, fractions allowed). Once per span,
    /// not per sample: the conversion to Hz is a `powf`.
    fn set_pitch(&mut self, pitch: f32, sample_rate: f64) {
        self.osc.set_frequency(note_to_hz(pitch), sample_rate);
    }

    /// One sample, filtered and unfiltered.
    #[inline]
    fn tick(&mut self, cutoff: f32, q: f32, sample_rate: f64) -> (f32, f32) {
        if (cutoff, q) != self.filter_setting {
            self.filter.set(cutoff, q, sample_rate);
            self.filter_setting = (cutoff, q);
        }
        let amplitude = self.envelope.next_sample() * self.velocity * VOICE_GAIN;
        let raw = self.osc.next_sample();
        (
            self.filter.process_sample(raw, SvfMode::LowPass) * amplitude,
            raw * amplitude,
        )
    }
}

struct SynthVoice {
    sound: Sound,
    /// A note this voice was stolen from, fading out under the new one: `(sound, gain)`.
    fading: Option<(Sound, f32)>,
    /// This voice's polyphonic cutoff modulation, host units (0: follow the knob).
    cutoff_mod: f64,
}

impl Voice for SynthVoice {
    fn start(&mut self, note: NoteStart) {
        if note.stolen && self.sound.envelope.is_active() {
            self.fading = Some((self.sound, 1.0));
        }
        self.sound.filter.reset();
        self.sound.envelope.reset();
        self.sound.envelope.note_on();
        self.sound.key = note.key;
        self.sound.velocity = note.velocity;
        self.cutoff_mod = 0.0;
    }

    fn release(&mut self) {
        self.sound.envelope.note_off();
    }

    fn stop(&mut self) {
        self.sound.envelope.reset();
        self.fading = None;
    }

    fn is_finished(&self) -> bool {
        !self.sound.envelope.is_active() && self.fading.is_none()
    }

    fn modulate(&mut self, param: usize, amount: f64) {
        if param == p::CUTOFF {
            self.cutoff_mod = amount;
        }
    }
}

/// The plugin.
#[derive(Debug)]
pub struct NovaSynth {
    poly: Polyphony<SynthVoice>,
    /// Set by a panic message; handled at the start of the next block.
    panic: bool,
    /// Samples until the next voice-count message to the editor.
    report_in: i64,
    /// Release time in samples, for the tail reported to the host.
    release_samples: u32,
    /// The filtered voices and the unfiltered ones (the "Dry Out" bus), `max_block` long.
    wet: Vec<f32>,
    dry: Vec<f32>,
    /// The smoothed cutoff for each frame of the block.
    cutoffs: Vec<f32>,
    sample_rate: f64,
    /// The level as a linear gain, smoothed after the dB conversion.
    level: Smoother,
}

impl Dsp for NovaSynth {
    type Sample = f32;

    fn new(context: &DspContext, params: &[f32]) -> Self {
        let sr = context.sample_rate;
        let voices = (0..MAX_VOICES)
            .map(|_| SynthVoice {
                sound: Sound::silent(),
                fading: None,
                cutoff_mod: 0.0,
            })
            .collect();
        let mut poly = Polyphony::new(voices).with_mpe(Mpe::default());
        poly.set_limit(params[p::VOICES].round() as usize);
        Self {
            poly,
            panic: false,
            report_in: 0,
            release_samples: (f64::from(params[p::RELEASE]) * 0.001 * sr) as u32,
            wet: vec![0.0; context.max_block],
            dry: vec![0.0; context.max_block],
            cutoffs: vec![0.0; context.max_block],
            sample_rate: sr,
            level: Smoother::for_param(
                &nova_generated::PARAMS[p::LEVEL],
                db_to_gain(params[p::LEVEL]),
                sr,
            ),
        }
    }

    fn param_changed(&mut self, index: usize, value: f32) {
        if index == p::LEVEL {
            self.level.set_target(db_to_gain(value));
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        let sr = self.sample_rate;
        if std::mem::take(&mut self.panic) {
            // Stops every voice; the host hears their note ends at the start of this block.
            self.poly.reset();
        }
        let waveform = match block.choice::<Wave>(p::WAVE) {
            Wave::Sine => Waveform::Sine,
            Wave::Saw => Waveform::Saw,
            Wave::Square => Waveform::Square,
        };
        let (attack, decay, sustain, release) = (
            block.param(p::ATTACK),
            block.param(p::DECAY),
            block.param(p::SUSTAIN),
            block.param(p::RELEASE),
        );
        // Resonance 0..0.95 as the filter's Q: 0.5 (none) up to 10.
        let q = 1.0 / (2.0 - 2.0 * block.param(p::RESONANCE));
        self.poly.set_limit(block.int(p::VOICES).max(1) as usize);
        self.release_samples = (f64::from(release) * 0.001 * sr) as u32;

        let len = block.len().min(self.wet.len());
        let max_cutoff = (sr * 0.45) as f32;
        // Smoothed in the log domain (plugin.toml: taper = "log"), so sweeps move evenly
        // in octaves.
        block.fill_smoothed(p::CUTOFF, &mut self.cutoffs[..len]);
        for cutoff in &mut self.cutoffs[..len] {
            *cutoff = cutoff.min(max_cutoff);
        }
        let (wet, dry, cutoffs) = (&mut self.wet, &mut self.dry, &self.cutoffs);
        wet[..len].fill(0.0);
        dry[..len].fill(0.0);
        let fade_step = 1.0 / (STEAL_FADE_MS * 0.001 * sr as f32);
        let cutoff_spec = &nova_generated::PARAMS[p::CUTOFF];
        self.poly.process(
            block,
            |span, _block| {
                let range = span.range();
                span.for_each(|voice, expression, bend| {
                    voice.sound.osc.set_waveform(waveform);
                    voice
                        .sound
                        .envelope
                        .set(attack, decay, sustain, release, sr);
                    let pitch = voice.sound.key as f32 + bend + expression.tuning;
                    voice.sound.set_pitch(pitch, sr);
                    if let Some((sound, _)) = &mut voice.fading {
                        sound.set_pitch(sound.key as f32 + bend, sr);
                    }
                    let gain = expression.volume;
                    for frame in range.clone() {
                        let cutoff = if voice.cutoff_mod == 0.0 {
                            cutoffs[frame]
                        } else {
                            (cutoff_spec.offset_host(f64::from(cutoffs[frame]), voice.cutoff_mod)
                                as f32)
                                .min(max_cutoff)
                        };
                        let (filtered, raw) = voice.sound.tick(cutoff, q, sr);
                        wet[frame] += filtered * gain;
                        dry[frame] += raw * gain;
                        if let Some((sound, fade)) = &mut voice.fading {
                            *fade -= fade_step;
                            if *fade <= 0.0 {
                                voice.fading = None;
                            } else {
                                let (filtered, raw) = sound.tick(cutoffs[frame], q, sr);
                                wet[frame] += filtered * *fade;
                                dry[frame] += raw * *fade;
                            }
                        }
                    }
                });
            },
            // Other controllers aren't used by this example.
            |_event| {},
        );
        for frame in 0..len {
            let gain = self.level.next_value();
            self.wet[frame] *= gain;
            self.dry[frame] *= gain;
        }
        let wet = &self.wet[..len];
        block.for_each_channel(|_, channel| channel[..len].copy_from_slice(wet));
        // The extra "Dry Out" bus: the voices before the filter.
        for channel in 0..2 {
            if let Some(out) = block.aux_output_mut(nova_generated::bus::DRY, channel) {
                out[..len].copy_from_slice(&self.dry[..len]);
            }
        }
        // About 20 times a second, tell the editor how many voices are sounding.
        self.report_in -= len as i64;
        if self.report_in <= 0 {
            self.report_in = (sr * 0.05) as i64;
            let active = self.poly.active_count() as f32;
            block.send_to_editor(Message::new(VOICES, &[active]));
        }
    }

    /// The release (to about -80 dB) twice over, plus the steal fade, after the last
    /// note-off.
    fn tail(&self) -> Tail {
        let fade = (f64::from(STEAL_FADE_MS) * 0.001 * self.sample_rate) as u32;
        Tail::Samples(self.release_samples.saturating_mul(2).saturating_add(fade))
    }

    fn message(&mut self, message: Message) {
        if message.tag == PANIC {
            self.panic = true;
        }
    }

    fn voice_count(&self) -> Option<u32> {
        Some(self.poly.allocator().limit() as u32)
    }

    fn reset(&mut self) {
        self.poly.reset();
        self.level.snap_to_target();
    }
}

nova::export_plugin!(NovaSynth);
