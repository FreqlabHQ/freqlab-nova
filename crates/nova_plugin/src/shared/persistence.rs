//! The state extension every format saves and loads through, and saving and restoring
//! state, presets and the editor window.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_params::state;
use nova_plugin_api::{
    PluginError, PluginResult, PluginStateExtension, PreparedStateSave, State, StateContext,
    StateKind,
};

use super::Shared;
use crate::data::DataMap;

/// Key under the editor state where Nova keeps its own editor settings.
pub(crate) const NOVA_EDITOR_KEY: &str = "nova";

/// Sets one of Nova's own editor settings (`editor.nova.<key>`). A restored or hand-edited
/// state can hold anything where an object belongs; that is replaced rather than indexed
/// into (indexing a non-object JSON value for writing panics).
pub(crate) fn set_nova_editor_setting(
    editor: &mut serde_json::Value,
    key: &str,
    value: serde_json::Value,
) {
    if !editor.is_object() {
        *editor = serde_json::Value::Object(Default::default());
    }
    if !editor[NOVA_EDITOR_KEY].is_object() {
        editor[NOVA_EDITOR_KEY] = serde_json::Value::Object(Default::default());
    }
    editor[NOVA_EDITOR_KEY][key] = value;
}

pub(crate) struct StateExtension {
    pub(crate) shared: Arc<Shared>,
}

/// The session's learned MIDI controllers, under the editor state's Nova key.
const MIDI_MAP_KEY: &str = "midiMap";

impl PluginStateExtension for StateExtension {
    fn save_state(&self) -> PluginResult<PreparedStateSave> {
        self.shared.remember_window();
        let not_saved = |error: &dyn std::fmt::Display| {
            PluginError::Message(format!("state not saved: {error}").into())
        };
        let json = self
            .shared
            .save_state_bytes()
            .map_err(|error| not_saved(&error))?;
        let bytes = state::for_host(json, self.shared.constants.compress_state)
            .map_err(|error| not_saved(&error))?;
        self.shared.pipeline.handoff.collect();
        Ok(PreparedStateSave::new(State { bytes }))
    }

    fn restore_state(&self, saved: State) -> PluginResult<()> {
        self.restore_state_in_context(saved, &StateContext::default())
    }

    fn restore_state_in_context(&self, saved: State, context: &StateContext) -> PluginResult<()> {
        // A preset file the host loads replaces the sound, not the session: bypass and the
        // editor's state stay, and the editor shows the preset's name.
        let preset = context.kind == Some(StateKind::Preset)
            || (context.kind.is_none()
                && (context.preset_name.is_some() || context.preset_path.is_some()));
        let mode = if preset {
            Restore::Preset
        } else {
            Restore::Session
        };
        self.shared
            .restore_state_bytes(&saved.bytes, mode)
            .map_err(|error| {
                // A rejected chunk leaves the current state untouched.
                log::warn!("{}: state not restored: {error}", self.shared.info.id);
                PluginError::InvalidState
            })?;
        let name = context.preset_name.clone().or_else(|| {
            context
                .preset_path
                .as_ref()
                .and_then(|path| path.file_stem())
                .map(|stem| stem.to_string_lossy().into_owned())
        });
        if preset && let Some(name) = name {
            self.shared.set_current_preset(&name);
        }
        Ok(())
    }
}

/// What a state load replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Restore {
    /// A host session: everything, editor state included.
    Session,
    /// A preset (user file, A/B, import): parameters and plugin data; bypass and the
    /// editor's own state stay, and the host re-reads the values.
    Preset,
}

impl Shared {
    /// `[main-thread]` Replaces the editor's own state (a JSON object). Nova's settings in
    /// it are Nova's, not the editor's: they stay, and the editor can't write them through
    /// `state`. Like the window's size, it doesn't mark the session changed: it is how the
    /// editor was left (a view, a scroll position), saved with the session's next save, and
    /// a host shouldn't ask to save a project that was only looked at.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn replace_editor_state(&self, mut state: serde_json::Value) {
        {
            let mut current = self.editor.state.lock();
            let nova = current[NOVA_EDITOR_KEY].take();
            if let Some(state) = state.as_object_mut() {
                state.remove(NOVA_EDITOR_KEY);
            }
            *current = state;
            if !nova.is_null() {
                current[NOVA_EDITOR_KEY] = nova;
            }
        }
    }

    /// `[main-thread]` Records the editor's size in `editor.nova.window` when the user
    /// changed it from plugin.toml's (and removes it otherwise), for the session.
    pub(crate) fn remember_window(&self) {
        let Some(resize) = self.editor.resize.get() else {
            return;
        };
        let size = resize.current_size();
        let mut editor = self.editor.state.lock();
        if (size.width, size.height) == self.info.ui.size {
            if let Some(nova) = editor
                .get_mut(NOVA_EDITOR_KEY)
                .and_then(serde_json::Value::as_object_mut)
            {
                nova.remove("window");
            }
        } else {
            set_nova_editor_setting(
                &mut editor,
                "window",
                serde_json::json!([size.width, size.height]),
            );
        }
    }

    /// `[main-thread]` The size a restored session's editor opens at (`editor.nova.window`,
    /// logical pixels), within the limits at its zoom (`editor.nova.userScale`).
    fn restore_window(&self) {
        let saved = self.editor.state.lock()[NOVA_EDITOR_KEY]["window"].clone();
        let size = match saved.as_array().map(Vec::as_slice) {
            Some([width, height]) => width.as_u64().zip(height.as_u64()),
            _ => None,
        };
        if let Some(resize) = self.editor.resize.get() {
            resize.set_user_scale(self.user_scale());
        }
        if let (Some(resize), Some((width, height))) = (self.editor.resize.get(), size) {
            resize.restore_size(nova_plugin_api::GuiSize {
                width: width.min(u64::from(u32::MAX)) as u32,
                height: height.min(u64::from(u32::MAX)) as u32,
            });
        } else if let Some(resize) = self.editor.resize.get() {
            let (width, height) = self.info.ui.size;
            resize.restore_size(nova_plugin_api::GuiSize { width, height });
        }
    }

    /// The user's editor zoom (`editor.nova.userScale`), 1 when unset.
    pub(crate) fn user_scale(&self) -> f64 {
        self.editor.state.lock()[NOVA_EDITOR_KEY]["userScale"]
            .as_f64()
            .filter(|scale| scale.is_finite() && *scale > 0.0)
            .unwrap_or(1.0)
    }

    /// `[main-thread]` The session state chunk (parameters, editor state, plugin data), or
    /// why it couldn't be written ([`state::save`]).
    pub(crate) fn save_state_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        let editor = self.editor.state.lock().clone();
        state::save(
            &self.params,
            self.info.id,
            self.info.state_version,
            editor,
            serde_json::Value::Object(self.data_to_save()),
        )
    }

    /// `[main-thread]` The plugin data, with what the main-thread side adds as the state is
    /// saved (`MainThread::save`).
    fn data_to_save(&self) -> DataMap {
        let mut data = self.pipeline.data.lock().clone();
        let Some(mut guard) = self.main_thread.plugin.try_lock() else {
            // A save from inside the main-thread side's own callback: what it holds can't
            // be asked for, so the plugin data alone is saved.
            log::warn!(
                "{}: saved from inside the main-thread side's callback; MainThread::save skipped",
                self.info.id
            );
            return data;
        };
        if let Some(main) = guard.as_mut() {
            self.with_main_context(|context| main.save(&mut data, context));
        }
        data
    }

    /// `[main-thread]` A MIDI map a learn or a forget changed goes into the session (the
    /// editor state, so presets don't carry it), and the editor and the host hear of it.
    pub(crate) fn save_midi_map_changes(&self) {
        if !self.midi.map.take_changed() {
            return;
        }
        let table = self
            .midi
            .map
            .to_json(|index| self.info.params.get(index).map(|param| param.id));
        set_nova_editor_setting(&mut self.editor.state.lock(), MIDI_MAP_KEY, table);
        self.editor.state_generation.fetch_add(1, Ordering::AcqRel);
        self.gestures.host_params.midi_mappings_changed();
        self.host.mark_dirty();
    }

    /// `[main-thread]` The session's MIDI map, or plugin.toml's defaults without one.
    fn restore_midi_map(&self) {
        let editor = self.editor.state.lock();
        self.midi.map.load_json(
            &editor[NOVA_EDITOR_KEY][MIDI_MAP_KEY],
            self.info.midi_map,
            |id| self.params.index_of(id),
        );
        drop(editor);
        self.gestures.host_params.midi_mappings_changed();
    }

    /// `[main-thread]` Loads a state chunk, migrating older versions. All or nothing: a
    /// chunk that fails to parse changes nothing.
    pub(crate) fn restore_state_bytes(&self, bytes: &[u8], mode: Restore) -> Result<(), String> {
        let migrate = self.constants.migrate;
        let chunk = state::parse(bytes, self.info.id, self.info.state_version, &migrate)
            .map_err(|error| error.to_string())?;
        self.apply_state(chunk, mode);
        Ok(())
    }

    /// `[main-thread]` Loads a parsed chunk: every state and preset load ends here.
    fn apply_state(&self, chunk: state::StateChunk, mode: Restore) {
        let bypass = self.info.bypass_index();
        let kept_bypass = bypass.map(|index| self.params.get_at(index));
        // One write, so the audio thread never takes half old, half new values.
        self.state_generation.write(|| {
            state::apply_params(&self.params, &chunk);
            if mode == Restore::Preset
                && let (Some(index), Some(value)) = (bypass, kept_bypass)
            {
                // A preset never bypasses the plugin.
                self.params.set_at(index, value);
            }
        });
        if mode == Restore::Session {
            *self.editor.state.lock() = if chunk.editor.is_object() {
                chunk.editor
            } else {
                serde_json::Value::Object(Default::default())
            };
            self.editor.state_generation.fetch_add(1, Ordering::AcqRel);
            self.restore_window();
            if self.midi.map.is_enabled() {
                self.restore_midi_map();
            }
        }
        let data = match chunk.extra {
            serde_json::Value::Object(map) => map,
            _ => DataMap::new(),
        };
        if !data.is_empty() && self.active.sample_rate() > 0.0 {
            // Prepared on the worker, which says when it's done.
            self.host
                .state
                .progress(nova_plugin_api::ProgressKind::StateLoad, Some(0.0));
        }
        self.set_data(data, true);
        if mode == Restore::Preset {
            self.gestures
                .host_params
                .rescan(nova_plugin_api::ParamRescanFlags::VALUES);
            self.host.mark_dirty();
        }
    }

    /// `[main-thread]` Loads one of the plugin's own presets (plugin.toml's): its values
    /// and plugin data as a preset load, so a parameter it doesn't list takes its default.
    pub(crate) fn apply_preset(&self, key: &str) -> Result<(), String> {
        let preset = self
            .info
            .presets
            .iter()
            .find(|preset| preset.key == key)
            .ok_or_else(|| format!("no preset {key:?}"))?;
        let extra = serde_json::from_str(preset.data)
            .map_err(|error| format!("preset {key:?}'s data isn't JSON: {error}"))?;
        let params = preset.params.iter();
        let chunk = state::StateChunk {
            nova: state::CHUNK_FORMAT,
            plugin: self.info.id.to_string(),
            version: self.info.state_version,
            params: params
                .map(|&(key, value)| (key.to_string(), value))
                .collect(),
            editor: serde_json::Value::Null,
            extra,
            choices: Default::default(),
        };
        self.apply_state(chunk, Restore::Preset);
        self.set_current_preset(key);
        Ok(())
    }

    /// `[main-thread]` Shows a parameter to the host under another name (`None` restores
    /// plugin.toml's), and asks the host to re-read parameter info (allowed while
    /// active). For controls whose meaning follows a mode.
    #[cfg(feature = "editor")]
    pub(crate) fn rename_param(&self, index: usize, name: Option<String>) -> Result<(), String> {
        {
            let mut names = self.name_overrides.lock();
            let slot = names
                .get_mut(index)
                .ok_or_else(|| format!("no parameter at index {index}"))?;
            if *slot == name {
                return Ok(());
            }
            *slot = name;
        }
        self.gestures
            .host_params
            .rescan(nova_plugin_api::ParamRescanFlags::INFO);
        Ok(())
    }

    /// `[main-thread]` Records the preset the editor shows as loaded (saved with the
    /// session).
    pub(crate) fn set_current_preset(&self, name: &str) {
        set_nova_editor_setting(
            &mut self.editor.state.lock(),
            "preset",
            serde_json::Value::String(name.to_string()),
        );
        self.editor.state_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// `[main-thread]` Saves the current state as a user preset: into the user preset
    /// folder under `name`, or at `path` (a save dialog's choice).
    pub(crate) fn save_user_preset(
        &self,
        name: &str,
        category: &str,
        path: Option<std::path::PathBuf>,
    ) -> Result<std::path::PathBuf, String> {
        let path = match path {
            // A path the user picked in a save dialog: its folder already exists.
            Some(path) => path,
            None => {
                // Only the user preset folder is ever created.
                let path = crate::user_presets::path_for(self.info, name)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| format!("{}: {error}", parent.display()))?;
                }
                path
            }
        };
        let state = self
            .save_state_bytes()
            .map_err(|error| format!("preset not saved: {error}"))?;
        let bytes = crate::user_presets::encode(self.info, name, category, &state)?;
        // Whole or not at all: a crash or a full disk mid-save must not leave half a
        // preset over the one the user had.
        nova_files::write_atomically(&path, &bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        self.set_current_preset(name);
        self.host.state.presets_changed();
        Ok(path)
    }

    /// `[main-thread]` Loads a user preset file (from the editor or the host's preset
    /// browser). Returns its name.
    pub(crate) fn load_user_preset(&self, path: &std::path::Path) -> Result<String, String> {
        let (file, state) = crate::user_presets::read(self.info, path)?;
        let bytes = serde_json::to_vec(&state).map_err(|error| error.to_string())?;
        self.restore_state_bytes(&bytes, Restore::Preset)?;
        self.set_current_preset(&file.name);
        Ok(file.name)
    }
}

#[cfg(test)]
mod tests {
    use nova_params::{ParamKind, ParamSpec};

    use super::*;

    struct NoHost;
    impl nova_plugin_api::HostParams for NoHost {
        fn request_flush(&self) {}
    }
    impl nova_plugin_api::HostState for NoHost {
        fn mark_dirty(&self) {}
    }
    impl nova_plugin_api::HostLifecycle for NoHost {
        fn request_restart(&self) {}
        fn request_process(&self) {}
        fn request_callback(&self) {}
    }

    static PARAMS: &[ParamSpec] = &[
        ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0),
        ParamSpec {
            choices: &["Saw", "Square", "Sine"],
            choice_keys: &["saw", "square", "sine"],
            ..ParamSpec::new("wave", ParamKind::Choice, 0.0, 2.0, 0.0)
        },
        ParamSpec {
            bypass: true,
            ..ParamSpec::new("bypass", ParamKind::Bool, 0.0, 1.0, 0.0)
        },
    ];
    static INFO: crate::PluginInfo = crate::PluginInfo {
        params: PARAMS,
        ..crate::offline::tests::INFO
    };

    fn shared() -> Arc<Shared> {
        Shared::bare(&INFO, Arc::new(NoHost), Arc::new(NoHost), Arc::new(NoHost))
    }

    /// xorshift64*, seeded so a failure reproduces.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound.max(1) as u64) as usize
        }
    }

    /// A damaged copy of a chunk: flipped bytes, a cut, or (in JSON) a value swapped for one
    /// of the wrong type or out of range.
    fn mutate(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
        const VALUES: &[&str] = &[
            "1e309",
            "-1e309",
            "18446744073709551616",
            "-1",
            "null",
            "\"x\"",
            "[]",
            "{}",
            "[90000,90000]",
            "[-1,1e300]",
            "true",
        ];
        let mut bytes = seed.to_vec();
        match rng.below(3) {
            0 => {
                for _ in 0..1 + rng.below(4) {
                    let at = rng.below(bytes.len());
                    bytes[at] = rng.next() as u8;
                }
            }
            1 => bytes.truncate(rng.below(bytes.len())),
            _ => {
                // A value starts after a ':' or ',' in the JSON.
                let marks: Vec<usize> = (0..bytes.len())
                    .filter(|&at| matches!(bytes[at], b':' | b','))
                    .collect();
                if let Some(&at) = marks.get(rng.below(marks.len())) {
                    let end = (at + 1..bytes.len())
                        .find(|&end| matches!(bytes[end], b',' | b'}' | b']'))
                        .unwrap_or(bytes.len());
                    let value = VALUES[rng.below(VALUES.len())].as_bytes();
                    bytes.splice(at + 1..end, value.iter().copied());
                }
            }
        }
        bytes
    }

    fn values(shared: &Shared) -> Vec<f64> {
        (0..PARAMS.len())
            .map(|index| shared.params.get_at(index))
            .collect()
    }

    #[test]
    fn damaged_state_loads_whole_or_not_at_all_and_never_panics() {
        let source = shared();
        source.params.set_at(0, -6.0);
        source.params.set_at(1, 2.0);
        source.set_data(
            serde_json::json!({ "sample": "kick.wav", "table": [0.25, 0.5] })
                .as_object()
                .cloned()
                .unwrap(),
            false,
        );
        set_nova_editor_setting(
            &mut source.editor.state.lock(),
            "userScale",
            serde_json::json!(1.5),
        );
        set_nova_editor_setting(
            &mut source.editor.state.lock(),
            "window",
            serde_json::json!([800, 500]),
        );
        let plain = source.save_state_bytes().unwrap();
        let packed = state::compress(&plain).unwrap();

        let target = shared();
        let mut rng = Rng(0x7374_6174_6531);
        let mut loaded = 0;
        for round in 0..6_000 {
            let seed = if round % 4 == 3 { &packed } else { &plain };
            let bytes = mutate(seed, &mut rng);
            let mode = if round % 3 == 0 {
                Restore::Preset
            } else {
                Restore::Session
            };
            let before = values(&target);
            match target.restore_state_bytes(&bytes, mode) {
                Ok(()) => {
                    loaded += 1;
                    for (spec, value) in PARAMS.iter().zip(values(&target)) {
                        assert!(
                            value.is_finite() && (spec.min..=spec.max).contains(&value),
                            "{}: {value}",
                            spec.key
                        );
                    }
                    let scale = target.user_scale();
                    assert!(scale.is_finite() && scale > 0.0, "{scale}");
                }
                Err(_) => assert_eq!(values(&target), before, "a refused chunk changes nothing"),
            }
        }
        assert!(
            loaded > 100,
            "the mutations still leave loadable chunks ({loaded})"
        );
    }

    #[test]
    fn a_built_in_preset_loads_as_a_preset_file_does() {
        static PARAMS: &[ParamSpec] = &[
            ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0),
            ParamSpec::new("tone", ParamKind::Float, 0.0, 1.0, 0.5),
            ParamSpec {
                bypass: true,
                ..ParamSpec::new("bypass", ParamKind::Bool, 0.0, 1.0, 0.0)
            },
            ParamSpec {
                readonly: true,
                ..ParamSpec::new("reduction", ParamKind::Float, 0.0, 1.0, 0.0)
            },
        ];
        static INFO: crate::PluginInfo = crate::PluginInfo {
            params: PARAMS,
            presets: &[crate::info::Preset {
                key: "warm",
                name: "Warm",
                category: "",
                description: "",
                params: &[("gain", -6.0)],
                data: r#"{"sample":"kick.wav"}"#,
            }],
            ..crate::offline::tests::INFO
        };
        let shared = Shared::bare(&INFO, Arc::new(NoHost), Arc::new(NoHost), Arc::new(NoHost));
        for (index, value) in [3.0, 0.9, 1.0, 0.25].into_iter().enumerate() {
            shared.params.set_at(index, value);
        }
        shared.apply_preset("warm").unwrap();
        assert_eq!(shared.params.get_at(0), -6.0);
        assert_eq!(shared.params.get_at(1), 0.5, "unlisted: its default");
        assert_eq!(shared.params.get_at(2), 1.0, "a preset doesn't un-bypass");
        assert_eq!(
            shared.params.get_at(3),
            0.25,
            "an output keeps what the DSP wrote"
        );
        assert_eq!(shared.pipeline.data.lock()["sample"], "kick.wav");
        assert_eq!(
            shared.editor.state.lock()[NOVA_EDITOR_KEY]["preset"],
            "warm"
        );
        assert_eq!(
            shared.apply_preset("cold").unwrap_err(),
            r#"no preset "cold""#
        );
    }

    #[test]
    fn a_built_in_preset_whose_data_is_not_json_is_an_error_and_changes_nothing() {
        static PARAMS: &[ParamSpec] = &[ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0)];
        static INFO: crate::PluginInfo = crate::PluginInfo {
            params: PARAMS,
            presets: &[crate::info::Preset {
                key: "broken",
                name: "Broken",
                category: "",
                description: "",
                params: &[("gain", -6.0)],
                data: "{",
            }],
            ..crate::offline::tests::INFO
        };
        let shared = Shared::bare(&INFO, Arc::new(NoHost), Arc::new(NoHost), Arc::new(NoHost));
        shared.params.set_at(0, 3.0);
        shared
            .pipeline
            .data
            .lock()
            .insert("sample".into(), "kick.wav".into());
        let error = shared.apply_preset("broken").unwrap_err();
        assert!(
            error.starts_with(r#"preset "broken"'s data isn't JSON"#),
            "{error}"
        );
        assert_eq!(shared.params.get_at(0), 3.0);
        assert_eq!(shared.pipeline.data.lock()["sample"], "kick.wav");
    }

    #[test]
    fn a_preset_the_host_loads_from_a_file_keeps_bypass_and_shows_its_name() {
        let shared = shared();
        let state = StateExtension {
            shared: shared.clone(),
        };
        shared.params.set_at(0, -6.0);
        let saved = state.save_state().unwrap().state;
        shared.params.set_at(0, 3.0);
        shared.params.set_at(2, 1.0);
        let preset = StateContext {
            preset_name: Some("Warm".into()),
            ..StateContext::default()
        };
        state
            .restore_state_in_context(saved.clone(), &preset)
            .unwrap();
        assert_eq!(shared.params.get_at(0), -6.0);
        assert_eq!(
            shared.params.get_at(2),
            1.0,
            "a preset doesn't bypass or un-bypass"
        );
        assert_eq!(
            shared.editor.state.lock()[NOVA_EDITOR_KEY]["preset"],
            "Warm",
            "the editor shows the host's preset"
        );
        let project = StateContext {
            kind: Some(StateKind::Project),
            ..StateContext::default()
        };
        state.restore_state_in_context(saved, &project).unwrap();
        assert_eq!(
            shared.params.get_at(2),
            0.0,
            "a project restores everything"
        );
    }

    #[cfg(any(feature = "editor", feature = "native-editor"))]
    #[test]
    fn the_editors_own_state_is_saved_without_marking_the_session_changed() {
        use std::sync::atomic::{AtomicU32, Ordering};
        #[derive(Default)]
        struct Marks(AtomicU32);
        impl nova_plugin_api::HostState for Marks {
            fn mark_dirty(&self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let marks = Arc::new(Marks::default());
        let first = Shared::bare(&INFO, Arc::new(NoHost), marks.clone(), Arc::new(NoHost));
        // The user switched to another view: a host shouldn't ask to save for that.
        first.replace_editor_state(serde_json::json!({ "view": "test" }));
        assert_eq!(marks.0.load(Ordering::Relaxed), 0);
        // The next save still has it, and a reopened session gets it back.
        let saved = first.save_state_bytes().unwrap();
        let reopened = shared();
        reopened
            .restore_state_bytes(&saved, Restore::Session)
            .unwrap();
        assert_eq!(reopened.editor.state.lock()["view"], "test");
        // Plugin data is the plugin's state: changing it marks the session.
        crate::midi_ci::CiState::set_data(&*first, DataMap::new());
        assert_eq!(marks.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_host_saves_a_user_preset_where_the_user_chose_and_loads_it_back() {
        use nova_plugin_api::PluginPresetLoadExtension;
        let shared = shared();
        let presets = crate::shared::PresetLoadExtension(shared.clone());
        let folder = std::env::temp_dir().join(format!("nova-host-preset-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("Loud.novapreset");
        shared.params.set_at(0, 6.0);
        presets.save_user_preset("Loud", &path).unwrap();
        shared.params.set_at(0, -30.0);
        let location = path.to_string_lossy().into_owned();
        presets.load_preset(Some(&location), "").unwrap();
        assert_eq!(shared.params.get_at(0), 6.0);
        assert!(
            presets
                .save_user_preset("Nowhere", &folder.join("missing/x.novapreset"))
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&folder);
    }
}
