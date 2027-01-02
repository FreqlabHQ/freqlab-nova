//! The app with a plugin that has every capability the app's menus serve: presets, its own
//! menu items, bus configurations, several main layouts, a side-chain and an aux output,
//! a latency and an audio workgroup to be told. Audio runs on the null device.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use nova_plugin_api::{
    ActivateContext, ActivateResult, ActiveProcessor, AudioPortConfigRequest, AudioPortFlags,
    AudioPortInfo, AudioPortType, AudioPortsConfig, AudioWorkgroup, ContextMenuItem,
    ContextMenuTarget, HostGui, HostState, InactiveProcessor, LogConfig, NoteDialects,
    NotePortInfo, ParamFlushContext, ParamInfo, PluginAudioPortsActivationExtension,
    PluginAudioPortsConfigExtension, PluginAudioPortsExtension, PluginAudioWorkgroupExtension,
    PluginConfigurableAudioPortsExtension, PluginContextMenuExtension, PluginDescriptor,
    PluginEntry, PluginError, PluginFactory, PluginInstance, PluginInstanceContext,
    PluginLatencyExtension, PluginNotePortsExtension, PluginParamsQuery, PluginPresetLoadExtension,
    PluginResult, PresetDescriptor, ProcessContext, ProcessStatus, TransportRequest, UserPreset,
};
use parking_lot::Mutex;

use super::*;
use crate::menu::{AppMenu, MenuAction, MenuEntry, MenuOutcome};
use crate::routing::PortRoute;

const ID: &str = "nova.test.standalone-app";

/// What the plugin was asked, and what it is now.
#[derive(Default)]
pub(crate) struct Plugin {
    /// The main output's width.
    main_width: AtomicU32,
    /// The bus configuration: 1 has the main ports only, 2 adds the aux output.
    config: AtomicU32,
    loaded: Mutex<Vec<(Option<String>, String)>>,
    performed: Mutex<Vec<(ContextMenuTarget, u32)>>,
    activation: Mutex<Vec<(bool, u32, bool)>>,
    workgroups: Mutex<Vec<bool>>,
    preset_folder: Mutex<PathBuf>,
    host_gui: Mutex<Option<Arc<dyn HostGui>>>,
}

struct Entry(Arc<Plugin>);

static PRESETS: [PresetDescriptor; 2] = [
    PresetDescriptor {
        plugin_id: c"nova.test.standalone-app",
        load_key: c"init",
        name: c"Init",
        category: c"",
        description: c"",
        creator: c"",
        tags: &[],
    },
    PresetDescriptor {
        plugin_id: c"nova.test.standalone-app",
        load_key: c"pad",
        name: c"Warm Pad",
        category: c"Pads",
        description: c"",
        creator: c"",
        tags: &[],
    },
];

impl PluginEntry for Entry {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        None
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }

    fn presets(&self) -> &'static [PresetDescriptor] {
        &PRESETS
    }
}

impl PluginFactory for Entry {
    fn plugin_count(&self) -> u32 {
        1
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        (index == 0).then(|| PluginDescriptor {
            id: ID,
            name: "Nova App Test",
            ..nova_format_runtime::testing::descriptor()
        })
    }

    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        *self.0.host_gui.lock() = Some(context.host_gui.clone());
        (plugin_id == ID).then(|| Box::new(Instance(self.0.clone())) as Box<dyn PluginInstance>)
    }
}

struct Instance(Arc<Plugin>);
struct Processor;

impl ActiveProcessor for Processor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn process(&mut self, _context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

impl InactiveProcessor for Processor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

/// `Arc<Plugin>` as each extension.
struct Ext(Arc<Plugin>);

impl PluginInstance for Instance {
    fn initialize_processor(&mut self) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(Processor))
    }

    fn activate(
        &mut self,
        _context: ActivateContext,
        _processor: Box<dyn InactiveProcessor>,
    ) -> PluginResult<ActivateResult> {
        Ok(ActivateResult::new(Box::new(Processor)))
    }

    fn deactivate(
        &mut self,
        _processor: Box<dyn ActiveProcessor>,
    ) -> PluginResult<Box<dyn InactiveProcessor>> {
        Ok(Box::new(Processor))
    }

    fn params(&self) -> Arc<dyn PluginParamsQuery> {
        Arc::new(Ext(self.0.clone()))
    }

    fn audio_ports(&self) -> Option<Arc<dyn PluginAudioPortsExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn configurable_audio_ports(&self) -> Option<Arc<dyn PluginConfigurableAudioPortsExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn audio_ports_config(&self) -> Option<Arc<dyn PluginAudioPortsConfigExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn audio_ports_activation(&self) -> Option<Arc<dyn PluginAudioPortsActivationExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn note_ports(&self) -> Option<Arc<dyn PluginNotePortsExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn context_menu(&self) -> Option<Arc<dyn PluginContextMenuExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn preset_load(&self) -> Option<Arc<dyn PluginPresetLoadExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn audio_workgroup(&self) -> Option<Arc<dyn PluginAudioWorkgroupExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }

    fn latency(&self) -> Option<Arc<dyn PluginLatencyExtension>> {
        Some(Arc::new(Ext(self.0.clone())))
    }
}

impl PluginParamsQuery for Ext {
    fn count(&self) -> u32 {
        1
    }

    fn get_info(&self, index: u32) -> Option<ParamInfo> {
        (index == 0).then(|| ParamInfo {
            id: 1,
            name: "Gain".into(),
            module: String::new(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.5,
            flags: Default::default(),
        })
    }

    fn get_value(&self, _param_id: u32) -> PluginResult<f64> {
        Ok(0.5)
    }

    fn value_to_text(&self, _param_id: u32, value: f64) -> PluginResult<String> {
        Ok(format!("{value}"))
    }

    fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
        Err(PluginError::InvalidParameter)
    }
}

impl PluginAudioPortsExtension for Ext {
    fn audio_port_count(&self, is_input: bool) -> u32 {
        if is_input || self.0.config.load(Ordering::Relaxed) == 2 {
            2
        } else {
            1
        }
    }

    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo> {
        if index >= self.audio_port_count(is_input) {
            return None;
        }
        let main_width = self.0.main_width.load(Ordering::Relaxed);
        let channels = if index == 0 { main_width } else { 2 };
        Some(AudioPortInfo {
            id: index,
            name: match (is_input, index) {
                (true, 0) => "In",
                (true, _) => "Side-chain",
                (false, 0) => "Out",
                (false, _) => "Aux",
            }
            .into(),
            flags: AudioPortFlags {
                is_main: index == 0,
                ..AudioPortFlags::default()
            },
            channel_count: channels,
            port_type: if channels == 1 {
                AudioPortType::Mono
            } else {
                AudioPortType::Stereo
            },
            in_place_pair: None,
            default_active: true,
        })
    }
}

impl PluginConfigurableAudioPortsExtension for Ext {
    /// Mono or stereo main ports, the input as wide as the output.
    fn can_apply_audio_port_configuration(&self, requests: &[AudioPortConfigRequest]) -> bool {
        let width = requests.first().map_or(0, |request| request.channel_count);
        requests.iter().all(|request| {
            request.port_index == 0
                && request.port_type != AudioPortType::Ambisonic
                && request.channel_count == width
                && (width == 1 || width == 2)
        })
    }

    fn apply_audio_port_configuration(
        &self,
        requests: &[AudioPortConfigRequest],
    ) -> PluginResult<()> {
        if !self.can_apply_audio_port_configuration(requests) {
            return Err(PluginError::InvalidParameter);
        }
        self.0
            .main_width
            .store(requests[0].channel_count, Ordering::Relaxed);
        Ok(())
    }
}

impl PluginAudioPortsConfigExtension for Ext {
    fn config_count(&self) -> u32 {
        2
    }

    fn config(&self, index: u32) -> Option<AudioPortsConfig> {
        let (id, name, outputs) = match index {
            0 => (1, "Main", 1),
            1 => (2, "Main + Aux", 2),
            _ => return None,
        };
        Some(AudioPortsConfig {
            id,
            name: name.into(),
            input_port_count: 2,
            output_port_count: outputs,
            main_input: None,
            main_output: None,
        })
    }

    fn select(&self, config_id: u32) -> bool {
        let known = config_id == 1 || config_id == 2;
        if known {
            self.0.config.store(config_id, Ordering::Relaxed);
        }
        known
    }

    fn current_config(&self) -> Option<u32> {
        Some(self.0.config.load(Ordering::Relaxed))
    }

    fn config_port_info(&self, _: u32, _: u32, _: bool) -> Option<AudioPortInfo> {
        None
    }
}

impl PluginAudioPortsActivationExtension for Ext {
    fn set_active(&self, is_input: bool, port_index: u32, active: bool) -> bool {
        self.0
            .activation
            .lock()
            .push((is_input, port_index, active));
        true
    }
}

impl PluginNotePortsExtension for Ext {
    fn note_port_count(&self, is_input: bool) -> u32 {
        u32::from(!is_input)
    }

    fn note_port_info(&self, index: u32, is_input: bool) -> Option<NotePortInfo> {
        (index == 0 && !is_input).then(|| NotePortInfo {
            id: 0,
            supported_dialects: NoteDialects::MIDI | NoteDialects::MIDI_MPE,
            preferred_dialect: NoteDialects::MIDI,
            name: "Out".into(),
            midi_channels: 16,
        })
    }
}

impl PluginContextMenuExtension for Ext {
    fn items(&self, target: ContextMenuTarget) -> Vec<ContextMenuItem> {
        let entry = |label: &str, action_id| ContextMenuItem::Entry {
            label: label.into(),
            action_id,
            enabled: true,
            checked: false,
        };
        match target {
            ContextMenuTarget::Global => vec![entry("Randomise", 10)],
            ContextMenuTarget::Param(1) => vec![entry("MIDI Learn", 1)],
            ContextMenuTarget::Param(_) => Vec::new(),
        }
    }

    fn perform(&self, target: ContextMenuTarget, action_id: u32) -> bool {
        self.0.performed.lock().push((target, action_id));
        true
    }
}

impl PluginPresetLoadExtension for Ext {
    fn load_preset(&self, location: Option<&str>, load_key: &str) -> PluginResult<()> {
        if location.is_none() && load_key == "missing" {
            return Err(PluginError::InvalidParameter);
        }
        self.0
            .loaded
            .lock()
            .push((location.map(str::to_owned), load_key.to_owned()));
        Ok(())
    }

    fn user_presets(&self) -> Vec<UserPreset> {
        let folder = self.0.preset_folder.lock().clone();
        let mut presets: Vec<UserPreset> = std::fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| UserPreset {
                name: crate::presets::preset_name(&entry.path()),
                path: entry.path(),
            })
            .collect();
        presets.sort_by(|a, b| a.name.cmp(&b.name));
        presets
    }

    fn user_preset_folder(&self) -> Option<PathBuf> {
        Some(self.0.preset_folder.lock().clone())
    }

    fn save_user_preset(&self, name: &str, path: &Path) -> PluginResult<()> {
        std::fs::write(path, name).map_err(|error| PluginError::Message(error.to_string().into()))
    }
}

impl PluginAudioWorkgroupExtension for Ext {
    fn workgroup_changed(&self, workgroup: Option<AudioWorkgroup>) {
        self.0.workgroups.lock().push(workgroup.is_some());
    }
}

impl PluginLatencyExtension for Ext {
    fn latency_frames(&self) -> u32 {
        64
    }
}

/// A test's own settings and preset folders, removed when it ends.
pub(crate) struct Folders(PathBuf);

impl Folders {
    /// Where the app keeps its settings.
    #[cfg(target_os = "linux")]
    pub(crate) fn settings_file(&self) -> PathBuf {
        self.0.join("settings").join("standalone.json")
    }

    pub(crate) fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("nova-standalone-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("presets")).unwrap();
        Self(dir)
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn launch(folders: &Folders) -> (App, Arc<Plugin>) {
    let plugin = Arc::new(Plugin::default());
    plugin.main_width.store(2, Ordering::Relaxed);
    plugin.config.store(2, Ordering::Relaxed);
    *plugin.preset_folder.lock() = folders.0.join("presets");
    let entry: &'static Entry = Box::leak(Box::new(Entry(plugin.clone())));
    let mut app = App::with_settings_dir(
        entry,
        StandaloneConfig {
            plugin_id: None,
            audio_input: true,
        },
        LaunchOptions {
            no_audio: true,
            ..LaunchOptions::default()
        },
        Some(folders.0.join("settings")),
    )
    .unwrap();
    app.start();
    assert!(app.stream_info().is_some(), "{:?}", app.audio_error());
    (app, plugin)
}

fn titles(entries: &[MenuEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| match entry {
            MenuEntry::Item { title, checked, .. } => {
                format!("{}{title}", if *checked { "✓ " } else { "" })
            }
            MenuEntry::Separator => "-".into(),
            MenuEntry::Submenu { title, .. } => format!("{title} ▸"),
        })
        .collect()
}

fn action_named(entries: &[MenuEntry], name: &str) -> MenuAction {
    entries
        .iter()
        .find_map(|entry| match entry {
            MenuEntry::Item {
                title,
                action: Some(action),
                ..
            } if title.trim_start_matches("✓ ") == name => Some(action.clone()),
            MenuEntry::Submenu { entries, .. } => Some(action_named(entries, name)),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_plugin_with_every_capability_gets_every_menu() {
    let folders = Folders::new("menus");
    let (mut app, _plugin) = launch(&folders);
    assert_eq!(
        app.app_menus(),
        vec![
            AppMenu::Presets,
            AppMenu::Plugin,
            AppMenu::BusConfig,
            AppMenu::MainLayout,
            AppMenu::InputRouting,
            AppMenu::OutputRouting,
        ]
    );
    assert_eq!(app.plugin_latency, 64);
    app.shutdown();
}

#[test]
fn presets_load_from_the_menu_and_a_saved_one_is_listed_and_ticked() {
    let folders = Folders::new("presets");
    let (mut app, plugin) = launch(&folders);
    let entries = app.menu_entries(AppMenu::Presets);
    assert_eq!(
        titles(&entries),
        vec!["Init", "Pads ▸", "-", "Save Preset As…"]
    );
    let outcome = app.perform_menu_action(action_named(&entries, "Warm Pad"));
    assert_eq!(outcome, MenuOutcome::Done);
    assert_eq!(*plugin.loaded.lock(), vec![(None, "pad".to_string())]);
    let MenuEntry::Submenu { entries: pads, .. } = &app.menu_entries(AppMenu::Presets)[1] else {
        panic!("a category submenu");
    };
    assert_eq!(titles(pads), vec!["✓ Warm Pad"]);

    // Save Preset As asks where, in the plugin's folder; the file is then listed and ticked.
    let folder = folders.0.join("presets");
    assert_eq!(
        app.perform_menu_action(MenuAction::SavePreset),
        MenuOutcome::ChoosePresetFile(Some(folder.clone()))
    );
    app.save_user_preset(&folder.join("Mine")).unwrap();
    assert_eq!(
        std::fs::read_to_string(folder.join("Mine.novapreset")).unwrap(),
        "Mine"
    );
    assert_eq!(
        titles(&app.menu_entries(AppMenu::Presets)),
        vec!["Init", "Pads ▸", "-", "✓ Mine", "-", "Save Preset As…"]
    );

    // A preset the plugin refuses is reported.
    assert!(matches!(
        app.perform_menu_action(MenuAction::FactoryPreset("missing".into())),
        MenuOutcome::Failed(..)
    ));
    // A preset the plugin loads from its own browser is ticked.
    app.host.preset_loaded("init");
    assert_eq!(titles(&app.menu_entries(AppMenu::Presets))[0], "✓ Init");
    app.shutdown();
}

#[test]
fn the_plugins_own_items_and_its_parameter_menu_reach_the_plugin() {
    let folders = Folders::new("items");
    let (mut app, plugin) = launch(&folders);
    let entries = app.menu_entries(AppMenu::Plugin);
    assert_eq!(titles(&entries), vec!["Randomise"]);
    app.perform_menu_action(action_named(&entries, "Randomise"));
    assert_eq!(
        *plugin.performed.lock(),
        vec![(ContextMenuTarget::Global, 10)]
    );

    let host_gui = plugin.host_gui.lock().clone().unwrap();
    let shows = host_gui.popup_param_menu(1, 30, 40);
    assert_eq!(shows, cfg!(any(target_os = "macos", windows)));
    // No items for this one: the editor shows its own menu.
    assert!(!host_gui.popup_param_menu(2, 30, 40));
    let popup = app.tick().popup;
    if shows {
        let popup = popup.unwrap();
        assert_eq!((popup.x, popup.y), (30, 40));
        assert_eq!(titles(&popup.entries), vec!["MIDI Learn"]);
        app.perform_menu_action(action_named(&popup.entries, "MIDI Learn"));
        assert_eq!(plugin.performed.lock()[1], (ContextMenuTarget::Param(1), 1));
    } else {
        assert_eq!(popup, None);
    }
    app.shutdown();
}

#[test]
fn bus_configurations_and_layouts_reopen_the_stream_for_the_new_ports_and_are_kept() {
    let folders = Folders::new("layouts");
    let (mut app, plugin) = launch(&folders);
    assert_eq!(
        titles(&app.menu_entries(AppMenu::BusConfig)),
        vec!["Main", "✓ Main + Aux"]
    );
    assert_eq!(
        titles(&app.menu_entries(AppMenu::MainLayout)),
        vec!["Mono", "✓ Stereo"]
    );

    let main_only = action_named(&app.menu_entries(AppMenu::BusConfig), "Main");
    assert_eq!(app.perform_menu_action(main_only), MenuOutcome::Done);
    assert_eq!(app.layout().outputs, vec![2]);
    let mono = action_named(&app.menu_entries(AppMenu::MainLayout), "Mono");
    assert_eq!(app.perform_menu_action(mono), MenuOutcome::Done);
    assert_eq!(
        (app.layout().inputs.clone(), app.layout().outputs.clone()),
        (vec![1, 2], vec![1])
    );
    assert!(app.layout().mono_to_stereo);
    assert!(app.stream_info().is_some(), "audio runs again");
    app.shutdown();

    // The next launch takes them again.
    plugin.main_width.store(2, Ordering::Relaxed);
    let (mut app, _plugin) = launch(&folders);
    assert_eq!(app.settings.bus_config, Some(1));
    assert_eq!(app.layout().outputs, vec![1]);
    app.shutdown();
}

#[test]
fn ports_are_routed_to_the_device_channels_chosen_and_one_routed_off_is_switched_off() {
    let folders = Folders::new("routing");
    let (mut app, plugin) = launch(&folders);
    // The null device is stereo: the aux output, after the main one, isn't heard until
    // it is routed onto the device.
    let outputs = app.menu_entries(AppMenu::OutputRouting);
    assert_eq!(titles(&outputs), vec!["Out ▸", "Aux ▸"]);
    let MenuEntry::Submenu { entries: aux, .. } = &outputs[1] else {
        panic!("a port submenu");
    };
    assert_eq!(titles(aux), vec!["✓ Automatic (3–4)", "Off", "-", "1–2"]);

    app.perform_menu_action(action_named(aux, "1–2"));
    assert_eq!(app.layout().output_routes, vec![Some(0), Some(0)]);
    plugin.activation.lock().clear();
    app.perform_menu_action(MenuAction::Route {
        is_input: true,
        port: 1,
        route: PortRoute::Off,
    });
    assert_eq!(app.layout().input_routes, vec![Some(0), None]);
    let activation = plugin.activation.lock().clone();
    assert!(activation.contains(&(true, 1, false)), "{activation:?}");
    assert!(activation.contains(&(false, 1, true)), "{activation:?}");
    assert_eq!(app.settings.routing.route(true, 1), PortRoute::Off);
    app.shutdown();
}

#[test]
fn the_plugin_hears_of_the_streams_workgroup_at_each_activation_and_of_none_after() {
    let folders = Folders::new("workgroup");
    let (mut app, plugin) = launch(&folders);
    app.restart_audio();
    app.stop_audio();
    // The null device has no workgroup: the plugin is told so before each activation and
    // after each stream.
    assert_eq!(*plugin.workgroups.lock(), vec![false; 4]);
    app.shutdown();
}

#[test]
fn the_plugins_transport_requests_move_loop_and_record() {
    let folders = Folders::new("transport");
    let (mut app, plugin) = launch(&folders);
    let host_gui = plugin.host_gui.lock().clone().unwrap();
    for request in [
        TransportRequest::LoopRegion(4.0, 8.0),
        TransportRequest::EnableLoop(true),
        TransportRequest::Record(true),
        TransportRequest::Jump(2.0),
    ] {
        assert!(host_gui.request_transport(request));
    }
    app.tick();
    assert!(app.transport.is_looping() && app.transport.is_recording());
    assert_eq!(app.transport.loop_region(), Some((4.0, 12.0)));
    host_gui.request_transport(TransportRequest::ToggleLoop);
    host_gui.request_transport(TransportRequest::ToggleRecord);
    app.tick();
    assert!(!app.transport.is_looping() && !app.transport.is_recording());
    app.shutdown();
}
