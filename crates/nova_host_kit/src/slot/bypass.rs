//! Bypass, standby and the dry/wet mix.
//!
//! Bypassing a plugin releases the notes it holds (see `notes`), and one that rings on
//! (see `tails`) is heard out first: an effect's input is cut and the dry signal passes
//! through the mix at full level beside what the plugin still plays; an instrument plays
//! its releases and starts no new note. Once the ring is over the chain is bypassed as any
//! other. A plugin with no tail, or an effect without a dry mix, is bypassed at once.

use super::Slot;
use super::tails::{Ringing, ring_of};
use crate::matrix::ChannelMatrix;

/// A bypassed plugin heard out.
pub(super) struct BypassRing {
    ringing: Ringing,
    /// The ring is over and the chain bypassed.
    over: bool,
}

impl Slot {
    /// Bypasses the hosted plugin (channel `n` to `n`, crossfaded by the graph), once its
    /// tail is heard out. The dry signal goes around the plugin and its channel mapping
    /// only: the output policy still runs on it, so bypassing never skips a product's
    /// limiter.
    pub fn set_bypassed(&mut self, bypassed: bool) {
        self.bypassed = bypassed;
        self.apply_bypass();
    }

    /// Puts the slot in standby or takes it out: the chain is bypassed as by
    /// [`set_bypassed`](Self::set_bypassed), so an effect passes its input through dry and
    /// an instrument (no input) is silent, while the plugin stays loaded for the user to
    /// stay with it.
    pub fn set_standby(&mut self, standby: bool) {
        self.standby = standby;
        self.apply_bypass();
    }

    /// Whether the slot is in standby (see [`set_standby`](Self::set_standby)).
    pub fn is_standby(&self) -> bool {
        self.standby
    }

    pub(super) fn chain_bypassed(&self) -> bool {
        self.bypassed || self.standby
    }

    /// Whether a bypassed plugin's tail is still being heard out.
    pub fn is_ringing_out(&self) -> bool {
        self.bypass_ring.as_ref().is_some_and(|ring| !ring.over)
    }

    fn apply_bypass(&mut self) {
        let bypassed = self.chain_bypassed();
        if bypassed {
            if self.bypass_ring.is_some() {
                return;
            }
            if let Some(ringing) = self.bypass_ring_for() {
                self.bypass_ring = Some(BypassRing {
                    ringing,
                    over: false,
                });
                // No new note while it is heard out.
                self.with_note_gate(super::notes::NoteGateHandle::close);
                self.push_matrices();
                self.push_mix();
                return;
            }
            if !self.chain_is_bypassed() {
                // Heard in the graph's fade-out: no note is left held for when it is back.
                self.with_note_gate(super::notes::NoteGateHandle::release);
            }
        } else if self.bypass_ring.take().is_some() {
            self.with_note_gate(super::notes::NoteGateHandle::open);
            self.push_matrices();
            self.push_mix();
        }
        self.bypass_chain(bypassed);
    }

    /// Calls `f` with the running chain's note gate, if it has one.
    fn with_note_gate(&self, f: impl FnOnce(&super::notes::NoteGateHandle)) {
        if let Some(gate) = self
            .active
            .as_ref()
            .and_then(|active| active.chain.as_ref())
            .and_then(super::Chain::note_gate)
        {
            f(gate);
        }
    }

    /// Whether the running chain's plugin is bypassed already.
    fn chain_is_bypassed(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active
                .chain
                .as_ref()
                .is_some_and(|chain| active.graph.is_bypassed(chain.plugin()))
        })
    }

    /// Bypasses every node of the chain but the output policy's and the note gate's, or
    /// none.
    fn bypass_chain(&self, bypassed: bool) {
        if let Some(active) = &self.active
            && let Some(chain) = &active.chain
        {
            for node in chain.bypassable() {
                active.graph.set_bypassed(node, bypassed);
            }
        }
    }

    /// How a plugin being bypassed is heard out, when it rings on and isn't bypassed
    /// already: an effect (its chain cuts its input and has the dry mix), or an instrument
    /// (no main input: its releases play as the ring); `None` to bypass it at once.
    fn bypass_ring_for(&self) -> Option<Ringing> {
        let active = self.active.as_ref()?;
        let chain = active.chain.as_ref()?;
        let current = self.current.as_ref()?;
        let effect = chain.input.is_some() && chain.mix.is_some();
        let instrument = chain.input.is_none() && chain.notes.is_some();
        if !(effect || instrument)
            || self.crash.is_some()
            || active.graph.is_bypassed(chain.plugin())
        {
            return None;
        }
        let ring = ring_of(&current.plugin, active.sample_rate)?;
        Some(Ringing::start(ring, &chain.quiet))
    }

    /// Bypasses the chain once a bypassed plugin's ring is over (main thread, each poll).
    pub(super) fn finish_bypass_ring(&mut self) {
        let Some(ring) = self.bypass_ring.as_ref().filter(|ring| !ring.over) else {
            return;
        };
        let Some(active) = self.active.as_ref() else {
            return;
        };
        let Some(chain) = active.chain.as_ref() else {
            return;
        };
        if ring.ringing.is_over(&chain.quiet, active.sample_rate) {
            // Bypassed, the plugin passes its events through as any bypassed one does.
            if let Some(gate) = chain.note_gate() {
                gate.open();
            }
            self.bypass_chain(true);
            if let Some(ring) = &mut self.bypass_ring {
                ring.over = true;
            }
        }
    }

    /// The matrix in front of the plugin as it runs: silence while a bypassed plugin is
    /// heard out, else the user's or the default.
    pub(super) fn input_matrix_now(&self, shape: (usize, usize)) -> Option<ChannelMatrix> {
        if self.bypass_ring.is_some() {
            return ChannelMatrix::zeros(shape.0, shape.1).ok();
        }
        self.input_matrix()
    }

    /// Mixes the plugin's main output with its dry main input: 1 is the plugin alone, 0 the
    /// input alone. The dry signal is delayed by the plugin's latency, so the two add up
    /// without combing; gains glide. Bypassed, the chain passes its input whatever the mix,
    /// and the output policy still runs after it. An instrument (no main input) ignores it.
    pub fn set_mix(&mut self, mix: f32) {
        self.mix = if mix.is_finite() {
            mix.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.push_mix();
    }

    /// The mix (see [`set_mix`](Self::set_mix)).
    pub fn mix(&self) -> f32 {
        self.mix
    }

    /// Sends the mix in use to the running chain's mix node.
    fn push_mix(&self) {
        if let Some(handle) = self
            .active
            .as_ref()
            .and_then(|active| active.chain.as_ref())
            .and_then(|chain| chain.mix.as_ref())
            && let Some(matrix) = self.mix_matrix()
            && let Err(error) = handle.set(&matrix)
        {
            log::warn!("slot: the mix is unchanged: {error}");
        }
    }

    /// The mix as a matrix: every output channel (the plugin's, at `mix`) and then the
    /// main input's channels (to the main output as the default mix maps them, at
    /// `1 - mix`, or at 1 while a bypassed plugin is heard out) in; the outputs out. `None`
    /// without a main input or output.
    pub(super) fn mix_matrix(&self) -> Option<ChannelMatrix> {
        let (main_in, main_out) = (self.config.inputs.first()?, self.config.outputs.first()?);
        if main_in.channels == 0 || main_out.channels == 0 {
            return None;
        }
        let dry_gain = if self.bypass_ring.is_some() {
            1.0
        } else {
            1.0 - self.mix
        };
        let wet = self.config.output_channels() as usize;
        let dry = ChannelMatrix::adapt_shape(main_in, main_out).ok()?;
        let mut matrix = ChannelMatrix::zeros(wet + dry.inputs(), wet).ok()?;
        for channel in 0..wet {
            matrix.set(channel, channel, self.mix).ok()?;
        }
        for input in 0..dry.inputs() {
            for output in 0..dry.outputs() {
                let gain = dry.gain(input, output) * dry_gain;
                matrix.set(wet + input, output, gain).ok()?;
            }
        }
        Some(matrix)
    }
}
