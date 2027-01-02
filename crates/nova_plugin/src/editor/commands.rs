//! The framework's editor commands. Plugins don't write commands: `@freqlab/nova-core` calls
//! these.
//!
//! | Command | Arguments | Returns |
//! | --- | --- | --- |
//! | `nova.hello` | | plugin info, all params with text, signals, editor state, keyboard mode; the page has the same answer from before its scripts ran (`window.__novaInitialData`) |
//! | `nova.param.begin` / `nova.param.end` | `id` | `{ ok }` |
//! | `nova.param.set` | `id`, `value` (plain) | `{ id, value, text }`; this, `begin`/`end`, `setText` and `reset` refuse read-only (output) parameters |
//! | `nova.param.setText` | `id`, `text` | `{ id, value, text }` |
//! | `nova.param.reset` | `id` | `{ id, value, text }` |
//! | `nova.param.format` | `id`, `value` | `{ text }` |
//! | `nova.params.get` | | `{ params }`: every parameter's value and text (resync after A/B or a preset) |
//! | `nova.params.subscribe` | `channel` | `{ ok }`; pushes `{ type: "params", values }` |
//! | `nova.signals.subscribe` | `signals` (keys) | `{ encoding, signals }` |
//! | `nova.signals.unsubscribe` / `nova.signals.stats` | | |
//! | `nova.editorState.set` | `state` (object) | `{ ok }`; saved with the session |
//! | `nova.window.setUserScale` | `scale` | `{ scale }` (clamped); the user's editor zoom, saved with the session |
//! | `nova.notes.send` | `notes`: `[{ on, key, velocity?, channel? }]` | `{ ok }`; played into the next block (on-screen keyboards) |
//! | `nova.midi.send` | `messages`: `[[status, data1, data2], ...]` (channel messages) | `{ ok }`; into the next block as `Event`s (controllers, bend, pressure, program changes from the editor) |
//! | `nova.midi.listen` | `on`: bool | `{ ok }`; while on, the host's MIDI reaches the editor as `{ type: "midi", messages }` (`client.onMidi`) and its SysEx as `{ type: "sysex", messages }` (`client.onSysex`) |
//! | `nova.midi.learn` | `id`, `on` (default true) | the MIDI map (below); the next controller from the host moves the parameter (`[midi] learn`) |
//! | `nova.midi.forget` | `id` | the MIDI map; the parameter no longer follows a controller |
//! | `nova.midi.map` | | `{ learn, learning, assignments: [{ id, channel, controller }] }`; learned controllers are in the session's editor state (`nova.midiMap`) |
//! | `nova.midi.sysex` | `bytes`: one SysEx message (F0 … F7, at most 16 KiB) | `{ ok }`; to the DSP at the start of the next block (`Block::sysex`) |
//! | `nova.message.send` | `tag` (u32), `values` (up to 8 numbers) | `{ ok }`; to `Dsp::message`; the DSP's `send_to_editor` (and the main thread's) arrives as `{ type: "messages" }` pushes |
//! | `nova.message.sendBytes` | `tag` (u32), `id` (u32, 0 unless a request), `bytes` (base64, at most 64 KiB) | `{ ok }`; to `Dsp::message_bytes`; the answer to a request, and the DSP's `send_bytes_to_editor`, arrive as `{ type: "bytes", messages: [[tag, id, base64]] }` pushes |
//! | `nova.main.call` | `name`, `args` (any JSON) | `{ result }`: `MainThread::call`'s answer, or its error; `MainContext::emit` arrives as `{ type: "events", events: [[name, value]] }` pushes |
//! | `nova.cpuLoad.get` | | `{ load, overruns, active }`: the processing load (0..1, smoothed) and overrun count since activation |
//! | `nova.dialog.open` | `options` (title, filters, multiple, directory, startDir) | `{ paths }` (empty when cancelled) |
//! | `nova.dialog.save` | `options` (title, filters, fileName, startDir) | `{ path }` (null when cancelled) |
//! | `nova.openUrl` | `url` (http, https or mailto) | `{ ok }`; opens the default browser or mail app |
//! | `nova.fileDrop.accept` | `extensions` (e.g. `["wav"]`; `[]` any file; `null` turns drops off) | `{ ok }`; each drop of files from another app arrives as `{ type: "fileDrop", paths }` (the files it takes, counted as chosen) |
//! | `nova.dragFiles` | `paths` (ones the page may reveal) | `{ ok }`; drags the files out to other apps, from the mouse button held now (macOS, Linux) |
//! | `nova.revealPath` | `path` | `{ ok }`; shows a folder, or a file in its folder, in the file manager: one the user chose in a dialog, or in the plugin's data, user preset or log folder |
//! | `nova.webview.diagnostics` | | `{ report }`: the WebView runtime version, data folder and the Windows policies that affect it, as text for a support request (registered in `editor.rs`) |
//! | `nova.param.contextMenu` | `id`, `x`, `y` (CSS px in the editor), `scale` | `{ shown }`; the host's own menu for the parameter (automation, MIDI learn) |
//! | `nova.param.layout` | `controls`: `[[id, x, y, width, height], ...]` (CSS px in the editor), `scale` | `{ ok }`; where each parameter's control is, for VST3 `IParameterFinder` |
//! | `nova.param.controlClick` | `id`, `secondary` | `{ handled }`; a click the host may take (Pro Tools' automation menu); `nova.hello`'s `controlClicks` says whether it does |
//! | `nova.presets.load` | `key` | `{ ok }`; loads a factory preset (values, data), as a host would |
//! | `nova.presets.user.list` | | `{ presets: [{ name, category, path }], folder }`; the user preset folder |
//! | `nova.presets.user.save` | `name`, `category?`, `path?` | `{ path }`; into the folder, or at `path` |
//! | `nova.presets.user.load` | `path` | `{ name }`; a `.novapreset` file (migrated like a session) |
//! | `nova.presets.user.delete` | `path` | `{ ok }`; only files in the user preset folder |
//! | `nova.state.export` | | `{ state }`; the whole state chunk (A/B, copy) |
//! | `nova.param.rename` | `id`, `name` (`null` restores) | `{ ok }`; the name hosts show (mode-dependent controls), ahead of `Dsp::param_name`'s |
//! | `nova.state.import` | `state` | `{ ok }`; loads it as a preset (bypass and editor state stay) |
//! | `nova.data.set` | `patch` (object; `null` values delete keys) | `{ ok }`; plugin data, saved with the session and passed to `Dsp::prepare_data` |
//! | `nova.keyboard.mode` | `mode` (`host`, `editor` or `js`), `textFocused` | `{ mode }`; saved with the session |
//! | `nova.keyboard.textFocus` | `focused` (a text field or `data-nova-keys` element) | `{ mode }` |
//! | `nova.keyboard.capture` | `chords` (e.g. `["Space", "Mod+Z"]`), the keys the page keeps | `{ ok }` |
//! | `nova.keyboard.editorKeys` | `on` | `{ on }`; every key but Space to the page until turned off (not saved) |
//! | `nova.fault.reload` | | `{ ok }`; after the processor panicked (`nova.hello`'s `fault`, `{ type: "fault" }` pushes), asks the host to restart the plugin; false while it runs |
//!
//! Plus the frontend runtime commands, which `@freqlab/nova-frontend-runtime` uses: logging,
//! host focus, runtime context, resize and native cursor.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_gui_host::GuiResizeHandle;
use nova_plugin_api::{HostContext, HostGui};
use nova_webview_editor::nova_webview::{KeyboardChord, KeyboardRouting};
use nova_webview_editor::{
    register_native_cursor_bridge_commands, register_resize_commands, sets_page_cursors_natively,
};

use serde::Deserialize;
use serde_json::{Value, json};
use wxp::{Channel, WxpCommandHandler};

use super::keyboard::{KeyboardMode, keyboard_routing, parse_chord};
use super::signals::SignalBridge;
use crate::shared::{NOVA_EDITOR_KEY, Shared, set_nova_editor_setting};

/// Per-editor state on the UI thread.
pub(crate) struct EditorSession {
    pub(crate) shared: Arc<Shared>,
    pub(crate) signals: Rc<SignalBridge>,
    pub(crate) params_channel: RefCell<Option<Channel>>,
    pub(crate) editor_generation: Cell<u32>,
    pub(crate) data_generation: Cell<u32>,
    pub(crate) track_generation: Cell<u32>,
    indication_generation: Cell<u32>,
    modulation_generation: Cell<u32>,
    fault_generation: Cell<u32>,
    /// A text field or a `data-nova-keys` element has focus, so keys stay in the page.
    text_focused: Cell<bool>,
    /// The user handed the keyboard to the editor (its toggle chord or button) until
    /// Escape or focus leaves it. Not saved.
    editor_keys: Cell<bool>,
    /// Chords the page claimed: `useKeyCapture`, and a keyboard-focused control's keys.
    claimed_keys: RefCell<Vec<KeyboardChord>>,
    /// The page asked for parameter changes to be held (`nova.params.hold`): it is hidden
    /// by the system, so pushing each value would only lay out and paint a page nobody
    /// sees. The change flags keep the latest value of each, sent when it shows.
    params_held: Cell<bool>,
    /// Paths the user picked in a native dialog this session. Preset commands only write
    /// or read a path outside the user preset folder when it's one of these, so the page
    /// can't name arbitrary files.
    chosen_paths: RefCell<std::collections::HashSet<std::path::PathBuf>>,
    /// Scratch for one binary message or SysEx message on its way to the page, with room
    /// for the longest of either (the queues never grow it), allocated once per editor.
    bytes: RefCell<Vec<u8>>,
}

impl EditorSession {
    /// How many of the host's units one CSS pixel of the page is, for positions handed to
    /// the host. `page_scale` is the page's `devicePixelRatio` rather than the host's
    /// scale: it includes the editor's zoom, which the page's coordinates are measured
    /// under.
    fn host_units_per_css_pixel(&self, page_scale: Option<f64>) -> f64 {
        self.shared.editor.resize.get().map_or(1.0, |resize| {
            crate::gui::host_units_per_logical_pixel(resize, page_scale.unwrap_or(1.0))
        })
    }

    pub(super) fn remember_chosen(&self, path: &str) {
        self.chosen_paths
            .borrow_mut()
            .insert(std::path::PathBuf::from(path));
    }

    /// Whether the user chose `path` in a dialog, or it's a preset file directly in the
    /// user preset folder.
    fn may_use(&self, path: &std::path::Path) -> bool {
        // Before anything touches the file system: a network share isn't reached out to.
        if !crate::paths::is_local_absolute(path) {
            return false;
        }
        if self.chosen_paths.borrow().contains(path) {
            return true;
        }
        let Some(folder) = crate::user_presets::dir(self.shared.info) else {
            return false;
        };
        let parent = path.parent().and_then(|parent| parent.canonicalize().ok());
        let folder = folder.canonicalize().ok();
        parent.is_some()
            && parent == folder
            && path
                .extension()
                .is_some_and(|extension| extension == crate::user_presets::EXTENSION)
    }
    pub(crate) fn new(shared: Arc<Shared>, signals: Rc<SignalBridge>) -> Self {
        let generation = shared.editor.state_generation.load(Ordering::Acquire);
        let data_generation = shared.pipeline.data_generation.load(Ordering::Acquire);
        // `nova.hello` carries the fault as it is now; pushes carry its changes after.
        let fault_generation = shared.host.fault.generation();
        Self {
            shared,
            signals,
            params_channel: RefCell::new(None),
            editor_generation: Cell::new(generation),
            data_generation: Cell::new(data_generation),
            track_generation: Cell::new(u32::MAX),
            indication_generation: Cell::new(0),
            modulation_generation: Cell::new(0),
            fault_generation: Cell::new(fault_generation),
            text_focused: Cell::new(false),
            editor_keys: Cell::new(false),
            claimed_keys: RefCell::new(Vec::new()),
            params_held: Cell::new(false),
            chosen_paths: RefCell::new(std::collections::HashSet::new()),
            bytes: RefCell::new(Vec::with_capacity(
                crate::MAX_PAYLOAD_BYTES.max(crate::shared::sysex_queue::MAX_EDITOR_SYSEX),
            )),
        }
    }

    pub(crate) fn keyboard_mode(&self) -> KeyboardMode {
        self.shared.editor.state.lock()[NOVA_EDITOR_KEY]["keyboardMode"]
            .as_str()
            .and_then(KeyboardMode::parse)
            .unwrap_or(match self.shared.info.ui.keyboard {
                crate::UiKeyboard::Host => KeyboardMode::Host,
                crate::UiKeyboard::Editor => KeyboardMode::Editor,
                crate::UiKeyboard::Js => KeyboardMode::Js,
            })
    }

    fn set_keyboard_mode(&self, mode: KeyboardMode) {
        set_nova_editor_setting(
            &mut self.shared.editor.state.lock(),
            "keyboardMode",
            json!(mode.as_str()),
        );
    }

    /// Clears what the page set up for itself, which a reloaded page sets up again.
    fn forget_page_state(&self) {
        self.text_focused.set(false);
        self.editor_keys.set(false);
        self.claimed_keys.borrow_mut().clear();
        self.params_held.set(false);
        self.shared
            .editor
            .midi_wanted
            .store(false, Ordering::Relaxed);
        self.shared.editor.controls.clear();
    }

    pub(crate) fn routing(&self) -> KeyboardRouting {
        keyboard_routing(
            self.keyboard_mode(),
            self.text_focused.get(),
            self.editor_keys.get(),
            &self.claimed_keys.borrow(),
        )
    }

    /// `[main-thread]` What `nova.hello` answers: the plugin, every parameter with its
    /// text, the signals, editor state, data and the rest the page shows. It changes
    /// nothing but the track it asks the host for, so it is also the page's initial data.
    pub(crate) fn hello(&self, host_context: &HostContext) -> Value {
        // The host may not notify track changes before the editor opens.
        self.shared.host.refresh_track();
        let info = self.shared.info;
        let params: Vec<Value> = (0..info.params.len())
            .map(|i| self.param_payload(i))
            .collect();
        let signals: Vec<Value> = info
            .signals
            .iter()
            .map(|s| json!({ "key": s.key, "id": nova_signal::fnv1a_32(s.key), "kind": s.kind, "size": s.size }))
            .collect();
        let host = host_context.host();
        json!({
            "plugin": {
                "id": info.id,
                "name": info.name,
                "vendor": info.vendor,
                "version": info.version,
                "kind": match info.kind {
                    crate::PluginKind::Effect => "effect",
                    crate::PluginKind::Instrument => "instrument",
                    crate::PluginKind::NoteEffect => "note-effect",
                },
                "ui": {
                    "option": info.ui.option.as_str(),
                    "size": [info.ui.size.0, info.ui.size.1],
                    "resizable": info.ui.resizable,
                },
            },
            "params": params,
            "signals": signals,
            "editorState": self.shared.editor.state.lock().clone(),
            "track": track_json(&self.shared),
            "indications": indications_json(&self.shared),
            "modulation": modulation_json(&self.shared),
            "fault": fault_json(&self.shared),
            "userScale": self.shared.user_scale(),
            "data": self.shared.pipeline.data.lock().clone(),
            "keyboardMode": self.keyboard_mode().as_str(),
            "controlClicks": self.shared.host.gui.as_ref().is_some_and(|gui| gui.takes_param_control_clicks()),
            "encoding": self.signals.encoding().as_str(),
            "runtime": {
                "os": std::env::consts::OS,
                "pluginFormat": self.shared.constants.plugin_format.as_str(),
                "hostName": host.display_name,
                "debug": cfg!(debug_assertions),
            },
        })
    }

    fn param_payload(&self, index: usize) -> Value {
        let spec = &self.shared.info.params[index];
        let value = self.shared.params.get_at(index);
        let text = self.shared.format_param(index, value);
        json!({ "id": spec.id, "key": spec.key, "value": value, "text": text })
    }

    /// `[main-thread]` The parameters to push, `[id, value, text]` each: every one changed
    /// since the last push, at its latest value. None while the page holds them, unless a
    /// whole state (editor state or plugin data, a preset or a session load) goes out now:
    /// its values go with it, ahead of the state.
    fn params_to_push(&self) -> Vec<Value> {
        let mut values = Vec::new();
        let shared = &self.shared;
        let whole_state = shared.editor.state_generation.load(Ordering::Acquire)
            != self.editor_generation.get()
            || shared.pipeline.data_generation.load(Ordering::Acquire)
                != self.data_generation.get();
        if self.params_held.get() && !whole_state {
            return values;
        }
        shared.params.drain_dirty(|index, value| {
            let spec = &shared.info.params[index];
            values.push(json!([spec.id, value, shared.format_param(index, value)]));
        });
        values
    }

    /// `[main-thread]` Holds parameter changes for a hidden page, or sends what was held at
    /// once when it shows.
    fn hold_params(&self, hold: bool) {
        self.params_held.set(hold);
        if !hold {
            self.push_changes();
        }
    }

    /// `[main-thread]` Pushes changed parameters (unless the page holds them), and reloaded
    /// editor state after a restore, messages and the rest.
    pub(crate) fn push_changes(&self) {
        // Dirty marks held back during a run of changes go out on the editor's tick too.
        self.shared.host.flush_dirty();
        let channel = self.params_channel.borrow();
        let Some(channel) = channel.as_ref() else {
            return;
        };
        let values = self.params_to_push();
        if !values.is_empty() {
            let _ = channel.send(json!({ "type": "params", "values": values }));
        }
        let generation = self.shared.editor.state_generation.load(Ordering::Acquire);
        if generation != self.editor_generation.get() {
            self.editor_generation.set(generation);
            let state = self.shared.editor.state.lock().clone();
            let _ = channel.send(json!({ "type": "editor-state", "state": state }));
        }
        let mut messages = Vec::new();
        while let Some(message) = self.shared.editor.to_editor.pop() {
            messages.push(json!([message.tag, message.values]));
        }
        for message in self.shared.editor.from_main.lock().drain(..) {
            messages.push(json!([message.tag, message.values]));
        }
        if !messages.is_empty() {
            let _ = channel.send(json!({ "type": "messages", "messages": messages }));
        }
        let events: Vec<_> = self.shared.editor.main_events.lock().drain(..).collect();
        if !events.is_empty() {
            let events: Vec<_> = events
                .into_iter()
                .map(|(name, value)| json!([name, value]))
                .collect();
            let _ = channel.send(json!({ "type": "events", "events": events }));
        }
        let mut payloads = Vec::new();
        // From the first update on, the DSP can send binary messages (and answer
        // requests, which only an open editor makes).
        self.shared.editor.to_editor_bytes.ensure();
        let mut bytes = self.bytes.borrow_mut();
        while let Some(header) = self.shared.editor.to_editor_bytes.pop_into(&mut bytes) {
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&*bytes);
            payloads.push(json!([header.tag, header.id, encoded]));
        }
        if !payloads.is_empty() {
            let _ = channel.send(json!({ "type": "bytes", "messages": payloads }));
        }
        let mut midi = Vec::new();
        while let Some(data) = self.shared.editor.midi.pop() {
            midi.push(json!(data));
        }
        if !midi.is_empty() {
            let _ = channel.send(json!({ "type": "midi", "messages": midi }));
        }
        let mut sysex = Vec::new();
        bytes.clear();
        while let Some(length) = self.shared.editor.host_sysex.pop_into(&mut bytes) {
            if length > 0 {
                sysex.push(json!(*bytes));
            }
            bytes.clear();
        }
        if !sysex.is_empty() {
            let _ = channel.send(json!({ "type": "sysex", "messages": sysex }));
        }
        let track_generation = self.shared.host.track_generation.load(Ordering::Acquire);
        if track_generation != self.track_generation.get() {
            self.track_generation.set(track_generation);
            let _ = channel.send(json!({ "type": "track", "track": track_json(&self.shared) }));
        }
        let indication_generation = self
            .shared
            .host
            .indication_generation
            .load(Ordering::Acquire);
        if indication_generation != self.indication_generation.get() {
            self.indication_generation.set(indication_generation);
            let indications = indications_json(&self.shared);
            let _ = channel.send(json!({ "type": "indications", "indications": indications }));
        }
        let modulation_generation = self
            .shared
            .host
            .modulation_generation
            .load(Ordering::Acquire);
        if modulation_generation != self.modulation_generation.get() {
            self.modulation_generation.set(modulation_generation);
            let modulation = modulation_json(&self.shared);
            let _ = channel.send(json!({ "type": "modulation", "modulation": modulation }));
        }
        let data_generation = self.shared.pipeline.data_generation.load(Ordering::Acquire);
        if data_generation != self.data_generation.get() {
            self.data_generation.set(data_generation);
            let data = self.shared.pipeline.data.lock().clone();
            let _ = channel.send(json!({ "type": "data", "data": data }));
        }
        if let Some(fault) = self.fault_to_push() {
            let _ = channel.send(json!({ "type": "fault", "fault": fault }));
        }
    }

    /// `[main-thread]` The processor's fault when it changed since the page last heard of
    /// it (the processor stopped, or a restart brought a new one).
    fn fault_to_push(&self) -> Option<Value> {
        let generation = self.shared.host.fault.generation();
        (generation != self.fault_generation.replace(generation)).then(|| fault_json(&self.shared))
    }
}

impl Drop for EditorSession {
    /// A closed editor has no controls for a host to find.
    fn drop(&mut self) {
        self.shared.editor.controls.clear();
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Deserialize)]
struct LogEntry {
    level: LogLevel,
    message: String,
    #[serde(default)]
    data: Option<Value>,
}

pub(crate) struct CommandDependencies {
    pub(crate) session: Rc<EditorSession>,
    pub(crate) host_gui: Arc<dyn HostGui>,
    pub(crate) resize: GuiResizeHandle,
    pub(crate) host_context: HostContext,
}

/// An argument the editor may leave out: `None` when it is missing or null. One of the
/// wrong type is an error, as for a required argument: it is a bug in the caller, which
/// a default would hide.
pub(super) fn optional_arg<'a, T: serde::de::DeserializeOwned>(
    ctx: &wxp::CommandContext<'a>,
    key: &'a str,
) -> Result<Option<T>, String> {
    // Only a missing key fails to read as an optional JSON value.
    typed_optional(ctx.arg::<Option<Value>>(key).ok().flatten(), key)
}

fn typed_optional<T: serde::de::DeserializeOwned>(
    value: Option<Value>,
    key: &str,
) -> Result<Option<T>, String> {
    value
        .map(|value| {
            serde_json::from_value(value).map_err(|error| format!("argument '{key}': {error}"))
        })
        .transpose()
}

fn index_arg(session: &EditorSession, ctx: &wxp::CommandContext<'_>) -> Result<usize, String> {
    let id = ctx.arg::<u32>("id").map_err(|e| e.to_string())?;
    session
        .shared
        .params
        .index_of(id)
        .ok_or_else(|| format!("unknown parameter id {id}"))
}

/// The parameter the command names, if the editor may change it: read-only (output)
/// parameters are written by the DSP only, as for host edits and `Block::set_param`.
fn writable_index_arg(
    session: &EditorSession,
    ctx: &wxp::CommandContext<'_>,
) -> Result<usize, String> {
    let index = index_arg(session, ctx)?;
    writable(&session.shared, index)
}

fn writable(shared: &Shared, index: usize) -> Result<usize, String> {
    let spec = &shared.info.params[index];
    if spec.readonly {
        return Err(format!("{} is read-only", spec.name));
    }
    Ok(index)
}

/// Sets a parameter from the editor and tells the host, inside the caller's gesture.
fn set_from_editor(session: &EditorSession, index: usize, plain: f64) -> Value {
    // The reply carries the applied value, so the edit isn't pushed back to the page.
    session.shared.set_param_from_editor(index, plain);
    session.param_payload(index)
}

pub(crate) fn register(handler: &Rc<WxpCommandHandler>, deps: CommandDependencies) {
    let CommandDependencies {
        session,
        host_gui,
        resize,
        host_context,
    } = deps;
    let info = session.shared.info;

    {
        let session = session.clone();
        let host_context = host_context.clone();
        handler.register_sync("nova.hello", move |ctx| {
            // A page that reloads (after its content process ended) starts without focus,
            // key claims or a MIDI subscription; forget the old page's.
            session.forget_page_state();
            if let Err(error) = ctx.webview().post_set_keyboard_routing(session.routing()) {
                log::warn!("keyboard routing not reset for the new page: {error}");
            }
            let hello = session.hello(&host_context);
            // Every value goes to the page now, so start the change tracking from here.
            session.shared.params.drain_dirty(|_, _| {});
            Ok::<_, String>(hello)
        });
    }

    {
        let session = session.clone();
        handler.register_sync("nova.fault.reload", move |_| {
            Ok::<_, String>(json!({ "ok": session.shared.host.reload() }))
        });
    }

    {
        let session = session.clone();
        handler.register_sync("nova.param.begin", move |ctx| {
            let index = writable_index_arg(&session, &ctx)?;
            session.shared.gestures.begin(info.params[index].id);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.end", move |ctx| {
            let index = writable_index_arg(&session, &ctx)?;
            session.shared.gestures.end(info.params[index].id);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.set", move |ctx| {
            let index = writable_index_arg(&session, &ctx)?;
            let value = ctx.arg::<f64>("value").map_err(|e| e.to_string())?;
            Ok::<_, String>(set_from_editor(&session, index, value))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.setText", move |ctx| {
            let index = writable_index_arg(&session, &ctx)?;
            let text = ctx.arg::<String>("text").map_err(|e| e.to_string())?;
            let spec = &info.params[index];
            let value = session
                .shared
                .parse_param(index, &text)
                .ok_or_else(|| format!("can't read {text:?} as {}", spec.name))?;
            session.shared.gestures.begin(spec.id);
            let payload = set_from_editor(&session, index, value);
            session.shared.gestures.end(spec.id);
            Ok::<_, String>(payload)
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.reset", move |ctx| {
            let index = writable_index_arg(&session, &ctx)?;
            let spec = &info.params[index];
            session.shared.gestures.begin(spec.id);
            let payload = set_from_editor(&session, index, spec.default);
            session.shared.gestures.end(spec.id);
            Ok::<_, String>(payload)
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.format", move |ctx| {
            let index = index_arg(&session, &ctx)?;
            let value = ctx.arg::<f64>("value").map_err(|e| e.to_string())?;
            Ok::<_, String>(json!({ "text": session.shared.format_param(index, value) }))
        });
    }
    {
        // Every parameter's current value and text: the editor resyncs with this after
        // replacing the state (A/B, presets), when replies to its own earlier sets may be
        // stale.
        let session = session.clone();
        handler.register_sync("nova.params.get", move |_| {
            let params: Vec<Value> = (0..info.params.len())
                .map(|i| session.param_payload(i))
                .collect();
            Ok::<_, String>(json!({ "params": params }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.params.subscribe", move |ctx| {
            let channel = ctx.channel("channel").map_err(|e| e.to_string())?;
            *session.params_channel.borrow_mut() = Some(channel);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        // A page hidden by the system asks for its parameter changes to be held, and for
        // the latest of each when it shows (`ConnectOptions.hiddenParams`).
        let session = session.clone();
        handler.register_sync("nova.params.hold", move |ctx| {
            let hold = ctx.arg::<bool>("hold").map_err(|e| e.to_string())?;
            session.hold_params(hold);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.signals.subscribe", move |ctx| {
            let keys = ctx.arg::<Vec<String>>("signals").map_err(|e| e.to_string())?;
            let matched = session.signals.subscribe(ctx.webview().clone(), &keys);
            Ok::<_, String>(json!({
                "encoding": session.signals.encoding().as_str(),
                "signals": matched
                    .iter()
                    .map(|spec| json!({ "key": spec.key, "id": spec.id, "kind": spec.kind, "size": spec.size }))
                    .collect::<Vec<_>>(),
            }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.signals.unsubscribe", move |_| {
            session.signals.unsubscribe();
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.signals.stats", move |_| {
            Ok::<_, String>(session.signals.stats())
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.editorState.set", move |ctx| {
            let state = ctx.arg::<Value>("state").map_err(|e| e.to_string())?;
            if !state.is_object() {
                return Err("editor state must be an object".to_string());
            }
            session.shared.replace_editor_state(state);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        // The user's editor zoom, saved with the session (`editor.nova.userScale`) without
        // marking it changed, as the window's size is.
        let session = session.clone();
        handler.register_sync("nova.window.setUserScale", move |ctx| {
            let scale = ctx.arg::<f64>("scale").map_err(|e| e.to_string())?;
            if !scale.is_finite() {
                return Err("scale must be a number".to_string());
            }
            let scale = scale.clamp(MIN_USER_SCALE, MAX_USER_SCALE);
            // The limits grow with the zoom before the page asks for the zoomed size.
            if let Some(resize) = session.shared.editor.resize.get() {
                resize.set_user_scale(scale);
            }
            set_nova_editor_setting(
                &mut session.shared.editor.state.lock(),
                "userScale",
                json!(scale),
            );
            Ok::<_, String>(json!({ "scale": scale }))
        });
    }
    midi::register(handler, &session);
    messages::register(handler, &session);
    handler.register_sync("nova.openUrl", move |ctx| {
        let url = ctx.arg::<String>("url").map_err(|e| e.to_string())?;
        super::dialogs::open_url(&url)?;
        Ok::<_, String>(json!({ "ok": true }))
    });
    reveal::register(handler, &session);
    {
        let session = session.clone();
        handler.register_sync("nova.param.contextMenu", move |ctx| {
            let id = ctx.arg::<u32>("id").map_err(|e| e.to_string())?;
            let x = ctx.arg::<f64>("x").map_err(|e| e.to_string())?;
            let y = ctx.arg::<f64>("y").map_err(|e| e.to_string())?;
            let scale = session.host_units_per_css_pixel(ctx.arg::<f64>("scale").ok());
            if session.shared.params.index_of(id).is_none() {
                return Err(format!("unknown parameter id {id}"));
            }
            let shown = session.shared.host.gui.as_ref().is_some_and(|gui| {
                gui.popup_param_menu(id, (x * scale).round() as i32, (y * scale).round() as i32)
            });
            Ok::<_, String>(json!({ "shown": shown }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.layout", move |ctx| {
            let controls = ctx
                .arg::<Vec<(u32, f64, f64, f64, f64)>>("controls")
                .map_err(|e| e.to_string())?;
            let scale = session.host_units_per_css_pixel(ctx.arg::<f64>("scale").ok());
            let params = &session.shared.params;
            let controls = controls
                .into_iter()
                .filter(|(id, ..)| params.index_of(*id).is_some())
                .map(|(id, x, y, width, height)| crate::shared::ControlRect {
                    id,
                    x,
                    y,
                    width,
                    height,
                })
                .collect();
            session.shared.editor.controls.set(scale, controls);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.param.controlClick", move |ctx| {
            let id = ctx.arg::<u32>("id").map_err(|e| e.to_string())?;
            let secondary = ctx.arg::<bool>("secondary").unwrap_or(false);
            if session.shared.params.index_of(id).is_none() {
                return Err(format!("unknown parameter id {id}"));
            }
            let handled = session
                .shared
                .host
                .gui
                .as_ref()
                .is_some_and(|gui| gui.param_control_click(id, secondary));
            Ok::<_, String>(json!({ "handled": handled }))
        });
    }
    presets::register(handler, &session);
    {
        let session = session.clone();
        handler.register_sync("nova.param.rename", move |ctx| {
            let index = index_arg(&session, &ctx)?;
            let name = optional_arg::<String>(&ctx, "name")?;
            session.shared.rename_param(index, name)?;
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.data.set", move |ctx| {
            let patch = ctx.arg::<Value>("patch").map_err(|e| e.to_string())?;
            let Value::Object(patch) = patch else {
                return Err("data patch must be an object".to_string());
            };
            let mut data = session.shared.pipeline.data.lock().clone();
            for (key, value) in patch {
                if value.is_null() {
                    data.remove(&key);
                } else {
                    data.insert(key, value);
                }
            }
            // Main thread: prepares for the DSP; the page already has the change.
            session.shared.set_data(data, false);
            session.shared.host.mark_dirty();
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.keyboard.mode", move |ctx| {
            let mode = ctx.arg::<String>("mode").map_err(|e| e.to_string())?;
            let mode =
                KeyboardMode::parse(&mode).ok_or_else(|| "invalid keyboard mode".to_string())?;
            session
                .text_focused
                .set(ctx.arg::<bool>("textFocused").unwrap_or(false));
            session.set_keyboard_mode(mode);
            ctx.webview()
                .post_set_keyboard_routing(session.routing())
                .map_err(|e| e.to_string())?;
            log::info!("keyboard mode applied: {}", mode.as_str());
            Ok::<_, String>(json!({ "mode": mode.as_str() }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.keyboard.textFocus", move |ctx| {
            session
                .text_focused
                .set(ctx.arg::<bool>("focused").map_err(|e| e.to_string())?);
            ctx.webview()
                .post_set_keyboard_routing(session.routing())
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(json!({ "mode": session.keyboard_mode().as_str() }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.keyboard.editorKeys", move |ctx| {
            let on = ctx.arg::<bool>("on").map_err(|e| e.to_string())?;
            session.editor_keys.set(on);
            ctx.webview()
                .post_set_keyboard_routing(session.routing())
                .map_err(|e| e.to_string())?;
            log::debug!("editor keys {}", if on { "on" } else { "off" });
            Ok::<_, String>(json!({ "on": on }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.keyboard.capture", move |ctx| {
            let chords = ctx
                .arg::<Vec<String>>("chords")
                .map_err(|e| e.to_string())?;
            let claimed = chords
                .iter()
                .filter_map(|chord| {
                    let parsed = parse_chord(chord);
                    if parsed.is_none() {
                        log::warn!("useKeyCapture: {chord:?} can't be claimed from the host");
                    }
                    parsed
                })
                .collect();
            session.claimed_keys.replace(claimed);
            ctx.webview()
                .post_set_keyboard_routing(session.routing())
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(json!({ "ok": true }))
        });
    }

    // Frontend runtime commands.
    handler.register_sync("get_plugin_metadata", move |_| {
        Ok::<_, String>(json!({
            "pluginId": info.id,
            "pluginName": info.name,
            "companyName": info.vendor,
            "version": info.version,
        }))
    });
    handler.register_sync("write_to_log", move |ctx| {
        let entry = ctx.arg::<LogEntry>("entry").map_err(|e| e.to_string())?;
        let message = match entry.data {
            Some(data) => format!("{} data={data}", entry.message),
            None => entry.message,
        };
        match entry.level {
            LogLevel::Debug => log::debug!(target: "frontend", "{message}"),
            LogLevel::Info => log::info!(target: "frontend", "{message}"),
            LogLevel::Warn => log::warn!(target: "frontend", "{message}"),
            LogLevel::Error => log::error!(target: "frontend", "{message}"),
        }
        Ok::<_, String>(json!({ "ok": true }))
    });
    {
        handler.register_sync("get_frontend_runtime_context", move |_| {
            let host = host_context.host();
            Ok::<_, String>(json!({
                "os": std::env::consts::OS,
                "pluginFormat": crate::PluginFormat::from(host_context.plugin_format).as_str(),
                "hostName": host.display_name,
                "processName": host.process_name,
                "nativeCursorBridge": sets_page_cursors_natively(&host_context),
            }))
        });
    }
    handler.register_sync("focus_host_window", move |ctx| {
        ctx.webview()
            .post_focus_parent()
            .map_err(|e| format!("focus_parent failed: {e}"))?;
        Ok::<_, String>(json!({ "ok": true }))
    });
    register_resize_commands(handler, host_gui, resize);
    register_native_cursor_bridge_commands(handler);
}

/// `{ key: { mapped, mappingColor, label, description, automation, automationColor } }`
/// for the parameters the host has indicated; colours RGBA 0..255, like the track's.
fn indications_json(shared: &crate::shared::Shared) -> Value {
    use nova_plugin_api::ParamAutomation;
    let mut out = serde_json::Map::new();
    for (&index, indication) in shared.host.indications.lock().iter() {
        let automation = match indication.automation {
            ParamAutomation::None => "none",
            ParamAutomation::Present => "present",
            ParamAutomation::Playing => "playing",
            ParamAutomation::Recording => "recording",
            ParamAutomation::Overriding => "overriding",
        };
        out.insert(
            shared.info.params[index].key.to_string(),
            json!({
                "mapped": indication.mapped,
                "mappingColor": indication.mapping_color,
                "label": indication.label,
                "description": indication.description,
                "automation": automation,
                "automationColor": indication.automation_color,
            }),
        );
    }
    Value::Object(out)
}

/// The smallest and largest editor zoom a user can pick.
const MIN_USER_SCALE: f64 = 0.5;
const MAX_USER_SCALE: f64 = 3.0;

/// The host's mono modulation for the editor: `{ key: modulated plain value }` for every
/// parameter the host is modulating (CLAP param mod events). A parameter left out is unmodulated.
pub(crate) fn modulation_json(shared: &crate::shared::Shared) -> Value {
    let mut out = serde_json::Map::new();
    for (index, slot) in shared.host.modulation.iter().enumerate() {
        let amount = f64::from_bits(slot.load(Ordering::Acquire));
        if amount == 0.0 {
            continue;
        }
        let spec = &shared.info.params[index];
        let plain = spec.offset_host(shared.params.get_at(index), amount);
        out.insert(spec.key.to_string(), json!(plain));
    }
    Value::Object(out)
}

/// `null` while the processor runs; once it panicked, `{ message }`, the panic's text in
/// debug builds and `null` in release builds.
fn fault_json(shared: &crate::shared::Shared) -> Value {
    match shared.host.fault() {
        Some(message) => json!({ "message": message }),
        None => Value::Null,
    }
}

/// The host's track for the editor: `{ name, color: [r, g, b, a] }`, or null.
fn track_json(shared: &crate::shared::Shared) -> Value {
    match &*shared.host.track.lock() {
        Some(track) => json!({
            "name": track.name,
            "color": track.color,
            "isReturn": track.is_return,
            "isBus": track.is_bus,
            "isMaster": track.is_master,
        }),
        None => Value::Null,
    }
}

mod messages;
mod midi;
mod presets;
mod reveal;

#[cfg(test)]
mod tests;
