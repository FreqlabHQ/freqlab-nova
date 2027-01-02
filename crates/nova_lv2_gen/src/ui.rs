//! A plugin's editor as an LV2 user interface: one UI per plugin, embedded in the host's
//! window of the platform's kind, in the plugin's own binary.
//!
//! - `instance-access` is required: the editor drives the plugin instance the host made,
//!   and a host that bridges UIs into another process runs this one in its own. A host
//!   that makes the UI without it gets the editor through the plugin's event ports.
//! - The `notify` port's atoms are sent to the UI (`ui:portNotification`): the editor's
//!   messages when it isn't given the instance.
//! - `ui:idleInterface` is an optional feature as well as extension data, as hosts built on
//!   the common UI wrapper library look for it there to know to call it.

use std::fmt::Write as _;

use nova_manifest::nova_schema::UiOption;

use crate::PluginSource;
use crate::turtle::{Document, iri_text};

/// The file a plugin's UI is described in, beside `description` (`nova-gain.ttl` →
/// `nova-gain-ui.ttl`).
pub(crate) fn file_name(description: &str) -> String {
    let stem = description.strip_suffix(".ttl").unwrap_or(description);
    format!("{stem}-ui.ttl")
}

/// The UI's URI: the plugin's with `#ui`.
pub(crate) fn uri(plugin_uri: &str) -> String {
    format!("{plugin_uri}#ui")
}

/// Whether `plugin` has an editor to describe (`[ui] option` isn't `"none"`).
pub(crate) fn has_editor(plugin: &PluginSource<'_>) -> bool {
    plugin.manifest.ui.option != UiOption::None
}

/// The UI class of the window system `binary` is built for, from its extension: `.dylib`
/// is macOS (Cocoa), `.dll` Windows, anything else X11.
pub(crate) fn class(binary: &str) -> &'static str {
    match binary.rsplit_once('.').map(|(_, extension)| extension) {
        Some("dylib") => "ui:CocoaUI",
        Some("dll") => "ui:WindowsUI",
        _ => "ui:X11UI",
    }
}

/// The manifest's statement of the UI: its class and binary, and where it is described.
pub(crate) fn manifest_entry(plugin_uri: &str, binary: &str, description: &str) -> String {
    format!(
        "<{}>\n    a {} ;\n    ui:binary <{}> ;\n    rdfs:seeAlso <{}> .",
        uri(plugin_uri),
        class(binary),
        iri_text(binary),
        iri_text(&file_name(description))
    )
}

/// The UI's description file: one UI for the plugin, which each of `plugin_uris` (the
/// plugin's own, or its layout variants') names.
pub(crate) fn describe(plugin: &PluginSource<'_>, plugin_uris: &[String], binary: &str) -> String {
    let plugin_uri = &plugin.product.lv2_uri;
    let mut optional = vec!["ui:resize", "ui:touch", "ui:idleInterface", "opts:options"];
    if !plugin.manifest.ui.resizable {
        optional.push("ui:noUserResize");
    }
    let mut node = format!(
        "<{}>\n    a {} ;\n    ui:binary <{}> ;\n",
        uri(plugin_uri),
        class(binary),
        iri_text(binary)
    );
    let _ = writeln!(
        node,
        "    lv2:requiredFeature ui:parent , urid:map , \
         <http://lv2plug.in/ns/ext/instance-access> ;\n    lv2:optionalFeature {} ;",
        optional.join(" , ")
    );
    // The notify port is the same in every variant: its atoms reach the UI whichever
    // variant the host made.
    let notifications: Vec<String> = plugin_uris
        .iter()
        .map(|plugin| {
            format!(
                "[\n        ui:plugin <{plugin}> ;\n        lv2:symbol \"notify\" ;\n        \
                 ui:protocol atom:eventTransfer\n    ]"
            )
        })
        .collect();
    let _ = write!(
        node,
        "    opts:supportedOption ui:scaleFactor , ui:windowTitle , ui:transientWindowId ;\n    \
         lv2:extensionData ui:idleInterface , ui:resize , opts:interface ;\n    \
         ui:portNotification {} .",
        notifications.join(" , ")
    );
    let mut document = Document::new(&["atom", "lv2", "opts", "ui", "urid"]);
    for plugin in plugin_uris {
        document.line(&format!("<{plugin}>\n    ui:ui <{}> .", uri(plugin_uri)));
    }
    document.line(&node);
    document.finish()
}
