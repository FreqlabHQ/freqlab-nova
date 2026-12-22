//! `.aupreset` factory presets: an XML property list holding the unit's `ClassInfo`
//! dictionary, as `nova_auv2` (`state.rs`) and the clap-wrapper AU build write it:
//! `version` 0, `type`, `subtype` and `manufacturer` as SInt32, the plugin's state as
//! `data` and the preset's name as `name`. Hosts set the dictionary as the unit's
//! `kAudioUnitProperty_ClassInfo`, which loads the state.

use std::path::{Path, PathBuf};

use plist::{Dictionary, Value};

use crate::{ExportError, ExportPreset, PluginExport, Result, write_file};

/// Writes `<out>/<vendor>/<plugin>/<preset>.aupreset` for every factory preset: the
/// folders AU hosts read under `~/Library/Audio/Presets`.
pub(crate) fn export(plugin: &PluginExport, out: &Path) -> Result<Vec<PathBuf>> {
    let dir = out
        .join(crate::file_name(&plugin.vendor))
        .join(crate::file_name(&plugin.name));
    plugin
        .presets
        .iter()
        .zip(plugin.preset_file_names())
        .map(|(preset, name)| {
            write_file(
                &dir.join(format!("{name}.aupreset")),
                &write(plugin, preset)?,
            )
        })
        .collect()
}

/// The `ClassInfo` dictionary of `preset`.
pub fn class_info(plugin: &PluginExport, preset: &ExportPreset) -> Dictionary {
    // CFNumber SInt32, as the unit writes them: four-character codes reinterpret as i32.
    let code = |value: u32| Value::Integer(i64::from(value as i32).into());
    let mut dictionary = Dictionary::new();
    dictionary.insert("data".into(), Value::Data(preset.state.clone()));
    dictionary.insert("manufacturer".into(), code(plugin.au.manufacturer));
    dictionary.insert("name".into(), Value::String(preset.name.clone()));
    dictionary.insert("subtype".into(), code(plugin.au.subtype));
    dictionary.insert("type".into(), code(plugin.au.kind));
    dictionary.insert("version".into(), code(0));
    dictionary
}

/// The `.aupreset` file of `preset`.
///
/// # Errors
///
/// [`ExportError::Manifest`] when the property list can't be serialized.
pub fn write(plugin: &PluginExport, preset: &ExportPreset) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    Value::Dictionary(class_info(plugin, preset))
        .to_writer_xml(&mut bytes)
        .map_err(|error| {
            ExportError::Manifest(format!("preset {:?}: aupreset: {error}", preset.key))
        })?;
    bytes.push(b'\n');
    Ok(bytes)
}
