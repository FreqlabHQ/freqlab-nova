//! The Rust mirror of clap-wrapper's own headers (`vendor/clap_wrapper_builder/clap-wrapper/
//! include/clapwrapper/`: `auv2.h`, `vst3.h`, `aax.h`, `wrac.h`, `wrapper_host.h`): the
//! factories and extensions through which the wrapper asks a plugin what its VST3, AU and
//! AAX builds need at build or scan time. clap-sys doesn't define them. Nova's additions
//! to the wrapper are mirrored in [`crate::nova_h`].
//!
//! Every ID, flag and struct the adapter uses from those headers is here and nowhere else
//! in the crate. The tests below read the headers and fail when an ID or a struct layout
//! drifts from the vendored wrapper.

use std::ffi::{CStr, c_char, c_void};

use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use nova_plugin_api::{AaxAuxOutput, AaxMeterConfig, AaxStemConfig};

// `auv2.h`

/// The factory clap-wrapper reads when generating AUv2 metadata. Without a separate AU
/// manufacturer and subtype a plugin can collide with the generic wrapper identity, and
/// auval then validates a different, older plugin.
pub(crate) const CLAP_PLUGIN_FACTORY_INFO_AUV2: &CStr = c"clap.plugin-factory-info-as-auv2.draft0";

/// `clap_plugin_info_as_auv2_t`.
#[repr(C)]
pub(crate) struct ClapPluginInfoAsAuv2 {
    pub au_type: [c_char; 5],
    pub au_subt: [c_char; 5],
}

/// `clap_plugin_factory_as_auv2_t`.
#[repr(C)]
pub(crate) struct ClapPluginFactoryAsAuv2 {
    pub manufacturer_code: *const c_char,
    pub manufacturer_name: *const c_char,
    pub get_auv2_info: Option<
        unsafe extern "C" fn(
            factory: *const ClapPluginFactoryAsAuv2,
            index: u32,
            info: *mut ClapPluginInfoAsAuv2,
        ) -> bool,
    >,
}

// SAFETY: the raw pointers point into strings and arrays owned by the registration's
// descriptor storage, which lives for the rest of the process and is never mutated after
// construction, so sharing or moving them between threads cannot race.
unsafe impl Sync for ClapPluginFactoryAsAuv2 {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginFactoryAsAuv2 {}

// `vst3.h`

/// The factory with a plugin's VST3 class IDs and browser categories. clap-wrapper can
/// infer both from the CLAP descriptor, but a product needs them stable across wrapper
/// updates.
pub(crate) const CLAP_PLUGIN_FACTORY_INFO_VST3: &CStr = c"clap.plugin-factory-info-as-vst3/0";
/// Version 1 of the factory, answered with the same struct: it adds
/// `get_vst3_compatibility`.
pub(crate) const CLAP_PLUGIN_FACTORY_INFO_VST3_V1: &CStr = c"clap.plugin-factory-info-as-vst3/1";

/// `clap_plugin_info_as_vst3_t`.
#[repr(C)]
pub(crate) struct ClapPluginInfoAsVst3 {
    pub vendor: *const c_char,
    pub component_id: *const [u8; 16],
    pub features: *const c_char,
}

// SAFETY: as for `ClapPluginFactoryAsAuv2`.
unsafe impl Sync for ClapPluginInfoAsVst3 {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginInfoAsVst3 {}

/// `clap_plugin_factory_as_vst3_t`.
#[repr(C)]
pub(crate) struct ClapPluginFactoryAsVst3 {
    pub vendor: *const c_char,
    pub vendor_url: *const c_char,
    pub email_contact: *const c_char,
    pub get_vst3_info: Option<
        unsafe extern "C" fn(
            factory: *const ClapPluginFactoryAsVst3,
            index: u32,
        ) -> *const ClapPluginInfoAsVst3,
    >,
    /// Since [`CLAP_PLUGIN_FACTORY_INFO_VST3_V1`]: JSON for VST3 IPluginCompatibility.
    pub get_vst3_compatibility:
        Option<unsafe extern "C" fn(factory: *const ClapPluginFactoryAsVst3) -> *const c_char>,
}

// SAFETY: as for `ClapPluginFactoryAsAuv2`.
unsafe impl Sync for ClapPluginFactoryAsVst3 {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginFactoryAsVst3 {}

/// The plugin extension for what a VST3 build needs that CLAP doesn't state.
pub(crate) const CLAP_PLUGIN_AS_VST3: &CStr = c"clap.plugin-info-as-vst3/0";

/// `clap_plugin_as_vst3_t` (`getNumMIDIChannels`, `supportedNoteExpressions`).
#[repr(C)]
pub(crate) struct ClapPluginAsVst3 {
    pub(crate) get_num_midi_channels: Option<unsafe extern "C" fn(*const clap_plugin, u32) -> u32>,
    pub(crate) supported_note_expressions: Option<unsafe extern "C" fn(*const clap_plugin) -> u32>,
}

/// The `clap_supported_note_expressions` bits the adapter reports.
pub(crate) const AS_VST3_NOTE_EXPRESSION_TUNING: u32 = 1 << 2;
pub(crate) const AS_VST3_NOTE_EXPRESSION_BRIGHTNESS: u32 = 1 << 5;
pub(crate) const AS_VST3_NOTE_EXPRESSION_PRESSURE: u32 = 1 << 6;

// `aax.h`

/// The factory with a plugin's AAX identity. AAX declares manufacturer, product and stem
/// IDs at factory time, and a product must provide them rather than rely on generated ones.
pub(crate) const CLAP_PLUGIN_FACTORY_INFO_AAX: &CStr = c"clap.plugin-factory-info-as-aax/1";

/// `clap_plugin_info_as_aax_t`. Part of the binary interface of every plugin built against
/// the header, so it never grows: further AAX information goes through
/// [`ClapPluginFactoryAaxExtensions`].
#[repr(C)]
pub(crate) struct ClapPluginInfoAsAax {
    pub aax_features: u32,
    pub id_manufacturer: u32,
    pub id_product: u32,
    pub midi_in_name: *const c_char,
    pub midi_out_name: *const c_char,
    pub midi_in_channel_mask: u32,
    pub midi_out_channel_mask: u32,
    pub get_num_stem_configs: Option<unsafe extern "C" fn() -> u32>,
    pub get_stem_config: Option<unsafe extern "C" fn(index: u32) -> *const AaxStemConfig>,
}

// SAFETY: as for `ClapPluginFactoryAsAuv2`.
unsafe impl Sync for ClapPluginInfoAsAax {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginInfoAsAax {}

/// `clap_plugin_factory_as_aax_t`.
#[repr(C)]
pub(crate) struct ClapPluginFactoryAsAax {
    pub package_name: *const c_char,
    pub package_manufacturer: *const c_char,
    pub package_version: u32,
    pub get_aax_info: Option<
        unsafe extern "C" fn(
            factory: *const ClapPluginFactoryAsAax,
            index: u32,
        ) -> *const ClapPluginInfoAsAax,
    >,
    pub can_apply_configuration: Option<
        unsafe extern "C" fn(
            plugin: *const clap_plugin,
            requests: *const c_void,
            request_count: u32,
        ) -> bool,
    >,
}

// SAFETY: as for `ClapPluginFactoryAsAuv2`.
unsafe impl Sync for ClapPluginFactoryAsAax {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginFactoryAsAax {}

/// The factory for the rest of the AAX description, one fixed struct per extension ID
/// below, for each plugin in the factory.
pub(crate) const CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS: &CStr =
    c"clap.plugin-factory-aax-extensions/1";

/// `clap_plugin_factory_aax_extensions_t`.
#[repr(C)]
pub(crate) struct ClapPluginFactoryAaxExtensions {
    pub get_extension: Option<
        unsafe extern "C" fn(
            factory: *const ClapPluginFactoryAaxExtensions,
            index: u32,
            extension_id: *const c_char,
        ) -> *const c_void,
    >,
}

pub(crate) const CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS: &CStr = c"clap.plugin-aax-stem-channel-maps/1";

/// `clap_plugin_aax_stem_channel_maps_t`.
#[repr(C)]
pub(crate) struct ClapPluginAaxStemChannelMaps {
    pub get_channel_map: Option<unsafe extern "C" fn(stem_index: u32, is_input: bool) -> *const u8>,
}

pub(crate) const CLAP_PLUGIN_AAX_SIDECHAIN: &CStr = c"clap.plugin-aax-sidechain/1";

/// `clap_plugin_aax_sidechain_t`.
#[repr(C)]
pub(crate) struct ClapPluginAaxSidechain {
    pub input_port_index: u32,
}

pub(crate) const CLAP_PLUGIN_AAX_AUX_OUTPUTS: &CStr = c"clap.plugin-aax-aux-outputs/1";

/// `clap_plugin_aax_aux_outputs_t`.
#[repr(C)]
pub(crate) struct ClapPluginAaxAuxOutputs {
    pub count: u32,
    pub outputs: *const AaxAuxOutput,
}

pub(crate) const CLAP_PLUGIN_AAX_METERS: &CStr = c"clap.plugin-aax-meters/1";

/// `clap_plugin_aax_meters_t`.
#[repr(C)]
pub(crate) struct ClapPluginAaxMeters {
    pub count: u32,
    pub meters: *const AaxMeterConfig,
}

pub(crate) const CLAP_PLUGIN_AAX_AUDIOSUITE: &CStr = c"clap.plugin-aax-audiosuite/1";

/// `clap_plugin_aax_audiosuite_t`. Nova lets the wrapper derive the AudioSuite IDs.
#[repr(C)]
pub(crate) struct ClapPluginAaxAudiosuite {
    pub get_plugin_id: Option<unsafe extern "C" fn(stem_index: u32) -> u32>,
}

pub(crate) const CLAP_PLUGIN_AAX_PAGE_TABLE: &CStr = c"clap.plugin-aax-page-table/1";

/// `clap_plugin_aax_page_table_t`.
#[repr(C)]
pub(crate) struct ClapPluginAaxPageTable {
    pub file_name: *const c_char,
}

// SAFETY: as for `ClapPluginFactoryAsAuv2`: the pointers lead to static generated data or
// to strings owned by the descriptor storage.
unsafe impl Sync for ClapPluginAaxAuxOutputs {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginAaxAuxOutputs {}
// SAFETY: as for `ClapPluginAaxAuxOutputs`: `meters` leads to static generated data.
unsafe impl Sync for ClapPluginAaxMeters {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginAaxMeters {}
// SAFETY: as for `ClapPluginAaxAuxOutputs`: `file_name` is a string the descriptor
// storage owns.
unsafe impl Sync for ClapPluginAaxPageTable {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapPluginAaxPageTable {}

// `wrac.h`

/// The factory through which the wrapper tells the plugin library which thread is the
/// host's main thread.
pub(crate) const WRAC_PLUGIN_MAIN_THREAD_HOOK: &CStr =
    c"com.novonotes.wrac.plugin-main-thread-hook/0";

/// `wrac_plugin_main_thread_hook_t`.
#[repr(C)]
pub(crate) struct PluginMainThreadHook {
    pub attach_main_thread: Option<unsafe extern "C" fn(hook: *const PluginMainThreadHook)>,
    pub detach_main_thread: Option<unsafe extern "C" fn(hook: *const PluginMainThreadHook)>,
}

/// The plugin extension the AU wrapper hands the host's identifier to.
#[cfg(any(target_os = "macos", test))]
pub(crate) const WRAC_AU_HOST_IDENTIFIER: &CStr = c"com.novonotes.wrac.au-host-identifier/1";

/// `wrac_au_host_identifier_t`: `set(plugin, host_name)` passes a borrowed CFString (null
/// to clear), which must be copied before returning.
#[cfg(any(target_os = "macos", test))]
#[repr(C)]
pub(crate) struct AuHostIdentifier {
    pub(crate) set: unsafe extern "C" fn(*const clap_plugin, *const c_void) -> bool,
}

// `wrapper_host.h`

/// The host extension naming the format the wrapper presents the plugin as.
pub(crate) const CLAP_WRAPPER_HOST_INFORMATION: &CStr = c"clap-wrapper.host-information/0";

/// `clap_wrapper_host_information_t`.
#[repr(C)]
pub(crate) struct WrapperHostInformation {
    pub(crate) get_wrapper_flavor: Option<unsafe extern "C" fn(*const clap_host) -> *const c_char>,
    pub(crate) get_underlying_host_name:
        Option<unsafe extern "C" fn(*const clap_host) -> *const c_char>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::mem::{offset_of, size_of};

    use super::*;

    macro_rules! header {
        ($name:literal) => {
            include_str!(concat!(
                "../../../vendor/clap_wrapper_builder/clap-wrapper/include/clapwrapper/",
                $name
            ))
        };
    }

    /// A header with comments removed and whitespace runs collapsed, so a declaration
    /// reads the same however clang-format wrapped it.
    fn declarations(header: &str) -> String {
        let code: String = header
            .lines()
            .map(|line| line.split("//").next().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" ");
        code.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Every `static const CLAP_CONSTEXPR char NAME[] = "value";` of the declarations.
    fn strings(declarations: &str) -> BTreeMap<&str, &str> {
        declarations
            .split("static const CLAP_CONSTEXPR char ")
            .skip(1)
            .map(|rest| {
                let (name, rest) = rest.split_once("[] = \"").expect("a string constant");
                let (value, _) = rest.split_once('"').expect("a closing quote");
                (name, value)
            })
            .collect()
    }

    /// The member names of `struct name`, in order: the last identifier of each data
    /// member, or the name inside `(CLAP_ABI *name)` of each callback.
    fn members(declarations: &str, name: &str) -> Vec<String> {
        let body = declarations
            .split_once(&format!("typedef struct {name} {{"))
            .and_then(|(_, rest)| rest.split_once(&format!("}} {name}_t;")))
            .unwrap_or_else(|| panic!("no struct {name}"))
            .0;
        body.split(';')
            .map(str::trim)
            .filter(|member| !member.is_empty())
            .map(|member| {
                let name = match member.split_once("(CLAP_ABI *") {
                    Some((_, rest)) => rest.split_once(')').expect("a callback name").0,
                    None => member
                        .rsplit([' ', '*'])
                        .next()
                        .expect("a member name")
                        .split('[')
                        .next()
                        .expect("a member name"),
                };
                name.to_owned()
            })
            .collect()
    }

    #[test]
    fn the_ids_are_the_headers() {
        let headers = [
            header!("auv2.h"),
            header!("vst3.h"),
            header!("aax.h"),
            header!("wrac.h"),
            header!("wrapper_host.h"),
        ]
        .map(declarations);
        let in_headers: BTreeMap<&str, &str> =
            headers.iter().flat_map(|header| strings(header)).collect();
        let mirrored = [
            (
                "CLAP_PLUGIN_FACTORY_INFO_AUV2",
                CLAP_PLUGIN_FACTORY_INFO_AUV2,
            ),
            (
                "CLAP_PLUGIN_FACTORY_INFO_VST3",
                CLAP_PLUGIN_FACTORY_INFO_VST3,
            ),
            (
                "CLAP_PLUGIN_FACTORY_INFO_VST3_V1",
                CLAP_PLUGIN_FACTORY_INFO_VST3_V1,
            ),
            ("CLAP_PLUGIN_AS_VST3", CLAP_PLUGIN_AS_VST3),
            ("CLAP_PLUGIN_FACTORY_INFO_AAX", CLAP_PLUGIN_FACTORY_INFO_AAX),
            (
                "CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS",
                CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS,
            ),
            (
                "CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS",
                CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS,
            ),
            ("CLAP_PLUGIN_AAX_SIDECHAIN", CLAP_PLUGIN_AAX_SIDECHAIN),
            ("CLAP_PLUGIN_AAX_AUX_OUTPUTS", CLAP_PLUGIN_AAX_AUX_OUTPUTS),
            ("CLAP_PLUGIN_AAX_METERS", CLAP_PLUGIN_AAX_METERS),
            ("CLAP_PLUGIN_AAX_AUDIOSUITE", CLAP_PLUGIN_AAX_AUDIOSUITE),
            ("CLAP_PLUGIN_AAX_PAGE_TABLE", CLAP_PLUGIN_AAX_PAGE_TABLE),
            ("WRAC_PLUGIN_MAIN_THREAD_HOOK", WRAC_PLUGIN_MAIN_THREAD_HOOK),
            ("WRAC_AU_HOST_IDENTIFIER", WRAC_AU_HOST_IDENTIFIER),
            (
                "CLAP_WRAPPER_HOST_INFORMATION",
                CLAP_WRAPPER_HOST_INFORMATION,
            ),
        ];
        for (name, id) in mirrored {
            assert_eq!(in_headers.get(name), Some(&id.to_str().unwrap()), "{name}");
        }
    }

    #[test]
    fn the_note_expression_bits_are_the_headers() {
        let vst3 = declarations(header!("vst3.h"));
        for (name, bit) in [
            (
                "AS_VST3_NOTE_EXPRESSION_TUNING",
                AS_VST3_NOTE_EXPRESSION_TUNING,
            ),
            (
                "AS_VST3_NOTE_EXPRESSION_BRIGHTNESS",
                AS_VST3_NOTE_EXPRESSION_BRIGHTNESS,
            ),
            (
                "AS_VST3_NOTE_EXPRESSION_PRESSURE",
                AS_VST3_NOTE_EXPRESSION_PRESSURE,
            ),
        ] {
            let shift = bit.trailing_zeros();
            assert!(vst3.contains(&format!("{name} = 1 << {shift},")), "{name}");
        }
    }

    /// Each mirror declares the header's members in the header's order. The Rust field
    /// types were written against the C ones; a member added, removed or moved in the
    /// header fails here at the struct to revisit.
    #[test]
    fn each_struct_has_the_headers_members_in_order() {
        let auv2 = declarations(header!("auv2.h"));
        let vst3 = declarations(header!("vst3.h"));
        let aax = declarations(header!("aax.h"));
        let wrac = declarations(header!("wrac.h"));
        let wrapper_host = declarations(header!("wrapper_host.h"));
        let expected: [(&str, &str, &[&str]); 18] = [
            (&auv2, "clap_plugin_info_as_auv2", &["au_type", "au_subt"]),
            (
                &auv2,
                "clap_plugin_factory_as_auv2",
                &["manufacturer_code", "manufacturer_name", "get_auv2_info"],
            ),
            (
                &vst3,
                "clap_plugin_info_as_vst3",
                &["vendor", "componentId", "features"],
            ),
            (
                &vst3,
                "clap_plugin_factory_as_vst3",
                &[
                    "vendor",
                    "vendor_url",
                    "email_contact",
                    "get_vst3_info",
                    "get_vst3_compatibility",
                ],
            ),
            (
                &vst3,
                "clap_plugin_as_vst3",
                &["getNumMIDIChannels", "supportedNoteExpressions"],
            ),
            (
                &aax,
                "clap_plugin_aax_stem_config",
                &["name", "format_in", "format_out", "plugin_id"],
            ),
            (
                &aax,
                "clap_plugin_info_as_aax",
                &[
                    "aax_features",
                    "id_manufacturer",
                    "id_product",
                    "midi_in_name",
                    "midi_out_name",
                    "midi_in_channel_mask",
                    "midi_out_channel_mask",
                    "get_num_stem_configs",
                    "get_stem_config",
                ],
            ),
            (
                &aax,
                "clap_plugin_factory_as_aax",
                &[
                    "package_name",
                    "package_manufacturer",
                    "package_version",
                    "get_aax_info",
                    "can_apply_configuration",
                ],
            ),
            (
                &aax,
                "clap_plugin_factory_aax_extensions",
                &["get_extension"],
            ),
            (
                &aax,
                "clap_plugin_aax_stem_channel_maps",
                &["get_channel_map"],
            ),
            (&aax, "clap_plugin_aax_sidechain", &["input_port_index"]),
            (&aax, "clap_plugin_aax_aux_output", &["name", "format"]),
            (&aax, "clap_plugin_aax_aux_outputs", &["count", "outputs"]),
            (
                &aax,
                "clap_plugin_aax_meter",
                &["param_id", "meter_type", "name"],
            ),
            (&aax, "clap_plugin_aax_meters", &["count", "meters"]),
            (&aax, "clap_plugin_aax_audiosuite", &["get_plugin_id"]),
            (&aax, "clap_plugin_aax_page_table", &["file_name"]),
            (
                &wrac,
                "wrac_plugin_main_thread_hook",
                &["attach_main_thread", "detach_main_thread"],
            ),
        ];
        for (header, name, fields) in expected {
            assert_eq!(members(header, name), fields, "{name}");
        }
        assert_eq!(members(&wrac, "wrac_au_host_identifier"), ["set"]);
        assert_eq!(
            members(&wrapper_host, "clap_wrapper_host_information"),
            ["get_wrapper_flavor", "get_underlying_host_name"]
        );
    }

    /// The offsets and sizes a C compiler gives the headers' structs on a 64-bit target.
    /// The wrapper's AAX side is C++ built only with the AAX SDK, so for those structs
    /// this is the one check that both sides agree.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_structs_have_the_c_layout() {
        assert_eq!(size_of::<ClapPluginInfoAsAuv2>(), 10);
        assert_eq!(offset_of!(ClapPluginFactoryAsAuv2, get_auv2_info), 16);
        assert_eq!(size_of::<ClapPluginFactoryAsAuv2>(), 24);
        assert_eq!(offset_of!(ClapPluginInfoAsVst3, features), 16);
        assert_eq!(size_of::<ClapPluginInfoAsVst3>(), 24);
        assert_eq!(offset_of!(ClapPluginFactoryAsVst3, get_vst3_info), 24);
        assert_eq!(
            offset_of!(ClapPluginFactoryAsVst3, get_vst3_compatibility),
            32
        );
        assert_eq!(size_of::<ClapPluginFactoryAsVst3>(), 40);
        assert_eq!(size_of::<ClapPluginAsVst3>(), 16);

        assert_eq!(offset_of!(ClapPluginInfoAsAax, midi_in_name), 16);
        assert_eq!(offset_of!(ClapPluginInfoAsAax, get_num_stem_configs), 40);
        assert_eq!(offset_of!(ClapPluginInfoAsAax, get_stem_config), 48);
        assert_eq!(size_of::<ClapPluginInfoAsAax>(), 56);
        assert_eq!(offset_of!(ClapPluginFactoryAsAax, package_version), 16);
        assert_eq!(offset_of!(ClapPluginFactoryAsAax, get_aax_info), 24);
        assert_eq!(size_of::<ClapPluginFactoryAsAax>(), 40);
        assert_eq!(size_of::<ClapPluginFactoryAaxExtensions>(), 8);
        assert_eq!(offset_of!(AaxStemConfig, plugin_id), 16);
        assert_eq!(size_of::<AaxStemConfig>(), 24);
        assert_eq!(offset_of!(AaxAuxOutput, format), 8);
        assert_eq!(size_of::<AaxAuxOutput>(), 16);
        assert_eq!(offset_of!(AaxMeterConfig, meter_type), 4);
        assert_eq!(offset_of!(AaxMeterConfig, name), 8);
        assert_eq!(size_of::<AaxMeterConfig>(), 16);
        assert_eq!(offset_of!(ClapPluginAaxAuxOutputs, outputs), 8);
        assert_eq!(size_of::<ClapPluginAaxAuxOutputs>(), 16);
        assert_eq!(offset_of!(ClapPluginAaxMeters, meters), 8);
        assert_eq!(size_of::<ClapPluginAaxMeters>(), 16);
        assert_eq!(size_of::<ClapPluginAaxSidechain>(), 4);
        assert_eq!(size_of::<ClapPluginAaxAudiosuite>(), 8);
        assert_eq!(size_of::<ClapPluginAaxPageTable>(), 8);
        assert_eq!(size_of::<ClapPluginAaxStemChannelMaps>(), 8);

        assert_eq!(size_of::<PluginMainThreadHook>(), 16);
        assert_eq!(size_of::<AuHostIdentifier>(), 8);
        assert_eq!(size_of::<WrapperHostInformation>(), 16);
    }

    /// The wrapper's generated entry source declares `get_clap_entry` as
    /// `export_clap_entry!` defines it: returning the address of `clap_entry` as an
    /// integer. A struct-returning prototype there would be undefined behaviour in every
    /// wrapped binary's static initialisers.
    #[test]
    fn the_wrapper_build_declares_get_clap_entry_as_the_macro_exports_it() {
        let cmake = include_str!("../../../vendor/clap_wrapper_builder/CMakeLists.txt");
        let exported = include_str!("lib.rs");
        assert!(exported.contains("pub extern \"C\" fn get_clap_entry() -> usize {"));
        assert!(cmake.contains("std::uintptr_t get_clap_entry();"));
        assert!(cmake.contains("const std::uintptr_t internal_clap_entry = get_clap_entry();"));
        assert!(!cmake.contains("clap_plugin_entry_t get_clap_entry"));
    }
}
