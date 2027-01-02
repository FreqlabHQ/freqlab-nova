//! The build steps behind `nova build`.

mod aax_native;
mod app_icon;
mod au_native;
mod auv3_native;
mod binaries;
mod clap_bundle;
mod cmake_args;
mod cmake_cache;
mod codegen;
mod editor_helper;
mod gui;
mod host_helper;
mod hot_reload;
mod logic_limits;
mod lv2_native;
pub(crate) mod macos_bundle;
mod macos_webview;
mod moduleinfo;
mod resources;
pub(crate) mod rust_library;
mod standalone_native;
mod tools;
mod universal_native;
mod vst3_native;
mod windows_resource;
mod wrapper;

pub(super) use aax_native::build_native_aax;
pub(crate) use app_icon::icon_path;
pub(super) use au_native::build_native_au;
pub(super) use auv3_native::build_native_auv3;
pub(crate) use binaries::{copy_windows_pdb, copy_windows_pdb_to, finish_release_binaries};
// Only the macOS bundle tests use it.
#[cfg(all(test, target_os = "macos"))]
pub(crate) use clap_bundle::info_plist as clap_info_plist;
pub use clap_bundle::package_clap;
pub use codegen::{retired_key_warning, run_codegen, sync_codegen};
pub(crate) use editor_helper::EDITOR_HELPER_PACKAGE;
pub(super) use editor_helper::build_editor_helper;
pub(super) use gui::build_gui;
pub(super) use host_helper::build_host_helper;
pub(crate) use host_helper::{HELPER_BINARY, HOSTING_CRATE, artifact_helper};
pub use hot_reload::{hot_reload_library, rebuild_hot_reload_library};
pub(super) use logic_limits::warn_logic_limits;
pub(super) use lv2_native::build_native_lv2;
pub(crate) use macos_webview::{macos_binary_loads_webkit, macos_library_links_webview};
pub(crate) use resources::{artifact_resources, copy_followed};
pub use rust_library::RustPluginBuild;
pub(super) use rust_library::build_rust_plugin;
pub(super) use standalone_native::build_native_standalone;
pub(crate) use standalone_native::runtime_feature as standalone_runtime_feature;
pub use tools::{installed_rust_targets, tool_command};
pub use universal_native::make_universal_native;
pub(super) use vst3_native::build_native_vst3;
pub use wrapper::{WrapperBuild, WrapperTarget, build_macos_universal_wrappers};
pub(super) use wrapper::{build_wrapper_target, configure_wrapper};
pub(crate) use wrapper::{embed_universal_host_helper, standalone_products, universal_cargo_root};

#[cfg(test)]
mod info_plist_tests;
#[cfg(test)]
mod stale_cache_tests;
