//! The plugin author's side: the [`Dsp`] trait and what it is handed.
//!
//! [`Dsp`] is the one trait every plugin implements. Nova creates the DSP at each
//! activation with a [`DspContext`] and calls [`Dsp::process`] with a [`Block`] per stretch
//! of audio. The block carries the parameters, the events, the host [`Transport`], and
//! the queues the DSP answers through: [`Message`]s to the editor and the main thread,
//! note and MIDI output, and tasks for the background worker.

use crate::data::{Data, DataMap};

mod block;
mod host_lists;
mod message;
mod output;
mod param_state;
mod plugin_format;
mod transport;

pub use block::Block;
pub(crate) use block::{ActiveBuses, SysExIn, SysExSpan, fill_from_input};
pub use host_lists::{KeyName, RemotePage};
pub use message::{Message, message_tag};
pub(crate) use output::BlockOutput;
#[cfg(not(target_family = "wasm"))]
pub(crate) use output::{CiItem, ParamOutput, takes_notes};
pub use output::{DEFAULT_EVENT_CAPACITY, NoteEnd, SYSEX_POOL_BYTES};
pub use param_state::ParamState;
pub use plugin_format::PluginFormat;
pub use transport::{Chord, FrameRate, NoteModifier, PitchSet, Timecode, Transport};

/// Fixed for one activation. The DSP is created at activation and dropped at deactivation.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DspContext {
    /// The sample rate in Hz, as `f64` for the precision time computations need; convert
    /// where the DSP does `f32` math.
    pub sample_rate: f64,
    /// Largest block `process` will see.
    pub max_block: usize,
    /// Smallest block the host promised to send at activation; 1 when it promised nothing.
    /// Nova still splits blocks at parameter changes and events, so `process` can see
    /// shorter ones.
    pub min_block: usize,
    /// Channels of the main bus in every block (note effects get 2 silent ones).
    pub channels: usize,
    /// The main output layout the host chose. Fixed while active.
    pub layout: &'static crate::ChannelLayout,
    /// The main input layout (effects); `None` for instruments and note effects. Differs
    /// from `layout` only with `[audio] configs` (a mono → stereo widener, say).
    pub input_layout: Option<&'static crate::ChannelLayout>,
    /// Main input channels (0 without a main input). Read them with `Block::input`.
    pub input_channels: usize,
    /// plugin.toml `kind = "instrument"`: no main input, silence in the buffers.
    pub is_instrument: bool,
    /// The format the plugin runs in.
    pub plugin_format: PluginFormat,
}

/// The plugin's signal processing. Only [`new`](Dsp::new) and [`process`](Dsp::process)
/// are required; every other method and constant has a default that does nothing.
///
/// # Threads
///
/// Each method's documentation starts with the thread it runs on:
///
/// - `[audio-thread]`: the host's real-time thread. Don't allocate, lock, block or make
///   system calls. Debug builds check allocations with `nova_alloc_check` and abort on one
///   (set `NOVA_ALLOC_CHECK=report` to log instead).
/// - `[main-thread]`: the host's UI thread. It may allocate, but keep it short.
/// - `[background-thread]`: Nova's worker thread, one per plugin instance, for slow work
///   (loading files, building tables). It may allocate and block.
///
/// Methods that take `self` run on the DSP value, which lives on the audio thread
/// between activation and deactivation. Associated functions without `self` (such as
/// [`prepare_data`](Dsp::prepare_data)) never see the DSP; they exchange values with it
/// through Nova's queues.
///
/// # Example
///
/// A one-pole lowpass with a `cutoff` parameter in Hz. The coefficient is recomputed in
/// [`param_changed`](Dsp::param_changed) rather than in every block, and
/// [`reset`](Dsp::reset) clears the filter state:
///
/// ```
/// # mod nova_generated { pub mod param_index { pub const CUTOFF: usize = 0; } }
/// use nova_generated::param_index;
/// use nova_plugin::{Block, Dsp, DspContext};
///
/// struct Lowpass {
///     sample_rate: f64,
///     coefficient: f32,
///     state: Vec<f32>, // one per channel, allocated in `new`
/// }
///
/// impl Lowpass {
///     fn coefficient(cutoff: f32, sample_rate: f64) -> f32 {
///         (1.0 - (-std::f64::consts::TAU * f64::from(cutoff) / sample_rate).exp()) as f32
///     }
/// }
///
/// impl Dsp for Lowpass {
///     type Sample = f32;
///
///     fn new(context: &DspContext, params: &[f32]) -> Self {
///         Lowpass {
///             sample_rate: context.sample_rate,
///             coefficient: Self::coefficient(params[param_index::CUTOFF], context.sample_rate),
///             state: vec![0.0; context.channels],
///         }
///     }
///
///     fn param_changed(&mut self, index: usize, value: f32) {
///         if index == param_index::CUTOFF {
///             self.coefficient = Self::coefficient(value, self.sample_rate);
///         }
///     }
///
///     fn process(&mut self, block: &mut Block<'_>) {
///         let (coefficient, state) = (self.coefficient, &mut self.state);
///         block.for_each_channel(|channel, samples| {
///             let Some(y) = state.get_mut(channel) else { return };
///             for sample in samples {
///                 *y += coefficient * (*sample - *y);
///                 *sample = *y;
///             }
///         });
///     }
///
///     fn reset(&mut self) {
///         self.state.fill(0.0);
///     }
/// }
/// ```
pub trait Dsp: Send + 'static {
    // Required.

    /// The sample type the DSP processes in: `f32`, or `f64` for double precision. With
    /// `f64` the host is offered 64-bit buffers and 32-bit hosts are converted at the
    /// boundary.
    type Sample: crate::Sample;

    /// `[main-thread]` Creates the DSP at activation; allocate everything it needs here.
    /// `params` holds the current plain values, indexed by `nova_generated::param_index`.
    fn new(context: &DspContext, params: &[f32]) -> Self;

    /// `[audio-thread]` Processes one block in place. Effects receive the input in
    /// [`Block::channel_mut`]; instruments receive silence. Parameter values are constant
    /// within a block: Nova splits the host's block at automation points
    /// ([`Dsp::MIN_SEGMENT`] apart at least).
    fn process(&mut self, block: &mut Block<'_, Self::Sample>);

    // Constants: what Nova sets up for the plugin before any DSP exists.

    /// The shortest block Nova splits off for a parameter change (or mono modulation, or a
    /// mapped MIDI controller). The default, 32, is the usual control rate: a change lands
    /// at its sample when it is at least 32 samples after the last split, and otherwise at
    /// that earlier split, within about 0.7 ms at 48 kHz. Dense automation then costs at
    /// most `block / 32` extra `process` calls. A fixed block size stays deterministic;
    /// renders at different block sizes match only to within that window. Notes always
    /// arrive at their exact sample.
    ///
    /// Set `1` when a change must land on its exact sample (stepped mode switches,
    /// sequencer gates). `u32::MAX` turns splitting off: the last value in a block applies
    /// from its first sample, and output depends on the host's block size.
    const MIN_SEGMENT: u32 = 32;

    /// How many events a block holds: host note and MIDI events per segment, and each kind
    /// of output event (notes, note ends, SysEx, UMP, parameter outputs) per host block.
    /// Allocated once at activation; events past it are dropped and counted. At least 64;
    /// 1024 by default (enough for dense MIDI at any block size a host uses; raise it for
    /// a sequencer that fires whole patterns).
    const EVENT_CAPACITY: usize = DEFAULT_EVENT_CAPACITY;

    /// How `process` turns on the CPU's flush-to-zero mode when the host's audio thread
    /// runs without it: [`FlushToZero::Thread`](crate::FlushToZero::Thread) (the default)
    /// sets it once and leaves it on the audio thread; `PerCall` restores the host's mode
    /// after every call. Either way the DSP runs with denormals flushed.
    const FLUSH_TO_ZERO: crate::FlushToZero = crate::FlushToZero::Thread;

    /// The plugin drives hardware or another real-time device and can't render faster
    /// than real time: CLAP hosts are told through
    /// `render.has_hard_realtime_requirement`, so they don't bounce or freeze it offline.
    /// The other formats have no such flag.
    const HARD_REALTIME: bool = false;

    /// Compress the state chunk the host saves (zlib behind a versioned header; see
    /// `nova_params::state::compress`), for plugins whose plugin data is large (a pattern
    /// bank, a wavetable). Loading reads compressed and plain chunks alike, so this can be
    /// switched on later without breaking old sessions. Presets and exports stay JSON.
    /// Compressed or not, a state over 64 MiB as JSON fails the save
    /// (`nova_params::state::MAX_STATE_BYTES`).
    const COMPRESS_STATE: bool = false;

    /// [`Dsp::new`] and the DSP's drop must run on the host's main thread (they touch
    /// something only that thread may: a window system, a library with thread affinity).
    /// Format backends then move activation and deactivation to the main thread before
    /// calling them, where the format itself would allow another thread (an AU host may
    /// initialise a unit from any thread). False by default: most DSPs only allocate.
    const ACTIVATE_ON_MAIN_THREAD: bool = false;

    /// MIDI-CI answered by Nova for this plugin (discovery, profiles, process inquiry,
    /// endpoint inquiry, property exchange), or `None` (the default) to leave MIDI-CI
    /// SysEx to the DSP. Implement [`MidiCiHandler`](crate::midi::MidiCiHandler) for the
    /// DSP and set this to `Some(MidiCiSupport::new(config))`. With it, MIDI-CI messages
    /// addressed to the plugin are answered off the audio thread and don't reach
    /// [`Block::sysex`]; broadcasts are answered and reach it too (so a MIDI effect can
    /// pass them on), as do messages for other devices. Needs a MIDI output (`[midi]
    /// output`, or a note effect) for the replies. See [`crate::midi::MidiCi`].
    const MIDI_CI: Option<crate::midi::MidiCiSupport<Self>> = None;

    // Lifecycle.

    /// `[audio-thread]` Clears internal state (delay lines, envelopes) without
    /// reallocating. Called when the host resets the plugin (CLAP `reset`, VST3
    /// `setProcessing`, `AudioUnitReset`: a transport jump, say), after a loaded state (the
    /// default [`Dsp::state_loaded`]) and after a block whose output wasn't finite.
    fn reset(&mut self) {}

    /// `[audio-thread]` The host stopped calling `process` for now (CLAP
    /// `stop_processing`: transport stopped and the host put the plugin to sleep, or before
    /// deactivation). Free nothing here; `process` may resume without a new activation.
    /// Not every host calls it.
    fn stop_processing(&mut self) {}

    /// `[main-thread]` at activation, then `[audio-thread]` after every block: the latency
    /// in samples, reported to the host. If it later returns a different value, Nova asks
    /// the host to restart the plugin; the new value takes effect when the host reactivates
    /// it.
    fn latency(&self) -> u32 {
        0
    }

    /// `[audio-thread]` How long the plugin keeps sounding after its input goes silent (or,
    /// for an instrument, after the last note is released). Read after every block and
    /// reported to the host, which uses it to stop processing idle tracks and to size
    /// bounces.
    fn tail(&self) -> Tail {
        Tail::None
    }

    /// `[audio-thread]` How many voices may sound at once right now (a "voices" parameter,
    /// say), for CLAP voice-info. Read after every block. `None` reports the plugin.toml
    /// `[midi] voices` capacity.
    fn voice_count(&self) -> Option<u32> {
        None
    }

    // Parameters and state.

    /// `[audio-thread]` Parameter `index` (`param_index::*`) now has the plain `value`:
    /// called before the block in which the change takes effect, once per changed
    /// parameter, for automation, editor and host edits, the host's mono modulation and
    /// loaded states (after [`Dsp::state_loaded`]). Not called for the values [`Dsp::new`]
    /// received. Recompute coefficients here instead of comparing values in every
    /// `process`.
    fn param_changed(&mut self, index: usize, value: f32) {
        let _ = (index, value);
    }

    /// `[audio-thread]` Called at the first block after the host loaded a state (preset or
    /// session) while the plugin was active. `params` holds the loaded values. The default
    /// clears the old sound with [`Dsp::reset`], so a preset change doesn't carry the
    /// previous preset's delay lines and voices.
    fn state_loaded(&mut self, params: &[f32]) {
        let _ = params;
        self.reset();
    }

    /// `[any-thread]` The text for parameter `index` (`param_index::*`) at `plain`, for
    /// parameters marked `custom_text = true` in plugin.toml: notes as chord names, a time
    /// as bars and beats. `None` uses Nova's text. Hosts and the editor show it (a native
    /// editor may ask from a thread of its own); keep it short. The browser preview and the
    /// web build can't call it and show Nova's text.
    fn format_param(index: usize, plain: f64) -> Option<String> {
        let _ = (index, plain);
        None
    }

    /// `[any-thread]` Reads typed text back into a plain value for a `custom_text`
    /// parameter. `None` falls back to Nova's parser. The result is clamped and snapped to
    /// the parameter's range.
    fn parse_param(index: usize, text: &str) -> Option<f64> {
        let _ = (index, text);
        None
    }

    /// `[any-thread]` As [`Dsp::format_param`], with the plugin's current `state`: text
    /// that depends on other parameters or on the plugin data, such as a slot's control
    /// shown in the units of the effect in that slot. For `custom_text` parameters; `None`
    /// uses Nova's text. The default calls [`Dsp::format_param`].
    fn param_text(index: usize, plain: f64, state: &ParamState<'_>) -> Option<String> {
        let _ = state;
        Self::format_param(index, plain)
    }

    /// `[any-thread]` As [`Dsp::parse_param`], with the plugin's current `state`: reads
    /// back what [`Dsp::param_text`] writes, when that depends on other parameters or on
    /// the plugin data. `None` falls back to Nova's parser. The default calls
    /// [`Dsp::parse_param`].
    fn param_parse(index: usize, text: &str, state: &ParamState<'_>) -> Option<f64> {
        let _ = state;
        Self::parse_param(index, text)
    }

    /// `[main-thread]` The name hosts show for parameter `index` (`param_index::*`), from
    /// the plugin's current `state`: "FX 3 Delay Time" for a slot whose controls follow the
    /// effect in it. `None` keeps plugin.toml's name. Nova asks again after the plugin data
    /// changes (a session or preset load included), after the editor sets a parameter, and
    /// when the main-thread side asks
    /// ([`MainContext::refresh_host_info`](crate::MainContext::refresh_host_info)),
    /// and tells the host when a name changed, so the editor needn't be open. A name that
    /// follows a parameter the host automates changes at the next of these. A name the
    /// editor gives with `nova.param.rename` comes first.
    fn param_name(index: usize, state: &ParamState<'_>) -> Option<String> {
        let _ = (index, state);
        None
    }

    /// Whether [`Dsp::note_names`] names the keys hosts show, instead of plugin.toml's
    /// `[[note_name]]` alone.
    const NOTE_NAMES_FOLLOW_STATE: bool = false;

    /// `[main-thread]` The key names hosts show (a piano roll's or drum map's), from the
    /// plugin's current `state`: a sampler's pads named after their samples. Called only
    /// with [`Dsp::NOTE_NAMES_FOLLOW_STATE`]; `None` uses plugin.toml's `[[note_name]]`.
    /// Asked again when [`Dsp::param_name`] is, and the host is told when the names change.
    /// CLAP hosts show them, and VST3 hosts with the native VST3 backend (drum maps).
    fn note_names(state: &ParamState<'_>) -> Option<Vec<KeyName>> {
        let _ = state;
        None
    }

    /// Whether [`Dsp::remote_pages`] gives the controller pages, instead of plugin.toml's
    /// `[[remote_page]]` alone.
    const REMOTE_PAGES_FOLLOW_STATE: bool = false;

    /// `[main-thread]` The pages of controls hardware controllers show, from the plugin's
    /// current `state`: one page per effect in a chain, named after it. Called only with
    /// [`Dsp::REMOTE_PAGES_FOLLOW_STATE`]; `None` uses plugin.toml's `[[remote_page]]`.
    /// Asked again when [`Dsp::param_name`] is, and the host is told when the pages change.
    /// CLAP hosts show them.
    fn remote_pages(state: &ParamState<'_>) -> Option<Vec<RemotePage>> {
        let _ = state;
        None
    }

    /// `[main-thread]` Upgrades saved state from version `from` to `from + 1` (see
    /// plugin.toml `state.version`), for sessions and user presets saved by an older
    /// version. Version 0 is state that isn't a Nova chunk at all. `Err` refuses the
    /// state with a message for the log (`Err("...".into())`).
    ///
    /// # Errors
    ///
    /// A [`MigrationError`](nova_params::state::MigrationError) when `state` can't be
    /// upgraded from `from`; the load then fails and the plugin keeps the state it had.
    /// The default returns one for every version: a plugin without migrations reads only
    /// its current `state.version`.
    fn migrate_state(
        from: u32,
        state: &mut serde_json::Value,
    ) -> Result<(), nova_params::state::MigrationError> {
        nova_params::state::no_migrations(from, state)
    }

    // Plugin data and background tasks.

    /// `[main-thread]` or `[background-thread]` Builds what the audio thread needs from the
    /// plugin data (the JSON object the editor edits and the state saves): load a sample,
    /// build a wavetable, parse a scale. Called on the main thread at each activation (with
    /// that activation's sample rate; `None` while inactive), and on the background worker
    /// after a state load or an editor change, so a large file never blocks the editor.
    /// Return `None` when there's nothing for the audio thread.
    fn prepare_data(data: &DataMap, sample_rate: Option<f64>) -> Option<Data> {
        let _ = (data, sample_rate);
        None
    }

    /// `[audio-thread]` Receives what [`Dsp::prepare_data`] built, at the start of a
    /// block (and once on the main thread at activation, before the first block). Keep it,
    /// and return the value it replaces (or `data` itself to ignore it): Nova frees
    /// returned values on the main thread.
    fn receive_data(&mut self, data: Data) -> Option<Data> {
        Some(data)
    }

    /// `[background-thread]` Runs a task the DSP queued with [`Block::spawn_task`]: render
    /// an impulse response, analyse a buffer, load a file. The result, if any, arrives in
    /// [`Dsp::receive_data`] at a later block. Tasks run in order on one worker thread.
    fn run_task(task: Message, sample_rate: f64) -> Option<Data> {
        let _ = (task, sample_rate);
        None
    }

    // Messages from the editor.

    /// `[audio-thread]` A message the editor sent (`client.sendMessage(name, values)`),
    /// delivered at the start of a block, in order.
    fn message(&mut self, message: Message) {
        let _ = message;
    }

    /// `[audio-thread]` A binary message from the editor (`client.sendBytes(name, bytes)`,
    /// or `client.request(name, bytes)`, which waits for an answer), delivered at the
    /// start of a block. `tag` is [`message_tag`] of the name; `data` holds up to
    /// [`MAX_PAYLOAD_BYTES`](crate::MAX_PAYLOAD_BYTES). For a request
    /// ([`Reply::is_request`](crate::Reply::is_request)), write the answer to `reply`: the
    /// editor's promise resolves with it (empty bytes if nothing was written). Don't
    /// allocate: `reply` is preallocated. Messages of each kind (these, [`Dsp::message`])
    /// arrive in the order sent; the two kinds aren't ordered with each other.
    fn message_bytes(&mut self, tag: u32, data: &[u8], reply: &mut crate::Reply<'_>) {
        let _ = (tag, data, reply);
    }

    // The main thread and the editor.

    /// `[main-thread]` The plugin's main-thread side, if it has one: created once per
    /// plugin instance (at creation, before any activation), owned by Nova on the main
    /// thread and called there about 20 times a second
    /// ([`MainThread::idle`](crate::MainThread::idle)) for the instance's whole life,
    /// active or not, editor open or not. It needs no locks: only the main thread touches
    /// it, and it talks to the DSP through queues ([`MainContext`](crate::MainContext)).
    /// The web build and the offline runner don't call it.
    fn main_thread() -> Option<Box<dyn crate::MainThread>> {
        None
    }

    /// `[main-thread]` The plugin's own native editor, for plugin.toml `[ui] option =
    /// "native"` (the `native-editor` feature): created once per plugin instance, opened
    /// each time the host shows the editor. `None` (the default) leaves the host's generic
    /// controls. See [`crate::native_editor`]. Not on WebAssembly.
    #[cfg(all(feature = "native-editor", not(target_family = "wasm")))]
    fn editor() -> Option<Box<dyn crate::native_editor::Editor>> {
        None
    }

    // What a host displays.

    /// `[main-thread]` The plugin's response curve for a host's display: CLAP hosts draw
    /// the curves small in their mixers (the draft mini-curve display, with the gain
    /// reduction as an unspecified curve), AAX hosts on their EQ windows and control
    /// surfaces, and AU v2 hosts read the EQ curve as `FrequencyResponse`. Fill `y` with
    /// the response at each `x` (same length) for the parameter values `params` (plain, by
    /// index): [`CurveKind::Eq`] dB over Hz, [`CurveKind::Dynamics`] output dB over input
    /// dB, [`CurveKind::GainReduction`] dB of reduction over input dB. Return false (the
    /// default) for a curve the plugin doesn't draw, whatever the parameters: CLAP hosts
    /// are offered the curves that answer when the plugin loads. VST3 hosts don't ask.
    fn response_curve(kind: CurveKind, params: &[f32], x: &[f32], y: &mut [f32]) -> bool {
        let _ = (kind, params, x, y);
        false
    }
}

/// Which response curve a host asks for ([`Dsp::response_curve`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CurveKind {
    /// Frequency response: x in Hz, y in dB.
    Eq,
    /// Transfer curve: x input level in dB, y output level in dB.
    Dynamics,
    /// Gain reduction: x input level in dB, y reduction in dB.
    GainReduction,
}

impl CurveKind {
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn from_u32(kind: u32) -> Option<Self> {
        match kind {
            0 => Some(Self::Eq),
            1 => Some(Self::Dynamics),
            2 => Some(Self::GainReduction),
            _ => None,
        }
    }
}

/// [`Dsp::response_curve`] as a function pointer.
#[cfg(not(target_family = "wasm"))]
pub(crate) type ResponseCurveFn = fn(CurveKind, &[f32], &[f32], &mut [f32]) -> bool;

/// A choice parameter's generated enum (`nova_generated::choice::*`), for
/// [`Block::choice`].
pub trait ChoiceParam: Sized + Copy {
    /// The choice at `index` (the last one for an index past the end).
    fn from_index(index: usize) -> Self;

    /// The choice a plain parameter value stands for, as [`Dsp::param_changed`] and
    /// [`Dsp::new`] receive it.
    fn from_plain(value: f32) -> Self {
        Self::from_index(value.round().max(0.0) as usize)
    }
}

/// Tail length reported to the host (see [`Dsp::tail`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Tail {
    /// Silent as soon as the input is.
    None,
    /// Silent this many samples after the input is.
    Samples(u32),
    /// Never silent on its own (an oscillator, a self-oscillating filter, a tape loop).
    Infinite,
}

impl Tail {
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn frames(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Samples(samples) => samples,
            Self::Infinite => u32::MAX,
        }
    }
}

/// Calls `changed` for each value that differs from `seen`, and records it there: what
/// drives [`Dsp::param_changed`].
#[inline]
pub(crate) fn changed_params(
    seen: &mut [f32],
    values: &[f32],
    mut changed: impl FnMut(usize, f32),
) {
    for (index, (seen, value)) in seen.iter_mut().zip(values).enumerate() {
        if *seen != *value {
            *seen = *value;
            changed(index, *value);
        }
    }
}
