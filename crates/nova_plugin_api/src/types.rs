use std::num::{NonZeroIsize, NonZeroU64, NonZeroUsize};

use crate::layout::{AmbisonicConfig, SpeakerMask};

/// A set of flags as a typed bitset. The bit values are Nova's own; each backend maps them
/// to its format's.
macro_rules! flag_set {
    (
        $(#[$meta:meta])*
        $name:ident { $($(#[$flag_meta:meta])* $flag:ident = $bit:expr),+ $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
        pub struct $name(u32);

        impl $name {
            $($(#[$flag_meta])* pub const $flag: Self = Self($bit);)+

            /// No flags.
            pub const fn empty() -> Self {
                Self(0)
            }

            /// Every flag this set defines.
            pub const fn all() -> Self {
                Self(0 $(| $bit)+)
            }

            /// Keeps only the bits this set defines.
            pub const fn from_bits_truncate(bits: u32) -> Self {
                Self(bits & Self::all().0)
            }

            /// The flags as Nova's bit values (not any format's).
            pub const fn bits(self) -> u32 {
                self.0
            }

            /// The flags of both sets.
            pub const fn union(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }

            /// Whether every flag of `other` is set.
            pub const fn contains(self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }

            /// Whether any flag of `other` is set.
            pub const fn intersects(self, other: Self) -> bool {
                self.0 & other.0 != 0
            }

            /// Whether no flag is set.
            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }
        }

        impl std::ops::BitOr for $name {
            type Output = Self;

            fn bitor(self, other: Self) -> Self {
                self.union(other)
            }
        }

        impl std::ops::BitOrAssign for $name {
            fn bitor_assign(&mut self, other: Self) {
                *self = self.union(other);
            }
        }
    };
}
pub(crate) use flag_set;

/// One audio port (bus) of the plugin, as it is now.
#[derive(Debug, Clone)]
pub struct AudioPortInfo {
    /// The port's stable ID, unique among the plugin's ports of the same direction.
    pub id: u32,
    /// The name hosts show for the bus.
    pub name: String,
    /// Whether it is the main port, and which sample sizes it takes.
    pub flags: AudioPortFlags,
    /// How many channels the port has now.
    pub channel_count: u32,
    /// What the channels mean: mono, stereo, a surround or an ambisonic layout.
    pub port_type: AudioPortType,
    /// The ID of the port of the other direction this one can share buffers with for
    /// in-place processing; `None` when it has no such partner.
    pub in_place_pair: Option<u32>,
    /// Whether formats with a per-bus on/off switch (VST3 `kDefaultActive`) start with this
    /// port on. CLAP has no such default: its ports start active.
    pub default_active: bool,
}

/// A layout a host asks one port to take (CLAP configurable-audio-ports, VST3
/// `setBusArrangements`, AU stream formats).
#[derive(Debug, Clone, Copy)]
pub struct AudioPortConfigRequest {
    /// True for an input port, false for an output port.
    pub is_input: bool,
    /// The port's index among the ports of its direction.
    pub port_index: u32,
    /// How many channels the host wants the port to have.
    pub channel_count: u32,
    /// The kind of layout the host wants; `speakers` or `ambisonic` narrow it.
    pub port_type: AudioPortType,
    /// For a surround request with a channel map, the speakers it names. Empty when the
    /// host gave no map.
    pub speakers: SpeakerMask,
    /// For an ambisonic request with details, its ordering and normalization. `None` when
    /// the host gave none.
    pub ambisonic: Option<AmbisonicConfig>,
}

/// One note (event) port of the plugin.
#[derive(Debug, Clone)]
pub struct NotePortInfo {
    /// The port's stable ID, unique among the plugin's note ports of the same direction.
    pub id: u32,
    /// Every dialect the port accepts (inputs) or may send (outputs).
    pub supported_dialects: NoteDialects,
    /// The one dialect the plugin would rather be sent: a single flag.
    pub preferred_dialect: NoteDialects,
    /// The name hosts show for the port.
    pub name: String,
    /// The MIDI channels (1 to 16) whose controllers the host may map to parameters: a
    /// VST3 event bus reports it as its channel count and gets controller proxies for each.
    /// CLAP and AU ports carry every channel regardless.
    pub midi_channels: u8,
}

flag_set! {
    /// The note and MIDI dialects a note port speaks.
    NoteDialects {
        /// Note events with IDs, per-note expressions and per-note modulation (CLAP notes,
        /// VST3 note events).
        NOTE = 1 << 0,
        /// MIDI 1.0 channel messages and SysEx.
        MIDI = 1 << 1,
        /// MIDI 1.0 in MPE layout (member channels per note).
        MIDI_MPE = 1 << 2,
        /// MIDI 2.0 as Universal MIDI Packets.
        MIDI2 = 1 << 3,
    }
}

flag_set! {
    /// What to watch a file descriptor for, and what the run loop reports when it is ready
    /// (Linux: CLAP posix-fd-support, VST3 `IRunLoop` event handlers).
    PosixFdFlags {
        /// Data can be read.
        READ = 1 << 0,
        /// Data can be written without blocking.
        WRITE = 1 << 1,
        /// The descriptor is in an error state (or hung up).
        ERROR = 1 << 2,
    }
}

/// What an audio port is and which sample sizes it takes (CLAP's audio port flags).
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioPortFlags {
    /// The main bus of its direction: the first port, and at most one per direction.
    pub is_main: bool,
    /// The port can be handed 64-bit buffers.
    pub supports_64bits: bool,
    /// The plugin would rather get 64-bit buffers than 32-bit ones.
    pub prefers_64bits: bool,
    /// Every port with this flag must be given the same sample size in a call.
    pub requires_common_sample_size: bool,
}

/// The kind of layout a port's channels form.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioPortType {
    /// Channels without a declared meaning.
    #[default]
    Unspecified,
    /// One channel.
    Mono,
    /// Two channels: left, then right.
    Stereo,
    /// Speakers at named positions ([`crate::layout`]).
    Surround,
    /// Ambisonic components ([`AmbisonicConfig`]).
    Ambisonic,
}

/// One parameter as hosts see it. Values are in the host's domain for the parameter
/// (what [`ParamValueEvent::value`] carries), not the plugin's plain values.
#[derive(Debug, Clone)]
pub struct ParamInfo {
    /// The stable ID hosts save automation under.
    pub id: u32,
    /// The name hosts show for the parameter.
    pub name: String,
    /// The group path, names separated by `/` ("Oscillator/Filter"): CLAP's module, VST3
    /// units, AU clumps.
    pub module: String,
    /// The value's unit as text ("dB", "Hz", "%"), empty for none. AU maps known units to
    /// its unit types.
    pub unit: String,
    /// The lowest value the host may send.
    pub min_value: f64,
    /// The highest value the host may send.
    pub max_value: f64,
    /// What a host resets the parameter to; within the range.
    pub default_value: f64,
    /// What the parameter is and what the host may do with it.
    pub flags: ParamFlags,
}

/// A parameter's properties. The first sixteen mirror CLAP's `clap_param_info_flags` one
/// for one; backends of other formats map the ones their format has.
#[derive(Debug, Clone, Copy, Default)]
pub struct ParamFlags {
    /// Whole-number values only.
    pub is_stepped: bool,
    /// The range wraps around (a phase, an angle).
    pub is_periodic: bool,
    /// Not shown to the user.
    pub is_hidden: bool,
    /// The plugin writes it and the host only reads it (a meter).
    pub is_readonly: bool,
    /// The plugin's bypass: hosts merge it with their own bypass control.
    pub is_bypass: bool,
    /// The host may record and play automation for it.
    pub is_automatable: bool,
    /// Automation may address one note by its ID ([`ParamValueEvent::note_id`]).
    pub is_automatable_per_note_id: bool,
    /// Automation may address one key ([`ParamValueEvent::key`]).
    pub is_automatable_per_key: bool,
    /// Automation may address one MIDI channel ([`ParamValueEvent::channel`]).
    pub is_automatable_per_channel: bool,
    /// Automation may address one note port ([`ParamValueEvent::port_index`]).
    pub is_automatable_per_port: bool,
    /// The host may send modulation offsets for it
    /// ([`ParamModEvent`](crate::ParamModEvent)); CLAP only.
    pub is_modulatable: bool,
    /// Modulation may address one note by its ID.
    pub is_modulatable_per_note_id: bool,
    /// Modulation may address one key.
    pub is_modulatable_per_key: bool,
    /// Modulation may address one MIDI channel.
    pub is_modulatable_per_channel: bool,
    /// Modulation may address one note port.
    pub is_modulatable_per_port: bool,
    /// A change only takes effect in `process`, so the host must keep processing (or
    /// call it once) after one.
    pub requires_process: bool,
    /// Each value is a named choice (VST3 `kIsList`, AU indexed parameters).
    pub is_enum: bool,
    /// Changing it changes other parameters (AU `IsGlobalMeta`, AAX).
    pub is_meta: bool,
    /// Displayed upside down: larger values lower on a meter or fader (AAX orientation).
    pub is_inverted: bool,
    /// Left out of hosts' generic editors.
    pub hide_in_generic_ui: bool,
    /// The host's range runs from the plugin's maximum to its minimum.
    pub is_reversed: bool,
}

/// A parameter set to a value, from the host or to it.
#[derive(Debug, Clone, Copy)]
pub struct ParamValueEvent {
    /// Sample offset within the block.
    pub time: u32,
    /// The parameter's stable ID ([`ParamInfo::id`]).
    pub param_id: u32,
    /// The value in the host's domain ([`ParamInfo::min_value`] to
    /// [`ParamInfo::max_value`]).
    pub value: f64,
    /// The note the value is for (per-note automation), or -1 for every note.
    pub note_id: i32,
    /// The note port, or -1 for every port.
    pub port_index: i16,
    /// The MIDI channel 0..=15, or -1 for every channel.
    pub channel: i16,
    /// The key 0..=127, or -1 for every key.
    pub key: i16,
}

/// A saved state: the plugin's own bytes, which each backend stores in its format's
/// container.
#[derive(Debug, Clone)]
pub struct State {
    /// Opaque to the host and the backend: the plugin defines and versions the encoding.
    pub bytes: Vec<u8>,
}

/// The windowing API and embedding mode a host offers an editor.
#[derive(Debug, Clone, Copy)]
pub struct GuiConfig {
    /// The windowing API of the window the editor embeds in, or floats on.
    pub api: GuiApi,
    /// The editor opens its own top-level window instead of embedding in the host's.
    pub is_floating: bool,
}

/// A platform's windowing API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiApi {
    /// macOS `NSView` (and iOS `UIView`).
    Cocoa,
    /// Windows `HWND`.
    Win32,
    /// X11 windows, embedded with XEmbed.
    X11,
    /// Floating editors only (CLAP's `wayland`): Wayland has no way to embed one program's
    /// surface in another's.
    Wayland,
}

/// An editor's size, in the unit the host works in
/// ([`GuiSizeUnit`](crate::GuiSizeUnit): logical points on macOS, physical pixels
/// elsewhere unless the host says otherwise).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuiSize {
    /// In the host's size unit.
    pub width: u32,
    /// In the host's size unit.
    pub height: u32,
}

/// How a host may resize the editor.
#[derive(Debug, Clone, Copy)]
pub struct GuiResizeHints {
    /// The host may change the width.
    pub can_resize_horizontally: bool,
    /// The host may change the height.
    pub can_resize_vertically: bool,
    /// Keep width : height at `aspect_ratio_width` : `aspect_ratio_height`.
    pub preserve_aspect_ratio: bool,
    /// The ratio's width term; read only with `preserve_aspect_ratio`.
    pub aspect_ratio_width: u32,
    /// The ratio's height term; read only with `preserve_aspect_ratio`.
    pub aspect_ratio_height: u32,
}

/// Toolkit-neutral host window handle passed to GUI backends.
#[derive(Debug, Clone, Copy)]
pub enum HostWindow {
    /// An `NSView *` (on iOS, a `UIView *`).
    Cocoa {
        /// The view's address; never null.
        ns_view: NonZeroUsize,
    },
    /// An `HWND`.
    Win32 {
        /// The handle's value; never null.
        hwnd: NonZeroIsize,
    },
    /// An X11 window ID.
    X11 {
        /// The window's XID; never 0.
        window: NonZeroU64,
    },
}

impl HostWindow {
    /// From an `NSView *` (on iOS, a `UIView *`); `None` for null.
    pub fn cocoa(ns_view: *mut std::ffi::c_void) -> Option<Self> {
        Some(Self::Cocoa {
            ns_view: NonZeroUsize::new(ns_view as usize)?,
        })
    }

    /// From an `HWND`; `None` for null.
    pub fn win32(hwnd: *mut std::ffi::c_void) -> Option<Self> {
        Some(Self::Win32 {
            hwnd: NonZeroIsize::new(hwnd as isize)?,
        })
    }

    /// From an X11 window ID; `None` for 0.
    pub fn x11(window: u64) -> Option<Self> {
        Some(Self::X11 {
            window: NonZeroU64::new(window)?,
        })
    }
}

/// Whether the host renders live or faster (or slower) than real time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRenderMode {
    /// In time with the audio device: `process` has a deadline to meet.
    Realtime,
    /// A bounce or export: time spent in `process` doesn't matter, so the plugin may
    /// trade speed for quality.
    Offline,
}
