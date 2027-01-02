//! The main-thread messages between a host and its plugin process: JSON headers on an
//! [`ipc::Channel`](crate::ipc::Channel), with state bytes in the binary payload and the
//! audio region's descriptor attached to `Attach`. One request, one reply, in order.

use std::io;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ipc::{Channel, Frame};
use crate::{HostInfo, HostRequest, ParamInfo, PluginDescription, PortRequest, PortShapes};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    Load {
        description: Box<PluginDescription>,
        host: HostInfo,
    },
    Params,
    ParamValue(u32),
    SetParam(u32, f64),
    ParamToText(u32, f64),
    /// Payload: none; the reply's payload holds the state.
    SaveState,
    /// Payload: the state.
    LoadState,
    /// Asks for audio port layouts (inactive only), all or none.
    ConfigurePorts(Vec<PortRequest>),
    /// Every audio port's channels and layout.
    PortShapes,
    /// The note ports and their dialects ([`Reply::NotePorts`]).
    NotePorts,
    /// Offline or realtime rendering, from now on.
    SetOffline(bool),
    /// Activates the plugin; the reply says what audio region to make.
    Activate {
        sample_rate: f64,
        max_block: u32,
    },
    /// Carries the audio region's descriptor; the child starts its audio thread on it.
    Attach,
    Deactivate,
    /// What the plugin asked for since the last poll, and the values of these parameters
    /// ([`Reply::Polled`]).
    Poll(Vec<u32>),
    /// Opens the plugin's editor in a window the child owns.
    OpenEditor {
        title: String,
    },
    CloseEditor,
    /// Moves the editor's window so its top-left corner is at `x`, `y` (screen coordinates:
    /// AppKit's points on macOS, y up; physical pixels on Windows, y down), and brings it
    /// to the front when `focus`.
    PlaceEditor {
        x: f64,
        y: f64,
        focus: bool,
    },
    /// [`PlaceEditor`](Self::PlaceEditor) without bringing it to the front, and with no
    /// answer: a floating editor kept over the host's window is moved as fast as the window
    /// moves, and the host doesn't wait on the helper for each move.
    MoveEditor {
        x: f64,
        y: f64,
    },
    /// Where the editor's window is ([`Reply::Position`]).
    EditorPosition,
    /// Embeds the editor in the host's X11 window `parent` ([`Reply::Embedded`]).
    EmbedEditor {
        parent: u64,
    },
    /// Sizes the embedded editor ([`Reply::Editor`]: the size it took).
    SetEditorSize {
        width: u32,
        height: u32,
    },
    /// The size nearest to this the editor takes ([`Reply::Editor`]).
    AdjustEditorSize {
        width: u32,
        height: u32,
    },
    /// The plugin's own presets ([`Reply::Presets`]).
    Presets,
    /// Loads one.
    LoadPreset(crate::PresetRef),
    /// The host's own context-menu items.
    SetMenuItems(Vec<crate::MenuItem>),
    /// The menu to show for a target ([`Reply::Menu`]).
    PopupMenu(crate::ContextMenuTarget),
    /// What the user did with it.
    ChooseMenuItem(crate::ContextMenuTarget, crate::MenuChoice),
    /// The value a text names for a parameter ([`Reply::Value`]).
    TextToParam(u32, String),
    /// The tail at a sample rate ([`Reply::Tail`]).
    Tail(f64),
    /// The remote-control pages ([`Reply::RemoteControls`]).
    RemoteControls,
    /// The note names ([`Reply::NoteNames`]).
    NoteNames,
    /// The voice count and capacity ([`Reply::Voices`]).
    VoiceInfo,
    /// The track the plugin is on ([`Reply::Flag`]: whether it listens).
    SetTrackInfo(crate::TrackInfo),
    /// Whether the plugin keeps presets the user saves ([`Reply::Flag`]).
    CanSavePresets,
    /// Saves a preset by name ([`Reply::Preset`]).
    SavePreset(String),
    /// Deletes a preset the user saved.
    DeletePreset(crate::PresetRef),
    /// The display scale for the editor ([`Reply::Flag`]: whether it took it).
    SetEditorScale(f64),
}

impl Request {
    /// Whether the helper answers it (every request but a [`MoveEditor`](Self::MoveEditor)).
    pub(crate) fn is_answered(&self) -> bool {
        !matches!(self, Self::MoveEditor { .. })
    }

    /// The call's name, for errors and logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Load { .. } => "load",
            Self::Params => "params",
            Self::ParamValue(_) => "param_value",
            Self::SetParam(..) => "set_param",
            Self::ParamToText(..) => "param_to_text",
            Self::SaveState => "save_state",
            Self::LoadState => "load_state",
            Self::ConfigurePorts(_) => "configure_ports",
            Self::PortShapes => "port_shapes",
            Self::NotePorts => "note_ports",
            Self::SetOffline(_) => "set_offline",
            Self::Activate { .. } => "activate",
            Self::Attach => "attach",
            Self::Deactivate => "deactivate",
            Self::Poll(_) => "poll",
            Self::OpenEditor { .. } => "open_editor",
            Self::CloseEditor => "close_editor",
            Self::PlaceEditor { .. } => "place_editor",
            Self::MoveEditor { .. } => "move_editor",
            Self::EditorPosition => "editor_position",
            Self::EmbedEditor { .. } => "embed_editor",
            Self::SetEditorSize { .. } => "set_editor_size",
            Self::AdjustEditorSize { .. } => "adjust_editor_size",
            Self::Presets => "presets",
            Self::LoadPreset(_) => "load_preset",
            Self::SetMenuItems(_) => "set_context_menu_items",
            Self::PopupMenu(_) => "popup_menu",
            Self::ChooseMenuItem(..) => "choose_context_menu_item",
            Self::TextToParam(..) => "text_to_param",
            Self::Tail(_) => "tail",
            Self::RemoteControls => "remote_control_pages",
            Self::NoteNames => "note_names",
            Self::VoiceInfo => "voice_info",
            Self::SetTrackInfo(_) => "set_track_info",
            Self::CanSavePresets => "can_save_presets",
            Self::SavePreset(_) => "save_preset",
            Self::DeletePreset(_) => "delete_preset",
            Self::SetEditorScale(_) => "set_editor_scale",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    Done,
    Loaded {
        name: String,
        has_gui: bool,
    },
    Params(Vec<ParamInfo>),
    Value(Option<f64>),
    Text(Option<String>),
    /// Payload: the state.
    State,
    Activated {
        inputs: u32,
        outputs: u32,
        latency: u32,
    },
    /// What the plugin asked for, and the values a poll asked for.
    Polled {
        requests: Vec<HostRequest>,
        values: Vec<(u32, Option<f64>)>,
    },
    /// The audio ports as they are now.
    Shapes(PortShapes),
    NotePorts(crate::NotePorts),
    Editor {
        width: u32,
        height: u32,
    },
    /// The editor window's top-left corner (as [`Request::PlaceEditor`] takes it), or
    /// `None` without an editor open.
    Position(Option<(f64, f64)>),
    Presets(Vec<crate::PluginPreset>),
    Menu(Option<crate::PopupMenu>),
    /// An editor embedded: its size, and how it resizes (`None`: one size).
    Embedded {
        width: u32,
        height: u32,
        hints: Option<crate::GuiResizeHints>,
    },
    /// The editor opened in a window it made itself (an LV2 UI of that kind): neither the
    /// host's window nor one of the helper's holds it.
    OwnWindow,
    /// The tail, and whether it is the host's estimate.
    Tail {
        tail: Option<crate::Tail>,
        estimate: bool,
    },
    RemoteControls(Vec<crate::RemoteControlsPage>),
    NoteNames(Vec<crate::NoteName>),
    Voices(Option<crate::VoiceInfo>),
    Flag(bool),
    Preset(crate::PluginPreset),
    Error(String),
}

/// What a message passes to the other process besides its bytes: file descriptors on
/// Unix, handles (duplicated into the helper) on Windows.
#[cfg(unix)]
pub(crate) type Passed = std::os::fd::RawFd;
#[cfg(windows)]
pub(crate) type Passed = std::os::windows::io::RawHandle;

/// What a received message passed, owned by the receiver.
#[cfg(unix)]
pub(crate) fn passed(frame: Frame) -> Vec<std::os::fd::OwnedFd> {
    frame.fds
}
#[cfg(windows)]
pub(crate) fn passed(frame: Frame) -> Vec<std::os::windows::io::OwnedHandle> {
    frame.handles
}

pub(crate) fn send<T: Serialize>(
    channel: &mut Channel,
    message: &T,
    payload: &[u8],
    passed: &[Passed],
) -> io::Result<()> {
    let header = serde_json::to_vec(message).map_err(io::Error::other)?;
    channel.send(&header, payload, passed)
}

pub(crate) fn recv<T: for<'de> Deserialize<'de>>(
    channel: &mut Channel,
    timeout: Option<Duration>,
) -> io::Result<(T, Frame)> {
    decode(channel.recv(timeout)?)
}

/// A message that starts within `wait`, given `rest` to arrive whole: for the short looks
/// each side takes between other work, which must not cut a message in two (see
/// [`Channel::recv_if_started_within`]).
pub(crate) fn recv_if_started_within<T: for<'de> Deserialize<'de>>(
    channel: &mut Channel,
    wait: Duration,
    rest: Duration,
) -> io::Result<(T, Frame)> {
    decode(channel.recv_if_started_within(wait, rest)?)
}

/// A receive or send error that means "not in time" (the other side is slow or hung, or
/// had nothing to say), not "gone".
pub(crate) fn timed_out(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn decode<T: for<'de> Deserialize<'de>>(frame: Frame) -> io::Result<(T, Frame)> {
    let message = serde_json::from_slice(&frame.header)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok((message, frame))
}
