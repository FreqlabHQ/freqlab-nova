//! The WebView editor's place in a build without the `editor` feature (headless plugins and
//! native editors): no WebView, wry or dialog code is compiled or linked, and a web `[ui]
//! option` gets the host's own generic controls.

use std::sync::Arc;

use nova_plugin_api::{PluginDescriptor, PluginGuiExtension, PluginInstanceContext};

use crate::shared::Shared;

/// Where the editor page comes from. Kept so `export_plugin!` reads the same either way;
/// nothing loads it here.
#[derive(Clone, Copy)]
pub enum UiSource {
    /// The built UI (`src-gui/dist`), zipped and embedded. Release builds.
    Bundle(&'static [u8]),
    /// A Vite dev server (debug builds).
    DevServer(&'static str),
}

impl std::fmt::Debug for UiSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bundle(archive) => f.debug_tuple("Bundle").field(&archive.len()).finish(),
            Self::DevServer(url) => f.debug_tuple("DevServer").field(url).finish(),
        }
    }
}

/// The Vite dev server debug builds load the editor from, unless `NOVA_DEV_URL` is set.
pub const DEFAULT_DEV_URL: &str = "http://127.0.0.1:5173/";

/// No WebView in this build: a plugin.toml that asks for a web editor gets the host's
/// generic controls and a warning.
pub(crate) fn create_controller(
    shared: Arc<Shared>,
    _descriptor: PluginDescriptor,
    _context: &PluginInstanceContext,
    _ui: UiSource,
    _editor_helper: &'static [u8],
) -> Option<Arc<dyn PluginGuiExtension>> {
    log::warn!(
        "{}: plugin.toml has an editor ([ui] option = {:?}), but nova_plugin was built without its `editor` feature (`nova_plugin = {{ ..., features = [\"editor\"] }}`); the host shows generic controls",
        shared.info.name,
        shared.info.ui.option.as_str()
    );
    None
}
