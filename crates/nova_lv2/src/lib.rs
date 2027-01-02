//! Freqlab Nova's native LV2 backend: the plugin core (`nova_plugin_api`) as an LV2 plugin,
//! with no C and no SDK.
//!
//! - Every parameter is a control port, in its plain units, at an index that never moves
//!   (`nova_lv2_sys::ports`); read-only parameters are control outputs, and the bypass is
//!   the `lv2:enabled` port.
//! - The `control` event port brings MIDI (SysEx included) and the host's transport
//!   (`time:Position`); the `notify` port carries MIDI out and `state:StateChanged`.
//! - The state is one `atom:Chunk` property holding the core's state bytes, the same as in
//!   every other format.
//! - Each main-bus layout the build describes is a plugin of its own (`<uri>#<layout>`),
//!   its instances made with that layout, since LV2 ports are fixed.
//! - Key names reach hosts that read MIDNAM documents (`midnam`), and the user's presets
//!   are mirrored as an LV2 preset bundle those hosts list (`user_presets`).
//! - LV2 gives a plugin no main thread, so the backend keeps one: a thread of its own on
//!   Linux, the main run loop's tick on macOS, the creating thread's message loop on
//!   Windows (`main_thread`).
//!
//! - The editor is the plugin's LV2 UI, in the same binary (`ui`): embedded in the host's
//!   window, driving the instance directly when given `instance-access`, through the event
//!   ports otherwise (`editor`).
//!
//! A plugin crate gets this through `nova_plugin::export_entry!` when it is built for LV2
//! (`--cfg nova_format_lv2`, which `nova build` sets); [`export_lv2_entry!`] emits
//! `lv2_descriptor` and `lv2ui_descriptor`. The Turtle describing the plugin is written by
//! the build from the same plugin.toml.

#![cfg_attr(
    test,
    expect(
        clippy::undocumented_unsafe_blocks,
        reason = "the tests call the entry points as a host does, on buffers they have just made"
    )
)]

mod controls;
mod editor;
mod entry;
mod events;
mod host;
mod instance;
mod main_thread;
mod midnam;
mod ports;
mod run;
mod state;
mod transport;
mod ui;
mod user_presets;

#[cfg(test)]
mod tests;

/// The panic guard: every exported function's body runs inside it, which
/// `tests::every_entry_point_is_guarded` holds.
use nova_format_runtime::guard;

pub use entry::Lv2Entry;

#[doc(hidden)]
pub mod __private {
    pub use crate::entry::descriptor;
    pub use crate::ui::descriptor as ui_descriptor;
    pub use nova_lv2_sys::ffi::Descriptor;
    pub use nova_lv2_sys::ui::UiDescriptor;
}

/// Exports `lv2_descriptor` and `lv2ui_descriptor` for `entry`, a
/// `&'static dyn PluginEntry`: one LV2 plugin per plugin of the entry, and its UI.
#[macro_export]
macro_rules! export_lv2_entry {
    (entry: $entry:expr $(,)?) => {
        #[allow(
            unsafe_code,
            reason = "the export carries the name LV2 hosts look up, under an `unsafe` \
                      attribute a plugin crate may deny"
        )]
        mod __nova_lv2_exports {
            static ENTRY: $crate::Lv2Entry = $crate::Lv2Entry::new($entry);

            #[unsafe(no_mangle)]
            pub extern "C" fn lv2_descriptor(index: u32) -> *const $crate::__private::Descriptor {
                $crate::__private::descriptor(&ENTRY, index)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn lv2ui_descriptor(
                index: u32,
            ) -> *const $crate::__private::UiDescriptor {
                $crate::__private::ui_descriptor(&ENTRY, index)
            }
        }
    };
}
