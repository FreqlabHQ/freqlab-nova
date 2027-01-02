use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

use clap_sys::plugin::clap_plugin_descriptor;
use clap_sys::plugin_features::{
    CLAP_PLUGIN_FEATURE_AMBISONIC, CLAP_PLUGIN_FEATURE_ANALYZER, CLAP_PLUGIN_FEATURE_AUDIO_EFFECT,
    CLAP_PLUGIN_FEATURE_CHORUS, CLAP_PLUGIN_FEATURE_COMPRESSOR, CLAP_PLUGIN_FEATURE_DEESSER,
    CLAP_PLUGIN_FEATURE_DELAY, CLAP_PLUGIN_FEATURE_DISTORTION, CLAP_PLUGIN_FEATURE_DRUM,
    CLAP_PLUGIN_FEATURE_DRUM_MACHINE, CLAP_PLUGIN_FEATURE_EQUALIZER, CLAP_PLUGIN_FEATURE_EXPANDER,
    CLAP_PLUGIN_FEATURE_FILTER, CLAP_PLUGIN_FEATURE_FLANGER, CLAP_PLUGIN_FEATURE_FREQUENCY_SHIFTER,
    CLAP_PLUGIN_FEATURE_GATE, CLAP_PLUGIN_FEATURE_GLITCH, CLAP_PLUGIN_FEATURE_GRANULAR,
    CLAP_PLUGIN_FEATURE_INSTRUMENT, CLAP_PLUGIN_FEATURE_LIMITER, CLAP_PLUGIN_FEATURE_MASTERING,
    CLAP_PLUGIN_FEATURE_MIXING, CLAP_PLUGIN_FEATURE_MONO, CLAP_PLUGIN_FEATURE_MULTI_EFFECTS,
    CLAP_PLUGIN_FEATURE_NOTE_DETECTOR, CLAP_PLUGIN_FEATURE_NOTE_EFFECT,
    CLAP_PLUGIN_FEATURE_PHASE_VOCODER, CLAP_PLUGIN_FEATURE_PHASER,
    CLAP_PLUGIN_FEATURE_PITCH_CORRECTION, CLAP_PLUGIN_FEATURE_PITCH_SHIFTER,
    CLAP_PLUGIN_FEATURE_RESTORATION, CLAP_PLUGIN_FEATURE_REVERB, CLAP_PLUGIN_FEATURE_SAMPLER,
    CLAP_PLUGIN_FEATURE_STEREO, CLAP_PLUGIN_FEATURE_SURROUND, CLAP_PLUGIN_FEATURE_SYNTHESIZER,
    CLAP_PLUGIN_FEATURE_TRANSIENT_SHAPER, CLAP_PLUGIN_FEATURE_TREMOLO, CLAP_PLUGIN_FEATURE_UTILITY,
};
use clap_sys::version::CLAP_VERSION;
use nova_plugin_api::{PluginDescriptor, PluginFeature};

use crate::clap_wrapper_h::{
    CLAP_PLUGIN_AAX_AUDIOSUITE, CLAP_PLUGIN_AAX_AUX_OUTPUTS, CLAP_PLUGIN_AAX_METERS,
    CLAP_PLUGIN_AAX_PAGE_TABLE, CLAP_PLUGIN_AAX_PROCESSING, CLAP_PLUGIN_AAX_SIDECHAIN,
    CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS, ClapPluginAaxAudiosuite, ClapPluginAaxAuxOutputs,
    ClapPluginAaxMeters, ClapPluginAaxPageTable, ClapPluginAaxProcessing, ClapPluginAaxSidechain,
    ClapPluginAaxStemChannelMaps, ClapPluginInfoAsAax, ClapPluginInfoAsVst3,
};

fn plugin_feature_cstr(feature: PluginFeature) -> &'static CStr {
    match feature {
        PluginFeature::AudioEffect => CLAP_PLUGIN_FEATURE_AUDIO_EFFECT,
        PluginFeature::Analyzer => CLAP_PLUGIN_FEATURE_ANALYZER,
        PluginFeature::Ambisonic => CLAP_PLUGIN_FEATURE_AMBISONIC,
        PluginFeature::Chorus => CLAP_PLUGIN_FEATURE_CHORUS,
        PluginFeature::Compressor => CLAP_PLUGIN_FEATURE_COMPRESSOR,
        PluginFeature::DeEsser => CLAP_PLUGIN_FEATURE_DEESSER,
        PluginFeature::Delay => CLAP_PLUGIN_FEATURE_DELAY,
        PluginFeature::Instrument => CLAP_PLUGIN_FEATURE_INSTRUMENT,
        PluginFeature::NoteEffect => CLAP_PLUGIN_FEATURE_NOTE_EFFECT,
        PluginFeature::NoteDetector => CLAP_PLUGIN_FEATURE_NOTE_DETECTOR,
        PluginFeature::Drum => CLAP_PLUGIN_FEATURE_DRUM,
        PluginFeature::DrumMachine => CLAP_PLUGIN_FEATURE_DRUM_MACHINE,
        PluginFeature::Equalizer => CLAP_PLUGIN_FEATURE_EQUALIZER,
        PluginFeature::Expander => CLAP_PLUGIN_FEATURE_EXPANDER,
        PluginFeature::Filter => CLAP_PLUGIN_FEATURE_FILTER,
        PluginFeature::Flanger => CLAP_PLUGIN_FEATURE_FLANGER,
        PluginFeature::FrequencyShifter => CLAP_PLUGIN_FEATURE_FREQUENCY_SHIFTER,
        PluginFeature::Gate => CLAP_PLUGIN_FEATURE_GATE,
        PluginFeature::Glitch => CLAP_PLUGIN_FEATURE_GLITCH,
        PluginFeature::Granular => CLAP_PLUGIN_FEATURE_GRANULAR,
        PluginFeature::Distortion => CLAP_PLUGIN_FEATURE_DISTORTION,
        PluginFeature::Limiter => CLAP_PLUGIN_FEATURE_LIMITER,
        PluginFeature::Mastering => CLAP_PLUGIN_FEATURE_MASTERING,
        PluginFeature::Mixing => CLAP_PLUGIN_FEATURE_MIXING,
        PluginFeature::Mono => CLAP_PLUGIN_FEATURE_MONO,
        PluginFeature::MultiEffects => CLAP_PLUGIN_FEATURE_MULTI_EFFECTS,
        PluginFeature::Phaser => CLAP_PLUGIN_FEATURE_PHASER,
        PluginFeature::PhaseVocoder => CLAP_PLUGIN_FEATURE_PHASE_VOCODER,
        PluginFeature::PitchCorrection => CLAP_PLUGIN_FEATURE_PITCH_CORRECTION,
        PluginFeature::PitchShifter => CLAP_PLUGIN_FEATURE_PITCH_SHIFTER,
        PluginFeature::Restoration => CLAP_PLUGIN_FEATURE_RESTORATION,
        PluginFeature::Reverb => CLAP_PLUGIN_FEATURE_REVERB,
        PluginFeature::Sampler => CLAP_PLUGIN_FEATURE_SAMPLER,
        PluginFeature::Stereo => CLAP_PLUGIN_FEATURE_STEREO,
        PluginFeature::Surround => CLAP_PLUGIN_FEATURE_SURROUND,
        PluginFeature::Synthesizer => CLAP_PLUGIN_FEATURE_SYNTHESIZER,
        PluginFeature::TransientShaper => CLAP_PLUGIN_FEATURE_TRANSIENT_SHAPER,
        PluginFeature::Tremolo => CLAP_PLUGIN_FEATURE_TREMOLO,
        PluginFeature::Utility => CLAP_PLUGIN_FEATURE_UTILITY,
    }
}

/// The AAX extensions of one plugin (clapwrapper/aax.h's
/// `clap_plugin_factory_aax_extensions`), handed to the wrapper by pointer.
struct AaxExtensions {
    stem_channel_maps: ClapPluginAaxStemChannelMaps,
    sidechain: Option<ClapPluginAaxSidechain>,
    aux_outputs: Option<ClapPluginAaxAuxOutputs>,
    meters: Option<ClapPluginAaxMeters>,
    audiosuite: Option<ClapPluginAaxAudiosuite>,
    page_table: Option<ClapPluginAaxPageTable>,
    processing: ClapPluginAaxProcessing,
}

// `clap_plugin_descriptor` holds only pointers, so the strings and the feature array they
// point into live in the same storage.
pub(crate) struct ClapDescriptorStorage {
    descriptor: PluginDescriptor,
    _id: CString,
    _name: CString,
    _vendor: CString,
    _url: CString,
    _manual_url: CString,
    _support_url: CString,
    /// The VST3 factory's contact e-mail: the support URL's address when it is a `mailto:`
    /// link, else empty (clap-wrapper's fallback is the placeholder "info@").
    email_contact: CString,
    _version: CString,
    _description: CString,
    _feature_ptrs: Vec<*const c_char>,
    auv2_manufacturer_code: Option<CString>,
    auv2_manufacturer_name: Option<CString>,
    // Owners of the pointers `vst3_info` hands to clap-wrapper's factory extension.
    _vst3_subcategories: Option<CString>,
    _vst3_component_id: Option<Box<[u8; 16]>>,
    vst3_info: Option<ClapPluginInfoAsVst3>,
    // Returned through a factory extension before any plugin instance exists, so it lives
    // with the descriptor.
    aax_package_name: Option<CString>,
    // AAX MIDI node names, owned here like the package name.
    _aax_midi_in_name: Option<CString>,
    _aax_midi_out_name: Option<CString>,
    aax_info: Option<ClapPluginInfoAsAax>,
    aax_extensions: Option<AaxExtensions>,
    clap_descriptor: clap_plugin_descriptor,
}

// SAFETY: the descriptor storage is not mutated after initialization. Raw pointers point
// into CString/Vec fields owned by this struct, not external memory, so sharing them
// causes no data race.
unsafe impl Sync for ClapDescriptorStorage {}
// SAFETY: as for the `Sync` impl above: the same pointers and the same immutability.
unsafe impl Send for ClapDescriptorStorage {}

/// A descriptor string that can't be handed to a host: C strings end at their first NUL.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NulInDescriptor {
    field: &'static str,
}

impl std::fmt::Display for NulInDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "its {} contains a NUL byte", self.field)
    }
}

impl ClapDescriptorStorage {
    /// The C form of `descriptor`. Refused when one of its strings contains a NUL byte,
    /// which a host would read as the string's end.
    pub(crate) fn new(descriptor: PluginDescriptor) -> Result<Self, NulInDescriptor> {
        let id = cstring("id", descriptor.id)?;
        let name = cstring("name", descriptor.name)?;
        let vendor = cstring("vendor", descriptor.vendor)?;
        let url = cstring("url", descriptor.url)?;
        let manual_url = cstring("manual URL", descriptor.manual_url)?;
        let support_url = cstring("support URL", descriptor.support_url)?;
        let email_contact = cstring(
            "support URL",
            nova_format_runtime::support_email(descriptor.support_url),
        )?;
        let version = cstring("version", descriptor.version)?;
        let description = cstring("description", descriptor.description)?;

        let mut feature_ptrs = descriptor
            .features
            .iter()
            .map(|feature| plugin_feature_cstr(*feature).as_ptr())
            .collect::<Vec<_>>();
        feature_ptrs.push(ptr::null());

        let auv2_manufacturer_code = descriptor
            .auv2
            .map(|auv2| cstring("AU manufacturer code", auv2.manufacturer_code))
            .transpose()?;
        let auv2_manufacturer_name = descriptor
            .auv2
            .map(|auv2| cstring("AU manufacturer name", auv2.manufacturer_name))
            .transpose()?;
        let vst3_subcategories = descriptor
            .vst3
            .map(|vst3| cstring("VST3 subcategories", vst3.subcategories))
            .transpose()?;
        let vst3_component_id = descriptor.vst3.map(|vst3| Box::new(vst3.component_id));
        let aax_package_name = descriptor
            .aax
            .map(|aax| cstring("AAX package name", aax.package_name))
            .transpose()?;
        let vst3_info = descriptor.vst3.map(|_| ClapPluginInfoAsVst3 {
            vendor: vendor.as_ptr(),
            component_id: vst3_component_id
                .as_deref()
                .map_or(ptr::null(), |value| value as *const [u8; 16]),
            features: vst3_subcategories
                .as_ref()
                .map(|value| value.as_ptr())
                .unwrap_or(ptr::null()),
        });
        // AAX MIDI nodes are named after the plugin, the output node "<name> Out", and
        // carry all 16 channels.
        let aax_midi_in_name = descriptor
            .aax
            .filter(|aax| aax.midi_input)
            .map(|_| name.clone());
        let aax_midi_out_name = descriptor
            .aax
            .filter(|aax| aax.midi_output)
            .map(|_| cstring("name", format!("{} Out", descriptor.name)))
            .transpose()?;
        let name_ptr = |name: &Option<CString>| name.as_ref().map_or(ptr::null(), |n| n.as_ptr());
        let aax_info = descriptor.aax.map(|aax| ClapPluginInfoAsAax {
            aax_features: aax.categories,
            id_manufacturer: aax.manufacturer_id,
            id_product: aax.product_id,
            midi_in_name: name_ptr(&aax_midi_in_name),
            midi_out_name: name_ptr(&aax_midi_out_name),
            midi_in_channel_mask: if aax.midi_input { 0xFFFF } else { 0 },
            midi_out_channel_mask: if aax.midi_output { 0xFFFF } else { 0 },
            get_num_stem_configs: Some(aax.get_num_stem_configs),
            get_stem_config: Some(aax.get_stem_config),
        });
        let aax_extensions = descriptor.aax.map(|aax| AaxExtensions {
            stem_channel_maps: ClapPluginAaxStemChannelMaps {
                get_channel_map: Some(aax.get_stem_channel_map),
            },
            sidechain: aax
                .sidechain_port
                .map(|input_port_index| ClapPluginAaxSidechain { input_port_index }),
            aux_outputs: (!aax.aux_outputs.is_empty()).then_some(ClapPluginAaxAuxOutputs {
                count: aax.aux_outputs.len() as u32,
                outputs: aax.aux_outputs.as_ptr(),
            }),
            meters: (!aax.meters.is_empty()).then_some(ClapPluginAaxMeters {
                count: aax.meters.len() as u32,
                meters: aax.meters.as_ptr(),
            }),
            audiosuite: aax.audiosuite.then_some(ClapPluginAaxAudiosuite {
                get_plugin_id: None,
            }),
            page_table: aax.page_table_file.map(|file| ClapPluginAaxPageTable {
                file_name: file.as_ptr(),
            }),
            processing: ClapPluginAaxProcessing {
                always_process: aax.always_process,
                latency: aax.latency,
            },
        });

        let clap_descriptor = clap_plugin_descriptor {
            clap_version: CLAP_VERSION,
            id: id.as_ptr(),
            name: name.as_ptr(),
            vendor: vendor.as_ptr(),
            url: url.as_ptr(),
            manual_url: manual_url.as_ptr(),
            support_url: support_url.as_ptr(),
            version: version.as_ptr(),
            description: description.as_ptr(),
            features: feature_ptrs.as_ptr(),
        };

        Ok(Self {
            descriptor,
            _id: id,
            _name: name,
            _vendor: vendor,
            _url: url,
            _manual_url: manual_url,
            _support_url: support_url,
            email_contact,
            _version: version,
            _description: description,
            _feature_ptrs: feature_ptrs,
            auv2_manufacturer_code,
            auv2_manufacturer_name,
            _vst3_subcategories: vst3_subcategories,
            _vst3_component_id: vst3_component_id,
            vst3_info,
            aax_package_name,
            _aax_midi_in_name: aax_midi_in_name,
            _aax_midi_out_name: aax_midi_out_name,
            aax_info,
            aax_extensions,
            clap_descriptor,
        })
    }

    pub(crate) fn clap_descriptor(&self) -> *const clap_plugin_descriptor {
        &self.clap_descriptor
    }

    pub(crate) fn vendor_ptr(&self) -> *const c_char {
        self.clap_descriptor.vendor
    }

    pub(crate) fn url_ptr(&self) -> *const c_char {
        self.clap_descriptor.url
    }

    pub(crate) fn email_contact_ptr(&self) -> *const c_char {
        self.email_contact.as_ptr()
    }

    pub(crate) fn auv2_manufacturer_code_ptr(&self) -> Option<*const c_char> {
        self.auv2_manufacturer_code
            .as_ref()
            .map(|value| value.as_ptr())
    }

    pub(crate) fn auv2_manufacturer_name_ptr(&self) -> Option<*const c_char> {
        self.auv2_manufacturer_name
            .as_ref()
            .map(|value| value.as_ptr())
    }

    pub(crate) fn vst3_info_ptr(&self) -> Option<*const ClapPluginInfoAsVst3> {
        self.vst3_info
            .as_ref()
            .map(|value| value as *const ClapPluginInfoAsVst3)
    }

    pub(crate) fn aax_info_ptr(&self) -> Option<*const ClapPluginInfoAsAax> {
        self.aax_info
            .as_ref()
            .map(|value| value as *const ClapPluginInfoAsAax)
    }

    /// The struct of AAX extension `id` (clapwrapper/aax.h), or null when this plugin has
    /// none: an absent extension is how the wrapper learns there is no side-chain, say.
    pub(crate) fn aax_extension_ptr(&self, id: &CStr) -> *const c_void {
        fn ptr_of<T>(value: &T) -> *const c_void {
            (value as *const T).cast()
        }
        let Some(ext) = &self.aax_extensions else {
            return ptr::null();
        };
        fn ptr_of_optional<T>(value: &Option<T>) -> *const c_void {
            value.as_ref().map_or(ptr::null(), ptr_of)
        }
        if id == CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS {
            ptr_of(&ext.stem_channel_maps)
        } else if id == CLAP_PLUGIN_AAX_SIDECHAIN {
            ptr_of_optional(&ext.sidechain)
        } else if id == CLAP_PLUGIN_AAX_AUX_OUTPUTS {
            ptr_of_optional(&ext.aux_outputs)
        } else if id == CLAP_PLUGIN_AAX_METERS {
            ptr_of_optional(&ext.meters)
        } else if id == CLAP_PLUGIN_AAX_AUDIOSUITE {
            ptr_of_optional(&ext.audiosuite)
        } else if id == CLAP_PLUGIN_AAX_PAGE_TABLE {
            ptr_of_optional(&ext.page_table)
        } else if id == CLAP_PLUGIN_AAX_PROCESSING {
            ptr_of(&ext.processing)
        } else {
            ptr::null()
        }
    }

    pub(crate) fn aax_package_name_ptr(&self) -> Option<*const c_char> {
        self.aax_package_name.as_ref().map(|value| value.as_ptr())
    }

    pub(crate) fn aax_package_version(&self) -> Option<u32> {
        self.descriptor.aax.map(|aax| aax.package_version)
    }

    pub(crate) fn descriptor(&self) -> PluginDescriptor {
        self.descriptor
    }
}

/// `value` as a C string, or which descriptor `field` it was when it holds a NUL.
fn cstring(field: &'static str, value: impl Into<Vec<u8>>) -> Result<CString, NulInDescriptor> {
    CString::new(value).map_err(|_| NulInDescriptor { field })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::{AaxDescriptor, AaxMeterConfig, AaxStemConfig};
    use std::ffi::CStr;

    unsafe extern "C" fn no_stems() -> u32 {
        0
    }
    unsafe extern "C" fn no_stem(_index: u32) -> *const AaxStemConfig {
        ptr::null()
    }

    unsafe extern "C" fn no_map(_stem_index: u32, _is_input: bool) -> *const u8 {
        ptr::null()
    }

    static METERS: [AaxMeterConfig; 1] = [AaxMeterConfig {
        param_id: 7,
        meter_type: 2,
        name: c"Gain Reduction".as_ptr(),
    }];

    fn aax(midi_input: bool, midi_output: bool) -> PluginDescriptor {
        PluginDescriptor {
            id: "com.test.aax",
            name: "Test Synth",
            vendor: "Test",
            url: "",
            manual_url: "",
            support_url: "",
            version: "1.0.0",
            description: "",
            features: &[],
            auv2: None,
            vst3: None,
            lv2: None,
            aax: Some(AaxDescriptor {
                package_name: "Test",
                package_version: 0x0100_0000,
                categories: 0x800,
                manufacturer_id: 1,
                product_id: 2,
                get_num_stem_configs: no_stems,
                get_stem_config: no_stem,
                get_stem_channel_map: no_map,
                sidechain_port: Some(1),
                meters: &METERS,
                aux_outputs: &[],
                audiosuite: true,
                page_table_file: Some(c"Pages.xml"),
                midi_input,
                midi_output,
                always_process: true,
                latency: 64,
            }),
        }
    }

    #[test]
    fn aax_info_names_midi_nodes() {
        let storage = ClapDescriptorStorage::new(aax(true, true)).unwrap();
        // SAFETY: the info lives in `storage`, which outlives the reference.
        let info = unsafe { &*storage.aax_info_ptr().unwrap() };
        // SAFETY: the names are NUL-terminated strings `storage` owns.
        let name = |ptr: *const c_char| unsafe { CStr::from_ptr(ptr) }.to_str().unwrap();
        assert_eq!(name(info.midi_in_name), "Test Synth");
        assert_eq!(name(info.midi_out_name), "Test Synth Out");
        assert_eq!(
            (info.midi_in_channel_mask, info.midi_out_channel_mask),
            (0xFFFF, 0xFFFF)
        );

        // Without MIDI the wrapper must describe no MIDI nodes: null names.
        let storage = ClapDescriptorStorage::new(aax(false, false)).unwrap();
        // SAFETY: as above.
        let info = unsafe { &*storage.aax_info_ptr().unwrap() };
        assert!(info.midi_in_name.is_null() && info.midi_out_name.is_null());
    }

    #[test]
    fn a_descriptor_with_a_nul_in_a_string_is_refused_by_name() {
        let mut descriptor = aax(true, true);
        descriptor.vendor = "Te\0st";
        let error = ClapDescriptorStorage::new(descriptor).err().unwrap();
        assert_eq!(error.to_string(), "its vendor contains a NUL byte");

        let mut descriptor = aax(true, true);
        descriptor.auv2 = Some(nova_plugin_api::Auv2Descriptor {
            manufacturer_code: *b"Ab\0d",
            manufacturer_name: "Test",
            plugin_type: *b"aufx",
            plugin_subtype: *b"test",
        });
        let error = ClapDescriptorStorage::new(descriptor).err().unwrap();
        assert_eq!(
            error.to_string(),
            "its AU manufacturer code contains a NUL byte"
        );
    }

    #[test]
    fn aax_extensions_carry_sidechain_meters_audiosuite_and_page_table() {
        let storage = ClapDescriptorStorage::new(aax(true, true)).unwrap();
        let ext = |id: &CStr| storage.aax_extension_ptr(id);

        // SAFETY: each ID is answered with a pointer to the struct `clapwrapper/aax.h`
        // defines for it, owned by `storage`, which outlives this block; each reference
        // is checked non-null by `expect`.
        unsafe {
            let sidechain = ext(CLAP_PLUGIN_AAX_SIDECHAIN)
                .cast::<ClapPluginAaxSidechain>()
                .as_ref()
                .expect("sidechain");
            assert_eq!(sidechain.input_port_index, 1);
            let meters = ext(CLAP_PLUGIN_AAX_METERS)
                .cast::<ClapPluginAaxMeters>()
                .as_ref()
                .expect("meters");
            assert_eq!(meters.count, 1);
            assert_eq!((*meters.meters).param_id, 7);
            let audiosuite = ext(CLAP_PLUGIN_AAX_AUDIOSUITE)
                .cast::<ClapPluginAaxAudiosuite>()
                .as_ref()
                .expect("audiosuite");
            assert!(audiosuite.get_plugin_id.is_none());
            let page_table = ext(CLAP_PLUGIN_AAX_PAGE_TABLE)
                .cast::<ClapPluginAaxPageTable>()
                .as_ref()
                .expect("page table");
            let file = CStr::from_ptr(page_table.file_name);
            assert_eq!(file.to_str().unwrap(), "Pages.xml");
            let maps = ext(CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS)
                .cast::<ClapPluginAaxStemChannelMaps>()
                .as_ref()
                .expect("channel maps");
            assert!(maps.get_channel_map.is_some());
            let processing = ext(CLAP_PLUGIN_AAX_PROCESSING)
                .cast::<ClapPluginAaxProcessing>()
                .as_ref()
                .expect("processing");
            assert!(processing.always_process);
            assert_eq!(processing.latency, 64);
        }

        // An extension the plugin has nothing for is absent, not empty: no aux outputs here,
        // and an unknown id.
        assert!(ext(CLAP_PLUGIN_AAX_AUX_OUTPUTS).is_null());
        assert!(ext(c"clap.plugin-aax-something/1").is_null());

        let mut descriptor = aax(false, false);
        if let Some(aax) = descriptor.aax.as_mut() {
            aax.sidechain_port = None;
            aax.audiosuite = false;
            aax.page_table_file = None;
        }
        let storage = ClapDescriptorStorage::new(descriptor).unwrap();
        assert!(
            storage
                .aax_extension_ptr(CLAP_PLUGIN_AAX_SIDECHAIN)
                .is_null()
        );
        assert!(
            storage
                .aax_extension_ptr(CLAP_PLUGIN_AAX_AUDIOSUITE)
                .is_null()
        );
        assert!(
            storage
                .aax_extension_ptr(CLAP_PLUGIN_AAX_PAGE_TABLE)
                .is_null()
        );
    }
}
