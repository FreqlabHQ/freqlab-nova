//! What the standalone remembers between launches: `standalone.json` in
//! `<config dir>/Freqlab Nova/<plugin id>/` (`~/Library/Application Support` on macOS,
//! `%APPDATA%` on Windows, `$XDG_CONFIG_HOME` on Linux), written atomically, and the
//! plugin's state beside it in `state.bin`.
//!
//! Devices and MIDI ports are kept by their stable ID and their name: a device is found by
//! ID first, then by name (a USB interface on another port can get a new ID on some
//! systems, and an ID copied between machines never matches).
//!
//! `NOVA_STANDALONE_SETTINGS_DIR` puts both files in another folder (tests, and a second
//! setup of the same app).

use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use nova_audio_device::DeviceInfo;
use nova_midi_device::MidiPortInfo;
use serde::{Deserialize, Serialize};

use crate::audio_layout::MainLayout;
use crate::routing::Routing;
use crate::transport::{DEFAULT_TEMPO, DEFAULT_TIME_SIGNATURE};

/// The settings file's format. A file of a newer version is not read, and
/// [`SettingsStore::save`] doesn't overwrite it: a newer build's choices survive running
/// an older one.
pub const SETTINGS_VERSION: u32 = 1;

/// The sample rates the app takes, in Hz.
pub const SAMPLE_RATES: RangeInclusive<u32> = 8_000..=768_000;
/// The periods the app takes, in frames per device callback.
pub const PERIODS: RangeInclusive<u32> = 16..=8192;

/// A device or port as it was chosen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// The API's stable ID for it, tried first; may be empty.
    pub id: String,
    /// Its name as shown, tried when no device has the ID; may be empty.
    pub name: String,
}

impl Endpoint {
    /// The ID and name of an audio device.
    pub fn of_device(device: &DeviceInfo) -> Self {
        Self {
            id: device.id.clone(),
            name: device.name.clone(),
        }
    }

    /// The ID and name of a MIDI port.
    pub fn of_port(port: &MidiPortInfo) -> Self {
        Self {
            id: port.id.clone(),
            name: port.name.clone(),
        }
    }
}

/// The device among `devices` for `wanted`: by ID, else by name. `has_side` picks the
/// direction (a device with no input can't be the input).
pub fn find_device<'a>(
    devices: &'a [DeviceInfo],
    wanted: &Endpoint,
    has_side: impl Fn(&DeviceInfo) -> bool,
) -> Option<&'a DeviceInfo> {
    let usable = || devices.iter().filter(|device| has_side(device));
    usable()
        .find(|device| !wanted.id.is_empty() && device.id == wanted.id)
        .or_else(|| usable().find(|device| !wanted.name.is_empty() && device.name == wanted.name))
}

/// A device named on the command line (`--input-device`, `--output-device`): its ID, else
/// its name, else part of its name, ignoring case.
pub fn find_device_by_text<'a>(
    devices: &'a [DeviceInfo],
    text: &str,
    has_side: impl Fn(&DeviceInfo) -> bool,
) -> Option<&'a DeviceInfo> {
    let lower = text.trim().to_lowercase();
    let usable = || devices.iter().filter(|device| has_side(device));
    usable()
        .find(|device| device.id == text)
        .or_else(|| usable().find(|device| device.name.to_lowercase() == lower))
        .or_else(|| {
            usable().find(|device| !lower.is_empty() && device.name.to_lowercase().contains(&lower))
        })
}

/// The window's frame as the platform gives and takes it: in points from the screen's
/// bottom left on macOS, in pixels from its top left on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowFrame {
    /// The left edge.
    pub x: f64,
    /// The bottom edge on macOS, the top edge on Windows.
    pub y: f64,
    /// The frame's width.
    pub width: f64,
    /// The frame's height.
    pub height: f64,
}

/// What the user chose last time, as `standalone.json` holds it. A missing field takes its
/// default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The file's format, [`SETTINGS_VERSION`] when this build writes it.
    pub version: u32,
    /// The audio API's ID (`nova_audio_device::AudioApi::id`); empty for the platform's
    /// default.
    pub audio_api: String,
    /// The input device; `None` for the API's default.
    pub input_device: Option<Endpoint>,
    /// The output device; `None` for the API's default.
    pub output_device: Option<Endpoint>,
    /// The sample rate in Hz; 0 for the device's own rate.
    pub sample_rate: u32,
    /// Frames per device callback asked for.
    pub period: u32,
    /// WASAPI: share the device with other apps rather than taking it.
    pub shared_mode: bool,
    /// The plugin hears silence instead of the input. On by default for plugins that take
    /// audio input, so a microphone and speakers don't feed back on the first launch.
    pub mute_input: bool,
    /// The MIDI input ports to open, and to connect when they appear.
    pub midi_inputs: Vec<Endpoint>,
    /// The MIDI output ports to open, and to connect when they appear.
    pub midi_outputs: Vec<Endpoint>,
    /// The transport's tempo, in BPM.
    pub tempo: f64,
    /// The transport's time signature, as (numerator, denominator).
    pub time_signature: (u16, u16),
    /// Where the window was; `None` lets the platform place it.
    pub window: Option<WindowFrame>,
    /// The device channels of the plugin's ports.
    pub routing: Routing,
    /// The plugin's named port configuration picked, by ID; `None` for its default.
    pub bus_config: Option<u32>,
    /// The main ports' layout picked; `None` for the plugin's default.
    pub main_layout: Option<MainLayout>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            audio_api: String::new(),
            input_device: None,
            output_device: None,
            sample_rate: 0,
            period: 256,
            shared_mode: false,
            mute_input: true,
            midi_inputs: Vec::new(),
            midi_outputs: Vec::new(),
            tempo: DEFAULT_TEMPO,
            time_signature: DEFAULT_TIME_SIGNATURE,
            window: None,
            routing: Routing::default(),
            bus_config: None,
            main_layout: None,
        }
    }
}

impl Settings {
    /// Sets the field `name` from its JSON `value`, leaving the others as they are. A
    /// name this build doesn't know is ignored, as serde ignores it.
    fn set_field(&mut self, name: &str, value: serde_json::Value) -> serde_json::Result<()> {
        // The rest of the settings as they are now, with this one field replaced: serde
        // reads the whole struct or nothing.
        let serde_json::Value::Object(mut fields) = serde_json::to_value(&*self)? else {
            return Ok(());
        };
        fields.insert(name.to_string(), value);
        *self = serde_json::from_value(serde_json::Value::Object(fields))?;
        Ok(())
    }
}

/// Where the settings of one plugin's standalone live.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    dir: PathBuf,
}

/// Why the settings couldn't be read (the app then starts from defaults and says so) or
/// saved. A file is [`Malformed`](Self::Malformed) when it isn't a JSON object at all; a
/// single field that doesn't read is not an error ([`SettingsStore::load`]).
#[derive(Debug)]
#[non_exhaustive]
pub enum SettingsError {
    /// Reading or writing the file failed.
    Io(std::io::Error),
    /// The file isn't JSON, or isn't a JSON object.
    Malformed(serde_json::Error),
    /// Written by a newer build: left alone.
    NewerVersion(u32),
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsError::Io(error) => write!(f, "{error}"),
            SettingsError::Malformed(error) => write!(f, "the settings file is malformed: {error}"),
            SettingsError::NewerVersion(version) => write!(
                f,
                "the settings file is a newer version's (format {version}) and is left as it is"
            ),
        }
    }
}

impl std::error::Error for SettingsError {}

impl SettingsStore {
    /// The store for `plugin_id`, in the user's config folder or `NOVA_STANDALONE_SETTINGS_DIR`.
    pub fn for_plugin(plugin_id: &str) -> Option<Self> {
        if let Some(dir) = std::env::var_os("NOVA_STANDALONE_SETTINGS_DIR") {
            return Some(Self::at(PathBuf::from(dir)));
        }
        let folder: String = plugin_id
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Some(Self::at(
            dirs::config_dir()?.join("Freqlab Nova").join(folder),
        ))
    }

    /// The store in `dir`, which is made when something is first saved.
    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The folder the files are in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn settings_path(&self) -> PathBuf {
        self.dir.join("standalone.json")
    }

    fn state_path(&self) -> PathBuf {
        self.dir.join("state.bin")
    }

    /// The settings file as JSON, of a version this build reads; `Ok(None)` when there is
    /// no file yet.
    fn read(&self) -> Result<Option<serde_json::Value>, SettingsError> {
        let text = match nova_files::read_to_string(&self.settings_path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(SettingsError::Io(error)),
        };
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(SettingsError::Malformed)?;
        let version = value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if version > u64::from(SETTINGS_VERSION) {
            // A version past `u32` is newer all the same.
            let version = u32::try_from(version).unwrap_or(u32::MAX);
            return Err(SettingsError::NewerVersion(version));
        }
        Ok(Some(value))
    }

    /// The saved settings; `Ok(None)` when there are none yet. A field that doesn't read
    /// (a hand edit, a value of the wrong type) takes its default and the rest stand.
    ///
    /// # Errors
    ///
    /// - [`SettingsError::Io`] when the file is there but can't be read;
    /// - [`SettingsError::Malformed`] when it isn't JSON or isn't a JSON object;
    /// - [`SettingsError::NewerVersion`] when a newer build wrote it.
    pub fn load(&self) -> Result<Option<Settings>, SettingsError> {
        let Some(value) = self.read()? else {
            return Ok(None);
        };
        let serde_json::Value::Object(fields) = value else {
            return Err(SettingsError::Malformed(serde::de::Error::custom(
                "not a JSON object",
            )));
        };
        let mut settings = Settings::default();
        for (name, value) in fields {
            if let Err(error) = settings.set_field(&name, value) {
                log::warn!("standalone settings: `{name}` not read, using its default: {error}");
            }
        }
        settings.version = SETTINGS_VERSION;
        Ok(Some(settings))
    }

    /// Saves `settings`, unless the file there is a newer version's
    /// ([`SettingsError::NewerVersion`]). A file that isn't JSON is kept beside the new
    /// one as `standalone.json.bad`, so what the user had can be recovered by hand.
    ///
    /// # Errors
    ///
    /// [`SettingsError::NewerVersion`] when the file there is a newer build's, or
    /// [`SettingsError::Io`] when the folder or the file can't be written.
    pub fn save(&self, settings: &Settings) -> Result<(), SettingsError> {
        match self.read() {
            Err(error @ SettingsError::NewerVersion(_)) => return Err(error),
            Err(SettingsError::Malformed(_)) => {
                let kept = self.settings_path().with_extension("json.bad");
                match fs::rename(self.settings_path(), &kept) {
                    Ok(()) => log::warn!(
                        "the unreadable settings file was kept as {}",
                        kept.display()
                    ),
                    Err(error) => {
                        log::warn!("the unreadable settings file couldn't be kept: {error}")
                    }
                }
            }
            Ok(_) | Err(SettingsError::Io(_)) => {}
        }
        let text = serde_json::to_string_pretty(settings)
            .map_err(|error| SettingsError::Io(std::io::Error::other(error)))?;
        write_atomically(&self.settings_path(), text.as_bytes()).map_err(SettingsError::Io)
    }

    /// The plugin state saved last time, if any.
    ///
    /// # Errors
    ///
    /// The I/O error when `state.bin` is there but can't be read.
    pub fn load_state(&self) -> std::io::Result<Option<Vec<u8>>> {
        match nova_files::read(&self.state_path()) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Saves the plugin's state as `state.bin`, replacing the last atomically.
    ///
    /// # Errors
    ///
    /// The I/O error when the folder or the file can't be written.
    pub fn save_state(&self, state: &[u8]) -> std::io::Result<()> {
        write_atomically(&self.state_path(), state)
    }
}

/// Writes `bytes` to `path` whole (`nova_files`), making its folder first.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("no parent folder"))?;
    fs::create_dir_all(dir)?;
    nova_files::write_atomically(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_audio_device::AudioApi;

    fn device(id: &str, name: &str, inputs: u32, outputs: u32) -> DeviceInfo {
        DeviceInfo {
            api: AudioApi::Null,
            id: id.into(),
            name: name.into(),
            input_channels: inputs,
            output_channels: outputs,
            input_channel_names: Vec::new(),
            output_channel_names: Vec::new(),
            sample_rates: Vec::new(),
            current_sample_rate: 48_000,
            min_period: 16,
            max_period: 4096,
            is_default_input: false,
            is_default_output: false,
        }
    }

    fn endpoint(id: &str, name: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: name.into(),
        }
    }

    fn temporary_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nova-standalone-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn devices_are_found_by_id_then_by_name() {
        let devices = [
            device("uid-1", "Interface", 2, 2),
            device("uid-2", "Speakers", 0, 2),
            device("uid-3", "Interface", 4, 4),
        ];
        let output = |device: &DeviceInfo| device.output_channels > 0;
        let input = |device: &DeviceInfo| device.input_channels > 0;
        // The ID wins over the name.
        assert_eq!(
            find_device(&devices, &endpoint("uid-3", "Interface"), output)
                .unwrap()
                .id,
            "uid-3"
        );
        // A device whose ID changed is found by its name.
        assert_eq!(
            find_device(&devices, &endpoint("old", "Speakers"), output)
                .unwrap()
                .id,
            "uid-2"
        );
        // A device without the side asked for doesn't match.
        assert!(find_device(&devices, &endpoint("uid-2", "Speakers"), input).is_none());
        assert!(find_device(&devices, &endpoint("gone", "Gone"), output).is_none());
        assert!(find_device(&devices, &endpoint("", ""), output).is_none());
    }

    #[test]
    fn command_line_devices_match_ids_names_and_parts_of_names() {
        let devices = [
            device("uid-1", "Komplete Audio 6", 6, 6),
            device("uid-2", "MacBook Pro Speakers", 0, 2),
        ];
        let output = |device: &DeviceInfo| device.output_channels > 0;
        assert_eq!(
            find_device_by_text(&devices, "uid-2", output).unwrap().id,
            "uid-2"
        );
        assert_eq!(
            find_device_by_text(&devices, "komplete audio 6", output)
                .unwrap()
                .id,
            "uid-1"
        );
        assert_eq!(
            find_device_by_text(&devices, "speakers", output)
                .unwrap()
                .id,
            "uid-2"
        );
        assert!(find_device_by_text(&devices, "headphones", output).is_none());
    }

    /// The cases of clap-wrapper's `standalone_device_lookup.cpp`. Its legacy-name case has
    /// no counterpart: no build saved those.
    #[test]
    fn the_wrappers_device_lookup_cases_hold() {
        let devices = [
            device("BuiltInSpeakerDevice", "MacBook Pro Speakers", 0, 2),
            device(
                "AppleUSBAudioEngine:Focusrite:Scarlett 2i2:1",
                "Scarlett 2i2",
                2,
                2,
            ),
            device("BuiltInMicrophoneDevice", "MacBook Pro Microphone", 1, 0),
            // A device whose display name is another device's ID must not shadow it.
            device("other", "BuiltInSpeakerDevice", 0, 2),
        ];
        let input = |device: &DeviceInfo| device.input_channels > 0;
        let output = |device: &DeviceInfo| device.output_channels > 0;
        let by = |text: &str, side: &dyn Fn(&DeviceInfo) -> bool| {
            find_device_by_text(&devices, text, side).map(|device| device.id.clone())
        };
        assert_eq!(
            by("AppleUSBAudioEngine:Focusrite:Scarlett 2i2:1", &input).as_deref(),
            Some("AppleUSBAudioEngine:Focusrite:Scarlett 2i2:1"),
            "a saved ID finds its device"
        );
        assert_eq!(
            by("MacBook Pro Microphone", &input).as_deref(),
            Some("BuiltInMicrophoneDevice")
        );
        assert_eq!(
            by("BuiltInSpeakerDevice", &output).as_deref(),
            Some("BuiltInSpeakerDevice"),
            "an ID wins over a name"
        );
        assert_eq!(
            by("BuiltInMicrophoneDevice", &output),
            None,
            "a device without outputs is no output"
        );
        assert_eq!(
            by("MacBook Pro Speakers", &input),
            None,
            "a device without inputs is no input"
        );
        assert_eq!(by("", &output), None, "nothing saved finds nothing");
        assert_eq!(
            by("Unplugged Interface", &output),
            None,
            "a device that is gone finds nothing"
        );
    }

    #[test]
    fn settings_and_state_survive_a_round_trip() {
        let store = SettingsStore::at(temporary_dir("round-trip"));
        assert!(store.load().unwrap().is_none());
        assert!(store.load_state().unwrap().is_none());
        let settings = Settings {
            audio_api: "coreaudio".into(),
            input_device: Some(endpoint("uid-1", "Interface")),
            output_device: Some(endpoint("uid-2", "Speakers")),
            sample_rate: 96_000,
            period: 64,
            mute_input: false,
            midi_inputs: vec![endpoint("12345", "Keys")],
            tempo: 98.5,
            time_signature: (7, 8),
            window: Some(WindowFrame {
                x: 10.0,
                y: 20.0,
                width: 640.0,
                height: 480.0,
            }),
            ..Settings::default()
        };
        store.save(&settings).unwrap();
        store.save_state(&[1, 2, 3]).unwrap();
        assert_eq!(store.load().unwrap(), Some(settings));
        assert_eq!(store.load_state().unwrap(), Some(vec![1, 2, 3]));
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(store.dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn missing_fields_take_defaults_and_newer_files_are_left_alone() {
        let store = SettingsStore::at(temporary_dir("versions"));
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(
            store.dir().join("standalone.json"),
            r#"{"version":1,"tempo":140}"#,
        )
        .unwrap();
        let settings = store.load().unwrap().unwrap();
        assert_eq!(settings.tempo, 140.0);
        assert_eq!(settings.time_signature, (4, 4));
        assert!(settings.mute_input);

        fs::write(store.dir().join("standalone.json"), "{not json").unwrap();
        assert!(matches!(store.load(), Err(SettingsError::Malformed(_))));
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn a_newer_builds_settings_file_is_neither_read_nor_overwritten() {
        let store = SettingsStore::at(temporary_dir("newer"));
        fs::create_dir_all(store.dir()).unwrap();
        let path = store.dir().join("standalone.json");
        let newer = r#"{"version":9,"tempo":140,"routing":{"added":"later"}}"#;
        fs::write(&path, newer).unwrap();
        assert!(matches!(store.load(), Err(SettingsError::NewerVersion(9))));
        // The app carries on from defaults, and saves them as it runs and when it quits.
        assert!(matches!(
            store.save(&Settings::default()),
            Err(SettingsError::NewerVersion(9))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);

        // A version no `u32` holds is newer too, not version 0.
        let far_newer = r#"{"version":4294967296}"#;
        fs::write(&path, far_newer).unwrap();
        assert!(matches!(
            store.load(),
            Err(SettingsError::NewerVersion(u32::MAX))
        ));
        assert!(store.save(&Settings::default()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), far_newer);

        // A file that can't be read at all is replaced.
        fs::write(&path, "{not json").unwrap();
        store.save(&Settings::default()).unwrap();
        assert_eq!(store.load().unwrap(), Some(Settings::default()));
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn a_field_that_does_not_read_takes_its_default_and_the_rest_stand() {
        let dir = temporary_dir("bad-field");
        let store = SettingsStore::at(dir.clone());
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            store.settings_path(),
            r#"{ "version": 1, "period": "large", "tempo": 98.5, "mute_input": false,
                 "midi_inputs": [{ "id": "7", "name": "Keys" }], "window": 12 }"#,
        )
        .unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(
            loaded,
            Settings {
                tempo: 98.5,
                mute_input: false,
                midi_inputs: vec![endpoint("7", "Keys")],
                ..Settings::default()
            }
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_that_is_not_json_is_kept_when_the_settings_are_saved_over_it() {
        let dir = temporary_dir("not-json");
        let store = SettingsStore::at(dir.clone());
        fs::create_dir_all(&dir).unwrap();
        fs::write(store.settings_path(), "{ \"tempo\": 98.5,").unwrap();
        assert!(matches!(store.load(), Err(SettingsError::Malformed(_))));

        store.save(&Settings::default()).unwrap();
        assert_eq!(store.load().unwrap(), Some(Settings::default()));
        assert_eq!(
            fs::read_to_string(dir.join("standalone.json.bad")).unwrap(),
            "{ \"tempo\": 98.5,"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
