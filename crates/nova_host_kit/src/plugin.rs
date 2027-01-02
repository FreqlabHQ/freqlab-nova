//! A hosted plugin in either isolation mode, behind one main-thread type: in process (any
//! format) or out of process (a helper process per plugin: a crash can't take the host
//! down). Either way its editor embeds in the host's window where the platform allows
//! (out of process: Linux, and Windows once the helper embeds), or floats in a window of
//! its own, which is also the user's choice of view for any editor.

use std::path::PathBuf;

use nova_graph::Node;
use nova_plugin_host::nesting::{HostingChain, load_nested};
use nova_plugin_host::{
    CrashInfo, HostError, HostInfo, HostRequest, HostedPlugin, InProcessPlugin, NotePorts,
    ParamInfo, PluginDescription, PluginFormat, PluginPreset, PortRequest, PortShapes, PresetRef,
    Tail, TrackInfo,
};
use raw_window_handle::RawWindowHandle;
use serde::{Deserialize, Serialize};

use crate::copies::BundleCopy;

#[cfg(any(unix, windows))]
mod background;
mod window;
use crate::helper::HelperError;
use crate::sizing::{ResizeHints, Size};
#[cfg(any(unix, windows))]
pub use background::BackgroundLoad;

/// Where a hosted plugin runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Isolation {
    /// In the host's process: lowest overhead and an embedded editor, but a crash in the
    /// plugin ends the host (the DAW).
    InProcess,
    /// In a helper process: crashes and hangs are contained and reported; on macOS the
    /// editor is a separate window.
    #[default]
    OutOfProcess,
}

/// Where a plugin's editor shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EditorWindow {
    /// In the host's window: embedded, or, when it can't be (out of process on macOS), in
    /// a window kept over the host's editor area, moving with the host's window, so the
    /// two read as one.
    #[default]
    Attached,
    /// A window of its own, opened beside the host's and left where the user puts it,
    /// whether or not the editor could embed.
    Separate,
}

/// How to load.
#[derive(Debug, Clone)]
pub struct LoadOptions {
    /// Where the plugin runs.
    pub isolation: Isolation,
    /// What the host tells the plugin about itself (name, vendor, version).
    pub host: HostInfo,
    /// The hosting plugin's own recursion-guard chain; loads it refuses are refused.
    pub chain: Option<HostingChain>,
    /// The helper program for out-of-process loads, or why there is none (shown when a
    /// load needs it).
    pub helper: Result<PathBuf, HelperError>,
    /// Out of process: how many times a crashed plugin's process is restarted by itself
    /// (with its last state). 0 keeps it silent until the user reloads it, so a crash is
    /// seen rather than hidden.
    pub restarts_after_crash: u32,
    /// For in-process loads: copy the bundle here and load the copy, which is deleted with
    /// the [`LoadedPlugin`]. A loaded library stays cached under its path (dlopen, the VST3
    /// module cache), so a rebuild at the same path would load as the old code. A folder
    /// shared with other processes should be a [`ProcessFolder`](crate::copies::ProcessFolder).
    pub shadow_dir: Option<PathBuf>,
    /// Out of process: a block's time shared with other out-of-process plugins of the same
    /// graph ([`nova_plugin_host::BlockBudget`]); a slot graph gives its slots its own.
    #[cfg(any(unix, windows))]
    pub budget: Option<std::sync::Arc<nova_plugin_host::BlockBudget>>,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            isolation: Isolation::OutOfProcess,
            host: HostInfo::default(),
            chain: None,
            helper: crate::helper::locate_helper(),
            restarts_after_crash: 0,
            shadow_dir: None,
            #[cfg(any(unix, windows))]
            budget: None,
        }
    }
}

/// The hosted plugin's editor, if open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorState {
    /// No editor open.
    Closed,
    /// Embedded in a window the host gave.
    Embedded,
    /// In a window of its own: the host's (in process) or the helper's.
    Floating,
    /// In a window the plugin made itself (an LV2 UI of that kind), which the host
    /// neither holds nor moves.
    OwnWindow,
}

/// Where the plugin runs. What differs between formats is `InProcessPlugin`'s business.
enum Instance {
    Local(Box<InProcessPlugin>),
    #[cfg(any(unix, windows))]
    Remote(nova_plugin_host::RemotePlugin),
}

/// A loaded plugin (main thread only).
pub struct LoadedPlugin {
    instance: Instance,
    description: PluginDescription,
    editor: EditorState,
    /// The window an in-process editor floats in, while it does.
    floating: Option<window::FloatingWindow>,
    /// The helper refused to embed the editor (a platform it can't yet): it floats.
    embed_refused: bool,
    /// Kept alive while the instance is: the chain its host extension answers.
    _chain: Option<std::sync::Arc<HostingChain>>,
    /// The copy the instance was loaded from (see [`LoadOptions::shadow_dir`]). Declared
    /// after the instance, so it is deleted once the instance is gone.
    _copy: Option<BundleCopy>,
}

/// How the helper is started for `description`: the recursion guard continues in it (a
/// plugin that hosts plugins there, a rack, reads its chain from the environment), and a
/// crash restarts it as `options` say.
#[cfg(any(unix, windows))]
fn remote_options(
    description: &PluginDescription,
    options: &LoadOptions,
) -> Result<nova_plugin_host::RemoteOptions, HostError> {
    let helper = options.helper.clone().map_err(|error| {
        HostError::InvalidArgument(format!(
            "no helper to run the plugin out of process: {error}"
        ))
    })?;
    let mut remote_options = nova_plugin_host::RemoteOptions::new(helper);
    if let Some(chain) = &options.chain {
        let child = chain.child(&description.id).map_err(HostError::Recursion)?;
        remote_options.envs.push((
            nova_plugin_host::nesting::HOSTING_CHAIN_ENV.into(),
            child.to_env_text().into(),
        ));
    }
    remote_options.budget = options.budget.clone();
    remote_options.on_crash = match options.restarts_after_crash {
        0 => nova_plugin_host::OnCrash::Silence,
        max_restarts => nova_plugin_host::OnCrash::Restart { max_restarts },
    };
    Ok(remote_options)
}

fn size((width, height): (u32, u32)) -> Size {
    Size::new(width, height)
}

/// Whether the helper refused to embed an editor, rather than failing to answer: a refusal
/// stands (the editor floats from then on), a timeout or crash doesn't.
#[cfg_attr(
    not(windows),
    allow(
        dead_code,
        reason = "the helper embeds editors it may refuse on Windows only"
    )
)]
fn refused_embedding<T>(embedded: &Result<T, HostError>) -> bool {
    matches!(embedded, Err(HostError::Remote(_)))
}

impl std::fmt::Debug for LoadedPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedPlugin")
            .field("name", &self.description.name)
            .field("identifier", &self.description.identifier())
            .field("isolation", &self.isolation())
            .field("editor", &self.editor)
            .field("copy", &self._copy)
            .finish_non_exhaustive()
    }
}

impl LoadedPlugin {
    /// Loads `description`. Refused by the recursion guard when `options.chain` refuses
    /// its ID, in either mode.
    ///
    /// # Errors
    ///
    /// - [`HostError::Recursion`]: the recursion guard refused it.
    /// - [`HostError::InvalidArgument`]: out of process with no helper, or the bundle couldn't
    ///   be copied to `options.shadow_dir`.
    /// - [`HostError::Unsupported`]: out of process on a platform without it (Windows).
    /// - Whatever loading, creating or initialising the plugin returned, in process or in the
    ///   helper.
    pub fn load(description: &PluginDescription, options: &LoadOptions) -> Result<Self, HostError> {
        if let Some(chain) = &options.chain {
            chain.child(&description.id).map_err(HostError::Recursion)?;
        }
        let loaded = |instance, chain, copy| Self {
            instance,
            description: description.clone(),
            editor: EditorState::Closed,
            floating: None,
            embed_refused: false,
            _chain: chain,
            _copy: copy,
        };
        if options.isolation == Isolation::OutOfProcess {
            #[cfg(any(unix, windows))]
            {
                let remote = nova_plugin_host::RemotePlugin::load(
                    description,
                    &options.host,
                    remote_options(description, options)?,
                )?;
                return Ok(Self::from_remote(description, remote));
            }
            #[cfg(not(any(unix, windows)))]
            return Err(HostError::Unsupported(
                "out-of-process hosting on this platform",
            ));
        }
        let copy = match (&options.shadow_dir, description.path.as_os_str().is_empty()) {
            (Some(dir), false) => {
                Some(BundleCopy::make(&description.path, dir).map_err(|error| {
                    HostError::InvalidArgument(format!("couldn't copy the bundle: {error}"))
                })?)
            }
            _ => None,
        };
        let path = copy
            .as_ref()
            .map_or(description.path.as_path(), BundleCopy::path);
        // A CLAP with a hosting chain is loaded with the host extension that hands the
        // chain on; everything else as its format loads it.
        let (plugin, chain) = match (&description.format, &options.chain) {
            (PluginFormat::Clap, Some(chain)) => {
                let nested = load_nested(path, &description.id, &options.host, chain)?;
                (InProcessPlugin::from(nested.instance), Some(nested.chain))
            }
            _ => (
                InProcessPlugin::load_from(path, description, &options.host)?,
                None,
            ),
        };
        let instance = Instance::Local(Box::new(plugin));
        Ok(loaded(instance, chain, copy))
    }

    /// An out-of-process plugin its helper has loaded.
    #[cfg(any(unix, windows))]
    fn from_remote(
        description: &PluginDescription,
        remote: nova_plugin_host::RemotePlugin,
    ) -> Self {
        Self {
            instance: Instance::Remote(remote),
            description: description.clone(),
            editor: EditorState::Closed,
            floating: None,
            embed_refused: false,
            _chain: None,
            _copy: None,
        }
    }

    /// The plugin as it was described when loaded.
    pub fn description(&self) -> &PluginDescription {
        &self.description
    }

    /// Where it runs.
    pub fn isolation(&self) -> Isolation {
        #[cfg(any(unix, windows))]
        if matches!(self.instance, Instance::Remote(_)) {
            return Isolation::OutOfProcess;
        }
        Isolation::InProcess
    }

    /// The plugin behind the format-independent interface.
    pub fn hosted(&self) -> &dyn HostedPlugin {
        match &self.instance {
            Instance::Local(plugin) => plugin.hosted(),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin,
        }
    }

    /// The plugin behind the format-independent interface, mutably.
    pub fn hosted_mut(&mut self) -> &mut dyn HostedPlugin {
        match &mut self.instance {
            Instance::Local(plugin) => plugin.hosted_mut(),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin,
        }
    }

    /// The plugin's display name, as it reports it now.
    pub fn name(&self) -> String {
        self.hosted().name()
    }

    /// The plugin's parameters, read from it on each call.
    pub fn params(&self) -> Vec<ParamInfo> {
        self.hosted().params()
    }

    /// A parameter's current value, in the format's own units; `None` for an unknown ID.
    pub fn param_value(&self, id: u32) -> Option<f64> {
        self.hosted().param_value(id)
    }

    /// A value (in the format's own units, as [`param_value`](Self::param_value)) as the
    /// plugin displays it: `"440 Hz"`.
    pub fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        self.hosted().param_to_text(id, value)
    }

    /// The value (in the format's own units) `text` names for parameter `id`, as the
    /// plugin reads it (see [`HostedPlugin::text_to_param`]); `None` when it can't.
    pub fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        self.hosted().text_to_param(id, text)
    }

    /// The note ports and their dialects, read from the plugin (see
    /// [`HostedPlugin::note_ports`]).
    pub fn note_ports(&self) -> NotePorts {
        self.hosted().note_ports()
    }

    /// Tells the plugin about the track it is on; whether it listens.
    pub fn set_track_info(&mut self, info: &TrackInfo) -> bool {
        self.hosted_mut().set_track_info(info)
    }

    /// Sets a parameter (in the format's own units); while active it reaches the audio
    /// half at its next block.
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::set_param`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        self.hosted_mut().set_param(id, value)
    }

    /// The plugin's state, as bytes [`load_state`](Self::load_state) takes back.
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::save_state`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn save_state(&self) -> Result<Vec<u8>, HostError> {
        self.hosted().save_state()
    }

    /// Restores state from [`save_state`](Self::save_state).
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::load_state`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        self.hosted_mut().load_state(bytes)
    }

    /// The plugin's own presets, then its preset files in the format's folders, for a
    /// browser. Out of process its own are asked of the helper.
    pub fn presets(&mut self) -> Vec<PluginPreset> {
        let mut presets = self.hosted_mut().presets();
        presets.extend(nova_plugin_host::preset_files(&self.description));
        presets
    }

    /// Loads a preset [`presets`](Self::presets) listed.
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::load_preset`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn load_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        self.hosted_mut().load_preset(preset)
    }

    /// Whether the plugin keeps presets the user saves through it (see
    /// [`HostedPlugin::can_save_presets`]).
    pub fn can_save_presets(&self) -> bool {
        self.hosted().can_save_presets()
    }

    /// Saves the plugin's state as its own preset `name`, replacing one of the user's of
    /// that name.
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::save_preset`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn save_preset(&mut self, name: &str) -> Result<PluginPreset, HostError> {
        self.hosted_mut().save_preset(name)
    }

    /// Deletes a preset [`save_preset`](Self::save_preset) made.
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::delete_preset`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn delete_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        self.hosted_mut().delete_preset(preset)
    }

    /// Asks for audio port layouts, all or none (inactive only); ports not named keep
    /// theirs. Read [`port_shapes`](Self::port_shapes) after for what the plugin took.
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::configure_ports`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer, and the plugin's
    /// own refusal as [`HostError::Remote`].
    pub fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        self.hosted_mut().configure_ports(requests)
    }

    /// Every audio port's channel count and layout, read from the plugin on each call
    /// (none while an out-of-process plugin's helper is down).
    pub fn port_shapes(&self) -> PortShapes {
        self.hosted().port_shapes()
    }

    /// Offline or realtime rendering, from now on (see [`HostedPlugin::set_offline`]).
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::set_offline`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        self.hosted_mut().set_offline(offline)
    }

    /// Activates the plugin at `sample_rate` (Hz) for blocks up to `max_block` frames and
    /// returns its audio half as a graph node; dropping the node deactivates it.
    ///
    /// # Errors
    ///
    /// As [`HostedPlugin::activate`]; out of process also [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when the helper is down or doesn't answer.
    pub fn activate(
        &mut self,
        sample_rate: f64,
        max_block: u32,
    ) -> Result<Box<dyn Node>, HostError> {
        self.hosted_mut().activate(sample_rate, max_block)
    }

    /// Runs the plugin's main-thread work and returns what it asked of the host. Call it
    /// regularly on the main thread. An in-process editor floating in the host's window is
    /// resized as it asks, and reported closed ([`HostRequest::GuiClosed`]) once the user
    /// closed its window, as the helper's are.
    pub fn poll(&mut self) -> Vec<HostRequest> {
        let mut requests = self.hosted_mut().poll();
        if let (Some(window), Instance::Local(plugin)) = (&self.floating, &mut self.instance) {
            for request in &requests {
                if let HostRequest::GuiResize { width, height } = *request {
                    if let Err(error) = plugin.set_editor_size(width, height) {
                        log::debug!("the floating editor refused the size it asked for: {error}");
                    }
                    window.resize(width, height);
                }
            }
            #[cfg(windows)]
            window.restack();
            if !window.is_open() {
                self.close_editor();
                requests.push(HostRequest::GuiClosed { destroyed: true });
            }
        }
        requests
    }

    /// The tail at `sample_rate`, in process or out; `None` when the plugin doesn't say
    /// (see [`HostedPlugin::tail`]).
    pub fn tail(&self, sample_rate: f64) -> Option<Tail> {
        self.hosted().tail(sample_rate)
    }

    /// Whether [`tail`](Self::tail) is the host's estimate rather than the plugin's own
    /// (a format that can't report one).
    pub fn tail_is_estimate(&self) -> bool {
        self.hosted().tail_is_estimate()
    }

    /// CLAP thread-rule violations the host caught (in-process CLAP, debug builds).
    pub fn thread_violations(&self) -> u32 {
        match &self.instance {
            Instance::Local(plugin) => plugin.thread_violations(),
            #[cfg(any(unix, windows))]
            Instance::Remote(_) => 0,
        }
    }

    /// How the helper process ended, while it is down.
    pub fn crash(&self) -> Option<CrashInfo> {
        match &self.instance {
            Instance::Local(_) => None,
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin.crash(),
        }
    }

    /// Late and skipped blocks of an out-of-process plugin in this activation.
    pub fn dropouts(&self) -> (u32, u32) {
        match &self.instance {
            Instance::Local(_) => (0, 0),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin.dropouts(),
        }
    }

    /// The process the plugin runs in: this one in process, the helper's out of process
    /// (`None` while it is down).
    pub fn process_id(&self) -> Option<u32> {
        match &self.instance {
            Instance::Local(_) => Some(std::process::id()),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin.process_id(),
        }
    }

    /// Ends an out-of-process plugin's helper as a crash would (testing crash handling).
    pub fn kill(&mut self) {
        #[cfg(any(unix, windows))]
        if let Instance::Remote(plugin) = &mut self.instance {
            plugin.kill();
        }
    }

    /// Whether the plugin has an editor.
    pub fn has_editor(&self) -> bool {
        match &self.instance {
            Instance::Local(plugin) => plugin.has_editor(),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin.has_gui(),
        }
    }

    /// Whether the editor is open, and how.
    pub fn editor_state(&self) -> EditorState {
        self.editor
    }

    /// Whether the editor can be embedded in the host's window: in process, and out of
    /// process where another process's window can be its parent (an X11 window on Linux,
    /// a cross-process child window on Windows) until the helper refuses (on Windows, where
    /// it then floats). macOS has no public way to show another process's view in a
    /// window: there it floats.
    pub fn can_embed_editor(&self) -> bool {
        match self.isolation() {
            Isolation::InProcess => true,
            Isolation::OutOfProcess => {
                cfg!(any(target_os = "linux", windows)) && !self.embed_refused
            }
        }
    }

    /// Whether the editor can float in a window of its own
    /// ([`open_floating_editor`](Self::open_floating_editor)): out of process on macOS and
    /// Windows (the helper's window), in process wherever the host has a window to give it.
    pub fn can_float_editor(&self) -> bool {
        match self.isolation() {
            Isolation::InProcess => window::SUPPORTED,
            Isolation::OutOfProcess => cfg!(any(target_os = "macos", windows)),
        }
    }

    /// Embeds the editor in `parent`; returns its size. Out of process the helper's plugin
    /// takes `parent` (an X11 window, or a window handle on Windows) as its parent; on
    /// Windows a helper that refuses ([`HostError::Remote`]) is remembered
    /// ([`can_embed_editor`](Self::can_embed_editor)), while one that timed out or crashed
    /// is asked again next time.
    ///
    /// # Errors
    ///
    /// - [`HostError::Unsupported`]: out of process on macOS, or the plugin has no editor.
    /// - [`HostError::InvalidArgument`]: the editor can't be embedded in a window of
    ///   `parent`'s kind.
    /// - [`HostError::Refused`] or [`HostError::Status`]: the plugin refused to create,
    ///   parent or size it.
    pub fn embed_editor(&mut self, parent: RawWindowHandle) -> Result<Size, HostError> {
        self.close_editor();
        let opened = match &mut self.instance {
            Instance::Local(plugin) => plugin.open_editor(parent).map(size),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => match parent {
                RawWindowHandle::Xlib(window) if cfg!(target_os = "linux") => {
                    #[allow(
                        clippy::unnecessary_cast,
                        reason = "an X11 window ID is a C `unsigned long`, 32 bits on some targets"
                    )]
                    let window = window.window as u64;
                    plugin.embed_editor(window).map(size)
                }
                RawWindowHandle::Win32(window) if cfg!(windows) => {
                    let embedded = plugin.embed_editor(window.hwnd.get() as u64).map(size);
                    self.embed_refused = refused_embedding(&embedded);
                    embedded
                }
                _ => Err(HostError::Unsupported(
                    "embedding an out-of-process editor on this platform",
                )),
            },
        };
        if opened.is_ok() {
            self.editor = if self.editor_has_own_window() {
                EditorState::OwnWindow
            } else {
                EditorState::Embedded
            };
        }
        opened
    }

    /// Opens the editor in a window of its own: the host's in process, the helper's out of
    /// process. It floats above ordinary windows, as DAWs float plugin windows.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] where it can't float
    /// ([`can_float_editor`](Self::can_float_editor)); the plugin's refusal to open its
    /// editor; out of process the helper's error, or [`HostError::Crashed`] or
    /// [`HostError::TimedOut`] when it is down or doesn't answer.
    pub fn open_floating_editor(&mut self, title: &str) -> Result<Size, HostError> {
        self.close_editor();
        match &mut self.instance {
            Instance::Local(plugin) => {
                let window = window::FloatingWindow::new(title)?;
                let opened = plugin.open_editor(window.parent())?;
                if plugin.editor_has_own_window() {
                    window.close();
                    self.editor = EditorState::OwnWindow;
                    return Ok(size(opened));
                }
                window.set_floating(true);
                // Above other windows only while one of the host's is in front.
                #[cfg(windows)]
                window.float_with(std::process::id());
                #[cfg(target_os = "macos")]
                window.set_hides_on_deactivate(true);
                window.show(opened.0, opened.1);
                self.floating = Some(window);
                self.editor = EditorState::Floating;
                Ok(size(opened))
            }
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => {
                let opened = plugin.open_editor(title).map(size)?;
                self.editor = if plugin.editor_has_own_window() {
                    EditorState::OwnWindow
                } else {
                    EditorState::Floating
                };
                Ok(opened)
            }
        }
    }

    /// Moves a floating editor's window (screen coordinates: AppKit's points on macOS, y
    /// up; physical pixels on Windows, y down) and raises it when `focus`. Does nothing unless a floating editor is open.
    ///
    /// # Errors
    ///
    /// The helper's error, or [`HostError::Crashed`] or [`HostError::TimedOut`] when it is
    /// down or doesn't answer.
    pub fn place_floating_editor(&mut self, x: f64, y: f64, focus: bool) -> Result<(), HostError> {
        if let Some(window) = &self.floating {
            window.place(x, y, focus);
            return Ok(());
        }
        match &mut self.instance {
            #[cfg(any(unix, windows))]
            // Following the rack's window doesn't wait on the helper.
            Instance::Remote(plugin) if self.editor == EditorState::Floating && !focus => {
                plugin.move_editor(x, y)
            }
            Instance::Remote(plugin) if self.editor == EditorState::Floating => {
                plugin.place_editor(x, y, focus)
            }
            _ => {
                let _ = (x, y, focus);
                Ok(())
            }
        }
    }

    /// Where a floating editor's window is: its top-left corner (screen coordinates), as [`place_floating_editor`](Self::place_floating_editor) takes it. `None`
    /// without one open, or when the helper doesn't answer (logged).
    pub fn floating_editor_position(&mut self) -> Option<(f64, f64)> {
        if let Some(window) = &self.floating {
            return Some(window.top_left());
        }
        match &mut self.instance {
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) if self.editor == EditorState::Floating => {
                plugin.editor_position().unwrap_or_else(|error| {
                    log::debug!("where the floating editor is: {error}");
                    None
                })
            }
            _ => None,
        }
    }

    /// The embedded editor, when one is open.
    fn embedded(&self) -> Option<&InProcessPlugin> {
        match &self.instance {
            Instance::Local(plugin) if self.editor == EditorState::Embedded => {
                Some(plugin.as_ref())
            }
            _ => None,
        }
    }

    /// The embedded editor out of process (Linux), when one is open.
    #[cfg(any(unix, windows))]
    fn embedded_remote(&self) -> Option<&nova_plugin_host::RemotePlugin> {
        match &self.instance {
            Instance::Remote(plugin) if self.editor == EditorState::Embedded => Some(plugin),
            _ => None,
        }
    }

    /// The embedded editor's current size.
    pub fn editor_size(&self) -> Option<Size> {
        #[cfg(any(unix, windows))]
        if let Some(remote) = self.embedded_remote() {
            return remote.embedded_editor_size().map(size);
        }
        self.embedded()?.editor_size().map(size)
    }

    /// How the embedded editor resizes.
    pub fn resize_hints(&self) -> ResizeHints {
        #[cfg(any(unix, windows))]
        let remote = self
            .embedded_remote()
            .and_then(nova_plugin_host::RemotePlugin::embedded_editor_hints);
        #[cfg(not(any(unix, windows)))]
        let remote = None;
        remote
            .or_else(|| {
                self.embedded()
                    .and_then(InProcessPlugin::editor_resize_hints)
            })
            .map_or(ResizeHints::FIXED, |hints| ResizeHints {
                horizontal: hints.horizontal,
                vertical: hints.vertical,
                aspect: hints.aspect,
            })
    }

    /// The nearest size the editor accepts (CLAP `adjust_size`; others as asked).
    pub fn adjust_editor_size(&self, wanted: Size) -> Size {
        match &self.instance {
            Instance::Local(plugin) => size(plugin.adjust_editor_size(wanted.width, wanted.height)),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) if self.editor == EditorState::Embedded => {
                size(plugin.adjust_embedded_editor_size(wanted.width, wanted.height))
            }
            #[cfg(any(unix, windows))]
            Instance::Remote(_) => wanted,
        }
    }

    /// Resizes the embedded editor to `wanted` (after the host resized its parent); ask
    /// [`adjust_editor_size`](Self::adjust_editor_size) first for a size it accepts.
    ///
    /// # Errors
    ///
    /// - [`HostError::Unsupported`]: out of process, or the plugin can't be resized (no
    ///   CLAP `gui.set_size`).
    /// - [`HostError::Refused`]: the editor refused the size.
    /// - [`HostError::InvalidArgument`]: no CLAP editor is open.
    pub fn set_editor_size(&mut self, wanted: Size) -> Result<(), HostError> {
        match &mut self.instance {
            Instance::Local(plugin) => plugin.set_editor_size(wanted.width, wanted.height),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) if self.editor == EditorState::Embedded => plugin
                .set_embedded_editor_size(wanted.width, wanted.height)
                .map(drop),
            #[cfg(any(unix, windows))]
            Instance::Remote(_) => Err(HostError::Unsupported("sizing a floating editor")),
        }
    }

    /// Passes the host's display scale down, to the helper's editor too. macOS editors
    /// work in points and read the backing scale from their window, so nothing is passed
    /// there. Whether the editor took it.
    pub fn set_editor_scale(&mut self, scale: f64) -> bool {
        if cfg!(target_os = "macos") {
            return false;
        }
        match &mut self.instance {
            Instance::Local(plugin) => plugin.set_editor_scale(scale),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin.set_editor_scale(scale),
        }
    }

    /// Closes the editor, embedded or floating; nothing when none is open.
    pub fn close_editor(&mut self) {
        if std::mem::replace(&mut self.editor, EditorState::Closed) == EditorState::Closed {
            return;
        }
        match &mut self.instance {
            Instance::Local(plugin) => {
                plugin.close_editor();
                // After the editor: it was the window's child.
                if let Some(window) = self.floating.take() {
                    window.close();
                }
            }
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => {
                if let Err(error) = plugin.close_editor() {
                    log::debug!("closing the floating editor: {error}");
                }
            }
        }
    }

    /// A floating editor, or one in its own window, the user closed.
    pub(crate) fn editor_closed(&mut self) {
        if matches!(self.editor, EditorState::Floating | EditorState::OwnWindow) {
            self.editor = EditorState::Closed;
        }
    }

    /// Whether the open editor is in a window it made itself.
    fn editor_has_own_window(&self) -> bool {
        match &self.instance {
            Instance::Local(plugin) => plugin.editor_has_own_window(),
            #[cfg(any(unix, windows))]
            Instance::Remote(plugin) => plugin.editor_has_own_window(),
        }
    }
}

impl Drop for LoadedPlugin {
    fn drop(&mut self) {
        self.close_editor();
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    #[test]
    fn only_the_helpers_refusal_to_embed_stands() {
        assert!(refused_embedding::<()>(&Err(HostError::Remote(
            "no embeddable editor".into()
        ))));
        assert!(!refused_embedding::<()>(&Err(HostError::Crashed(
            CrashInfo::default()
        ))));
        assert!(!refused_embedding::<()>(&Err(HostError::TimedOut {
            call: "embed_editor".into(),
            millis: 10_000,
        })));
        assert!(!refused_embedding(&Ok(())));
    }
}

// Out-of-process hosting is Unix-only.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn an_out_of_process_load_without_a_helper_says_how_to_get_one() {
        let description = PluginDescription {
            format: PluginFormat::Clap,
            id: "x".into(),
            name: "X".into(),
            vendor: String::new(),
            version: String::new(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: Vec::new(),
            path: "/nowhere/X.clap".into(),
            index: 0,
            clap_version: String::new(),
            modified: None,
            ports: None,
        };
        let options = LoadOptions {
            helper: Err(HelperError::Missing),
            ..LoadOptions::default()
        };
        let error = LoadedPlugin::load(&description, &options).err().unwrap();
        assert!(error.to_string().contains("nova-plugin-scanner"), "{error}");
        // A helper that was found and refused is named, with the reason.
        let refused = crate::helper::UntrustedHelper {
            path: "/shared/nova-plugin-scanner".into(),
            reason: "writable by other users (mode 777, group 20)".into(),
        };
        let options = LoadOptions {
            helper: Err(HelperError::Untrusted(vec![refused])),
            ..LoadOptions::default()
        };
        let error = LoadedPlugin::load(&description, &options).err().unwrap();
        assert!(
            error.to_string().ends_with(
                "no helper to run the plugin out of process: /shared/nova-plugin-scanner \
                 isn't used: writable by other users (mode 777, group 20)"
            ),
            "{error}"
        );
        // The recursion guard refuses before anything loads.
        let chain = HostingChain::default()
            .child("x")
            .unwrap()
            .child("x")
            .unwrap();
        let options = LoadOptions {
            chain: Some(chain),
            ..options
        };
        assert!(matches!(
            LoadedPlugin::load(&description, &options),
            Err(HostError::Recursion(_))
        ));
    }
}
