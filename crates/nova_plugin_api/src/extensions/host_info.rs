use crate::layout::{AmbisonicConfig, SpeakerMask};

/// The host's automation mode for this instance (VST3 `IAutomationState`; CLAP has no
/// such mode). Neither flag set: automation is off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostAutomationState {
    /// The host plays automation back.
    pub read: bool,
    /// The host records automation (parameter edits become automation).
    pub write: bool,
}

/// The host's automation mode changed.
pub trait PluginAutomationStateExtension: Send + Sync + 'static {
    /// `[main-thread]`
    fn set_automation_state(&self, state: HostAutomationState);
}

/// The host says the track changed (CLAP track-info, VST3 `IInfoListener`, AU
/// `ContextName`).
pub trait PluginTrackInfoExtension: Send + Sync + 'static {
    /// Re-read it with `HostGui::track_info`. `[main-thread]`
    fn changed(&self);
}

/// The host's track.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackInfo {
    /// The track's name as the host shows it.
    pub name: Option<String>,
    /// RGBA.
    pub color: Option<[u8; 4]>,
    /// The track's audio channel count.
    pub channel_count: Option<i32>,
    /// A return (effect send) track.
    pub is_return: bool,
    /// A bus or group track.
    pub is_bus: bool,
    /// The master track.
    pub is_master: bool,
    /// The track's position among the host's tracks, from 0 (VST3 `kChannelIndexKey`).
    pub index: Option<u32>,
    /// Where on the track the plugin sits (VST3 `kChannelPluginLocationKey`).
    pub location: Option<TrackLocation>,
    /// The host's ID for the track, stable for the session (VST3 `kChannelUIDKey`).
    pub uid: Option<String>,
}

/// Where on its track the host placed the plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackLocation {
    /// An insert before the track's fader.
    PreFader,
    /// An insert after the track's fader.
    PostFader,
    /// The track's panner.
    Panner,
}

/// One page of up to eight parameters for a hardware controller (CLAP remote-controls).
#[derive(Debug, Clone, Copy)]
pub struct RemoteControlsPage {
    /// The section hosts group pages under ("Filter").
    pub section: &'static str,
    /// The page's stable ID, unique within the plugin.
    pub id: u32,
    /// The page's name as controllers show it ("Envelope").
    pub name: &'static str,
    /// Parameter IDs; [`Self::EMPTY_SLOT`] where the page has no control.
    pub params: [u32; 8],
}

impl RemoteControlsPage {
    /// Marks a slot with no control: CLAP's invalid ID, which no parameter can have.
    pub const EMPTY_SLOT: u32 = u32::MAX;
}

/// A [`RemoteControlsPage`] as it is now, for a plugin whose pages follow its state
/// ([`PluginRemoteControlsExtension::current_pages`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentRemoteControlsPage {
    /// The section hosts group pages under ("Slot 3").
    pub section: String,
    /// The page's stable ID, unique within the plugin.
    pub id: u32,
    /// The page's name as controllers show it ("Delay").
    pub name: String,
    /// Parameter IDs; [`RemoteControlsPage::EMPTY_SLOT`] where the page has no control.
    pub params: [u32; 8],
}

impl From<&RemoteControlsPage> for CurrentRemoteControlsPage {
    fn from(page: &RemoteControlsPage) -> Self {
        Self {
            section: page.section.to_owned(),
            id: page.id,
            name: page.name.to_owned(),
            params: page.params,
        }
    }
}

/// Pages of parameters for hardware controllers.
pub trait PluginRemoteControlsExtension: Send + Sync + 'static {
    /// Every page, in display order. `[main-thread]`
    fn pages(&self) -> &'static [RemoteControlsPage];

    /// The pages as they are now: [`pages`](Self::pages), unless the plugin's pages follow
    /// its state. Hosts read these; the plugin says when they change through
    /// [`HostParams::remote_controls_changed`](crate::HostParams::remote_controls_changed).
    /// `[main-thread]`
    fn current_pages(&self) -> Vec<CurrentRemoteControlsPage> {
        self.pages().iter().map(Into::into).collect()
    }
}

/// Where each channel of a surround or ambisonic port goes. Positions are numbered as
/// [`crate::layout::speaker`]. `[main-thread]`
pub trait PluginSurroundExtension: Send + Sync + 'static {
    /// Whether any layout the plugin offers has exactly these speakers.
    fn supports_speakers(&self, speakers: SpeakerMask) -> bool;
    /// The port's speaker position for each channel, when it is a surround port.
    fn channel_map(&self, is_input: bool, port_index: u32) -> Option<&'static [u8]>;
    /// Whether an ambisonic layout accepts this ordering and normalization.
    fn supports_ambisonic(&self, config: AmbisonicConfig) -> bool;
    /// The port's ordering and normalization, when it is an ambisonic port.
    fn ambisonic_config(&self, is_input: bool, port_index: u32) -> Option<AmbisonicConfig>;
}

/// A name for one key (a drum map entry). `-1` for `port` or `channel`
/// means every port or channel.
#[derive(Debug, Clone, Copy)]
pub struct NoteName {
    /// The text shown for the key ("Kick").
    pub name: &'static str,
    /// Index of the note port the name applies to, or -1 for every port.
    pub port: i16,
    /// 0..=127.
    pub key: i16,
    /// MIDI channel 0..=15, or -1 for every channel.
    pub channel: i16,
}

/// An articulation an instrument switches to when a key in `key_min..=key_max` is played.
#[derive(Debug, Clone, Copy)]
pub struct Keyswitch {
    /// The articulation's name ("Staccato").
    pub name: &'static str,
    /// At most 8 characters.
    pub short_name: &'static str,
    /// The lowest key that selects it, 0..=127.
    pub key_min: u8,
    /// The highest key that selects it.
    pub key_max: u8,
}

/// The instrument's articulation key switches, for hosts' expression maps (VST3
/// `IKeyswitchController`, which Cubase and Nuendo read). The CLAP backend names the keys
/// they take as notes, where the plugin's own note names leave them unnamed.
pub trait PluginKeyswitchExtension: Send + Sync + 'static {
    /// Every key switch. `[main-thread]`
    fn keyswitches(&self) -> &'static [Keyswitch];
}

/// Names the host shows for keys (CLAP note-name, VST3 `IUnitInfo::getProgramPitchName`).
pub trait PluginNoteNameExtension: Send + Sync + 'static {
    /// Every named key. `[main-thread]`
    fn names(&self) -> &'static [NoteName];

    /// The names as they are now: [`names`](Self::names), unless the plugin's names follow
    /// its state (a sampler's pads named after their samples). Hosts read these; the plugin
    /// says when they change through
    /// [`HostNotePorts::note_names_changed`](crate::HostNotePorts::note_names_changed).
    /// `[main-thread]`
    fn current_names(&self) -> Vec<CurrentNoteName> {
        self.names().iter().map(Into::into).collect()
    }
}

/// A [`NoteName`] as it is now, for a plugin whose names follow its state
/// ([`PluginNoteNameExtension::current_names`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentNoteName {
    /// The text shown for the key ("Kick").
    pub name: String,
    /// Index of the note port the name applies to, or -1 for every port.
    pub port: i16,
    /// 0..=127.
    pub key: i16,
    /// MIDI channel 0..=15, or -1 for every channel.
    pub channel: i16,
}

impl From<&NoteName> for CurrentNoteName {
    fn from(name: &NoteName) -> Self {
        Self {
            name: name.name.to_owned(),
            port: name.port,
            key: name.key,
            channel: name.channel,
        }
    }
}
