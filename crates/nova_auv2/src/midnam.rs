//! `kMusicDeviceProperty_MIDIXMLNames`: the URL of the plugin's MIDNAM document
//! (`nova_format_runtime::midnam`), which hosts read for the names of its keys.

use nova_plugin_api::NoteName;
use objc2_core_foundation::{CFRetained, CFURL};

/// The URL of the file holding the document for these names.
pub(crate) fn write(
    plugin_id: &str,
    names: &[NoteName],
    manufacturer: &str,
    model: &str,
) -> Option<CFRetained<CFURL>> {
    let path = nova_format_runtime::midnam::write(plugin_id, names, manufacturer, model)?;
    CFURL::from_file_path(&path)
}
