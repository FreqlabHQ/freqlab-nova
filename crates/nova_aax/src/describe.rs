//! The describe phase (`ACFRegisterPlugin`): the collection of effects, each with its
//! names, category, meters, page table, create procedures, and one algorithm component per
//! stem configuration, all read from the core's descriptors.
//!
//! The plug-in only calls the host here: it asks the host's component factory for a
//! collection, effect and component descriptors and property maps, fills them, and hands
//! back the collection's plug-in definition.

use std::ffi::c_void;

use nova_plugin_api::{AaxDescriptor, AaxStemConfig, PluginDescriptor};

use crate::algorithm::{UNUSED_FIELD_SIZE, field};
use crate::com::{HostPtr, Interface, query};
use crate::entry::AaxEntry;
use crate::string::c_string;
use crate::sys::*;

/// A MIDI node's channel mask: one bit per channel, all sixteen.
const ALL_MIDI_CHANNELS: u32 = 0xFFFF;

/// What failed while describing, for the host's log.
#[derive(Debug)]
pub(crate) struct DescribeError(String);

impl std::fmt::Display for DescribeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

fn check(what: &str, result: AAX_Result) -> Result<(), DescribeError> {
    if result == AAX_SUCCESS {
        Ok(())
    } else {
        Err(DescribeError(format!("{what} failed ({result})")))
    }
}

/// The host's component factory, which makes every description object.
struct Factory(HostPtr<IACFComponentFactoryVtbl>);

impl Factory {
    fn create<V: Interface>(&self, component: &acfUID) -> Result<HostPtr<V>, DescribeError> {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: the factory is live while `self` holds its reference; the IDs and the
        // out pointer are valid for the call, and `out` gets a counted pointer or null.
        let result = unsafe {
            (self.0.vtbl().CreateComponent)(
                self.0.as_ptr(),
                component,
                std::ptr::null_mut(),
                &V::IID,
                &mut out,
            )
        };
        if result != ACF_OK {
            return Err(DescribeError(format!(
                "the host's factory made no component ({result})"
            )));
        }
        // SAFETY: CreateComponent returned a counted pointer for `V::IID`.
        unsafe { HostPtr::from_owned(out) }
            .ok_or_else(|| DescribeError("the host's factory returned null".into()))
    }

    fn property_map(&self) -> Result<HostPtr<AAX_IACFPropertyMapVtbl>, DescribeError> {
        self.create(&AAXCompID_AAXPropertyMap)
    }
}

fn add_property(
    map: &HostPtr<AAX_IACFPropertyMapVtbl>,
    property: AAX_EProperty,
    value: AAX_CPropertyValue,
) -> Result<(), DescribeError> {
    // SAFETY: the map is live while `map` holds its reference; the arguments are values.
    check("AddProperty", unsafe {
        (map.vtbl().AddProperty)(map.as_ptr(), property, value)
    })
}

/// Nova's meter IDs: `NvM0`, `NvM1`...
pub(crate) fn meter_id(index: usize) -> AAX_CTypeID {
    u32::from_be_bytes(*b"NvM0") + index as u32
}

/// The meter kinds a descriptor's `AaxMeterConfig::meter_type` carries: the codes
/// plugin.toml's `meter` values become (`nova_manifest::aax::METER_KINDS`, which a test
/// here holds these to).
mod meter_kind {
    pub(super) const INPUT: u32 = 0;
    pub(super) const OUTPUT: u32 = 1;
    pub(super) const GAIN_REDUCTION: u32 = 2;
    pub(super) const EXPANDER_GAIN_REDUCTION: u32 = 3;
    pub(super) const ANALYSIS: u32 = 4;
}

/// Whether a meter kind is a gain-reduction meter (compressor or expander), which hangs
/// from the top and shows the distance from the default.
pub(crate) fn is_reduction_meter(kind: u32) -> bool {
    matches!(
        kind,
        meter_kind::GAIN_REDUCTION | meter_kind::EXPANDER_GAIN_REDUCTION
    )
}

/// A meter kind as an AAX meter type.
fn meter_type(kind: u32) -> AAX_EMeterType {
    match kind {
        meter_kind::INPUT => AAX_eMeterType_Input,
        meter_kind::OUTPUT => AAX_eMeterType_Output,
        meter_kind::GAIN_REDUCTION => AAX_eMeterType_CLGain,
        meter_kind::EXPANDER_GAIN_REDUCTION => AAX_eMeterType_EGGain,
        meter_kind::ANALYSIS => AAX_eMeterType_Analysis,
        _ => AAX_eMeterType_Other,
    }
}

/// A four-character ID derived from `text` (FNV-1a, each byte a letter or digit), for the
/// IDs plugin.toml doesn't name: the AudioSuite plug-in ID of each stem configuration.
pub(crate) fn derived_fourcc(text: &str) -> u32 {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut hash: u32 = 0x811c_9dc5;
    for byte in text.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let mut code = [0u8; 4];
    for (index, byte) in code.iter_mut().enumerate() {
        *byte = ALPHABET[((hash >> (index * 8)) & 0xFF) as usize % ALPHABET.len()];
    }
    u32::from_be_bytes(code)
}

/// The plug-in's names, longest first: Pro Tools picks the longest that fits.
fn names(name: &str) -> Vec<String> {
    let mut names = vec![name.to_string()];
    for length in [31, 16, 12, 8, 4] {
        let short: String = name
            .chars()
            .take(length)
            .collect::<String>()
            .trim_end()
            .to_string();
        if !short.is_empty() && !names.contains(&short) {
            names.push(short);
        }
    }
    names
}

/// Fills the collection for every plug-in of the binary that has an AAX descriptor and
/// returns its plug-in definition. `[main-thread]`
///
/// # Safety
///
/// `host` is null or the host's live unknown.
pub(crate) unsafe fn register(
    entry: &'static AaxEntry,
    host: *mut c_void,
) -> Result<*mut c_void, DescribeError> {
    // SAFETY: the caller's guarantee.
    let factory = unsafe { query(host) }
        .map(Factory)
        .ok_or_else(|| DescribeError("the host has no component factory".into()))?;
    let collection: HostPtr<AAX_IACFCollectionVtbl> = factory.create(&AAXCompID_AAXCollection)?;
    let mut package = None;
    for (descriptor, aax) in entry.aax_plugins() {
        describe_effect(entry, &factory, &collection, &descriptor, &aax)?;
        package.get_or_insert((descriptor, aax));
    }
    let (descriptor, aax) =
        package.ok_or_else(|| DescribeError("no plug-in in this binary describes AAX".into()))?;
    let vendor = c_string(descriptor.vendor);
    let package_name = c_string(aax.package_name);
    // SAFETY: the collection is live while `collection` holds its reference, and the
    // strings are NUL-terminated and outlive the calls, which copy them.
    unsafe {
        check(
            "SetManufacturerName",
            (collection.vtbl().SetManufacturerName)(collection.as_ptr(), vendor.as_ptr()),
        )?;
        check(
            "AddPackageName",
            (collection.vtbl().AddPackageName)(collection.as_ptr(), package_name.as_ptr()),
        )?;
        check(
            "SetPackageVersion",
            (collection.vtbl().SetPackageVersion)(collection.as_ptr(), aax.package_version),
        )?;
    }
    let definition = collection
        .query::<IACFPluginDefinitionVtbl>()
        .ok_or_else(|| DescribeError("the collection has no plug-in definition".into()))?;
    let pointer = definition.as_ptr();
    // The reference goes to the host.
    std::mem::forget(definition);
    Ok(pointer)
}

fn describe_effect(
    entry: &'static AaxEntry,
    factory: &Factory,
    collection: &HostPtr<AAX_IACFCollectionVtbl>,
    descriptor: &PluginDescriptor,
    aax: &AaxDescriptor,
) -> Result<(), DescribeError> {
    let effect: HostPtr<AAX_IACFEffectDescriptorVtbl> =
        factory.create(&AAXCompID_AAXEffectDescriptor)?;
    let vtbl = effect.vtbl();
    let this = effect.as_ptr();
    for name in names(descriptor.name) {
        let name = c_string(&name);
        // SAFETY: `this` is the effect descriptor `effect` keeps alive; the name is
        // NUL-terminated and copied during the call.
        check("AddName", unsafe { (vtbl.AddName)(this, name.as_ptr()) })?;
    }
    // SAFETY: the live effect descriptor, with a value argument.
    check("AddCategory", unsafe {
        (vtbl.AddCategory)(this, aax.categories)
    })?;
    // The SDK documents these two as the effect's properties; `describe_component` sets
    // them on each component's map as well, where hosts have long read them.
    let properties = factory.property_map()?;
    add_property(&properties, AAX_eProperty_RequiresChunkCallsOnMainThread, 1)?;
    add_property(&properties, AAX_eProperty_ObservesTransportState, 1)?;
    if aax.always_process {
        add_property(&properties, AAX_eProperty_Constraint_AlwaysProcess, 1)?;
    }
    // SAFETY: the live effect descriptor; `properties` keeps the map alive for the call.
    check("SetProperties", unsafe {
        (vtbl.SetProperties)(this, properties.as_ptr().cast())
    })?;
    let editor = entry.has_editor(descriptor.id);
    // SAFETY: the live effect descriptor; the create procedures are `extern "C"`
    // functions of this binary with the signature the host calls them by, and the
    // binary stays loaded while the host holds what they create.
    unsafe {
        check(
            "AddProcPtr (data model)",
            (vtbl.AddProcPtr)(
                this,
                entry.create_data_model as *mut c_void,
                kAAX_ProcPtrID_Create_EffectParameters,
            ),
        )?;
        if editor {
            check(
                "AddProcPtr (GUI)",
                (vtbl.AddProcPtr)(
                    this,
                    entry.create_gui as *mut c_void,
                    kAAX_ProcPtrID_Create_EffectGUI,
                ),
            )?;
        }
    }
    if let Some(file) = aax.page_table_file {
        // SAFETY: the live effect descriptor; `file` is a static NUL-terminated name.
        check("AddResourceInfo", unsafe {
            (vtbl.AddResourceInfo)(this, AAX_eResourceType_PageTable, file.as_ptr())
        })?;
    }
    for (index, meter) in aax.meters.iter().enumerate() {
        let properties = factory.property_map()?;
        add_property(
            &properties,
            AAX_eProperty_Meter_Type,
            meter_type(meter.meter_type) as AAX_CPropertyValue,
        )?;
        let orientation = if is_reduction_meter(meter.meter_type) {
            AAX_eMeterOrientation_TopRight
        } else {
            AAX_eMeterOrientation_Default
        };
        add_property(
            &properties,
            AAX_eProperty_Meter_Orientation,
            orientation as AAX_CPropertyValue,
        )?;
        // SAFETY: the live effect descriptor; the meter's name is a static NUL-terminated
        // string (the descriptor's contract) and `properties` keeps the map alive.
        check("AddMeterDescription", unsafe {
            (vtbl.AddMeterDescription)(
                this,
                meter_id(index),
                meter.name,
                properties.as_ptr().cast(),
            )
        })?;
    }
    // SAFETY: the descriptor's function has no preconditions: it returns the length of
    // a static table.
    let stems = unsafe { (aax.get_num_stem_configs)() };
    for stem in 0..stems {
        // SAFETY: the descriptor's table has a static entry for every index below the
        // count just read.
        let config = unsafe { &*(aax.get_stem_config)(stem) };
        let component: HostPtr<AAX_IACFComponentDescriptorVtbl> =
            factory.create(&AAXCompID_AAXComponentDescriptor)?;
        let aux = describe_component(factory, &component, descriptor, aax, editor, config)?;
        entry.set_accepted_aux(descriptor.id, stem, aux);
        // SAFETY: the live effect descriptor takes its own reference to the component
        // `component` keeps alive for the call.
        check("AddComponent", unsafe {
            (vtbl.AddComponent)(this, component.as_ptr().cast())
        })?;
    }
    let id = c_string(descriptor.id);
    // SAFETY: the live collection takes its own reference to the effect; the ID is
    // NUL-terminated and copied during the call.
    check("AddEffect", unsafe {
        (collection.vtbl().AddEffect)(collection.as_ptr(), id.as_ptr(), this.cast())
    })
}

/// Describes the component of one stem configuration and returns how many of the
/// plug-in's aux output stems the host accepted for it.
fn describe_component(
    factory: &Factory,
    component: &HostPtr<AAX_IACFComponentDescriptorVtbl>,
    descriptor: &PluginDescriptor,
    aax: &AaxDescriptor,
    editor: bool,
    stem: &AaxStemConfig,
) -> Result<usize, DescribeError> {
    let vtbl = component.vtbl();
    // Every call below is on this pointer, which `component` keeps alive.
    let this = component.as_ptr();
    let unused = |index: AAX_CFieldIndex| {
        // SAFETY: the live component descriptor, with value arguments.
        check("AddPrivateData", unsafe {
            (vtbl.AddPrivateData)(
                this,
                index,
                UNUSED_FIELD_SIZE,
                AAX_ePrivateDataOptions_DefaultOptions,
            )
        })
    };
    let midi_name = c_string(descriptor.name);
    // SAFETY: the live component descriptor, with value arguments.
    unsafe {
        check("AddAudioIn", (vtbl.AddAudioIn)(this, field::AUDIO_IN))?;
        check("AddAudioOut", (vtbl.AddAudioOut)(this, field::AUDIO_OUT))?;
        check(
            "AddAudioBufferLength",
            (vtbl.AddAudioBufferLength)(this, field::BUFFER_LENGTH),
        )?;
    }
    for (index, wanted, kind) in [
        (field::MIDI_IN, aax.midi_input, AAX_eMIDINodeType_LocalInput),
        (
            field::MIDI_OUT,
            aax.midi_output,
            AAX_eMIDINodeType_LocalOutput,
        ),
    ] {
        if wanted {
            // SAFETY: the live component descriptor; the name is NUL-terminated and
            // copied during the call.
            check("AddMIDINode", unsafe {
                (vtbl.AddMIDINode)(this, index, kind, midi_name.as_ptr(), ALL_MIDI_CHANNELS)
            })?;
        } else {
            unused(index)?;
        }
    }
    // SAFETY: the live component descriptor, with value arguments.
    check("AddPrivateData (instance)", unsafe {
        (vtbl.AddPrivateData)(
            this,
            field::INSTANCE,
            std::mem::size_of::<crate::algorithm::InstanceSlot>() as i32,
            AAX_ePrivateDataOptions_DefaultOptions,
        )
    })?;
    if aax.meters.is_empty() {
        unused(field::METERS)?;
    } else {
        let ids: Vec<AAX_CTypeID> = (0..aax.meters.len()).map(meter_id).collect();
        // SAFETY: the live component descriptor; `ids` holds `ids.len()` IDs, which the
        // host copies during the call.
        check("AddMeters", unsafe {
            (vtbl.AddMeters)(this, field::METERS, ids.as_ptr(), ids.len() as u32)
        })?;
    }
    // SAFETY: the live component descriptor, with value arguments.
    check("AddDataInPort (release)", unsafe {
        (vtbl.AddDataInPort)(
            this,
            field::RELEASE,
            std::mem::size_of::<crate::instance::ReleasePacket>() as u32,
            crate::quirks::RELEASE_PORT_TYPE,
        )
    })?;
    if aax.sidechain_port.is_some() {
        // SAFETY: the live component descriptor, with a value argument.
        check("AddSideChainIn", unsafe {
            (vtbl.AddSideChainIn)(this, field::SIDECHAIN)
        })?;
    } else {
        unused(field::SIDECHAIN)?;
    }
    // The aux output stems, after the main stem's channels in the outputs.
    let accepted_aux = crate::quirks::aux_stems_the_host_accepts(aax.aux_outputs, |aux| {
        // SAFETY: the live component descriptor; the stem's name is a static
        // NUL-terminated string (the descriptor's contract).
        unsafe { (vtbl.AddAuxOutputStem)(this, 0, aux.format as i32, aux.name) == AAX_SUCCESS }
    });
    if accepted_aux < aax.aux_outputs.len() {
        log::info!(
            "aax: the host accepted {accepted_aux} of {} aux output stems",
            aax.aux_outputs.len()
        );
    }

    let properties = factory.property_map()?;
    add_property(
        &properties,
        AAX_eProperty_ManufacturerID,
        aax.manufacturer_id as i32,
    )?;
    add_property(&properties, AAX_eProperty_ProductID, aax.product_id as i32)?;
    add_property(
        &properties,
        AAX_eProperty_PlugInID_Native,
        stem.plugin_id as i32,
    )?;
    if aax.audiosuite {
        // SAFETY: the stem's name is a static NUL-terminated string (the descriptor's
        // contract).
        let name = unsafe { std::ffi::CStr::from_ptr(stem.name) }.to_string_lossy();
        let id = derived_fourcc(&format!("{} - {name} - AudioSuite", descriptor.id));
        add_property(&properties, AAX_eProperty_PlugInID_AudioSuite, id as i32)?;
    }
    add_property(
        &properties,
        AAX_eProperty_InputStemFormat,
        stem.format_in as i32,
    )?;
    add_property(
        &properties,
        AAX_eProperty_OutputStemFormat,
        stem.format_out as i32,
    )?;
    add_property(&properties, AAX_eProperty_CanBypass, 1)?;
    // Without an editor of its own, Pro Tools draws a generic one.
    add_property(&properties, AAX_eProperty_UsesClientGUI, i32::from(!editor))?;
    add_property(&properties, AAX_eProperty_RequiresChunkCallsOnMainThread, 1)?;
    // The data model and the algorithm share memory (the Native shortcut).
    add_property(
        &properties,
        AAX_eProperty_Constraint_Topology,
        AAX_eConstraintTopology_Monolithic as i32,
    )?;
    add_property(
        &properties,
        AAX_eProperty_Constraint_Location,
        AAX_eConstraintLocationMask_DataModel as i32,
    )?;
    // Each channel is one instance of the whole plug-in, not a mono copy per channel.
    add_property(&properties, AAX_eProperty_Constraint_MultiMonoSupport, 0)?;
    if aax.sidechain_port.is_some() {
        add_property(&properties, AAX_eProperty_SupportsSideChainInput, 1)?;
    }
    add_property(&properties, AAX_eProperty_ObservesTransportState, 1)?;
    for (property, value) in crate::quirks::processing_properties(aax.always_process, aax.latency) {
        add_property(&properties, property, value)?;
    }
    let mut selector: AAX_CSelector = 0;
    // SAFETY: the live component descriptor; the algorithm is an `extern "C"` function
    // of this binary with the Native process signature, `properties` keeps the map
    // alive, and `selector` is a valid out pointer.
    check("AddProcessProc_Native", unsafe {
        (vtbl.AddProcessProc_Native)(
            this,
            Some(crate::algorithm::process),
            properties.as_ptr().cast(),
            None,
            None,
            &mut selector,
        )
    })?;
    Ok(accepted_aux)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_ids_are_printable_and_stable() {
        // Sessions store these IDs: a change to the derivation orphans every AudioSuite
        // clip rendered with an earlier build.
        let stereo = derived_fourcc("com.freqlab.nova-gain - Stereo - AudioSuite");
        let mono = derived_fourcc("com.freqlab.nova-gain - Mono - AudioSuite");
        assert_eq!(stereo.to_be_bytes(), *b"PgbM");
        assert_eq!(mono.to_be_bytes(), *b"ytv2");
        assert!(stereo.to_be_bytes().iter().all(u8::is_ascii_alphanumeric));
    }

    #[test]
    fn names_shorten_without_repeats() {
        assert_eq!(names("Gain"), ["Gain"]);
        let long = names("Nova Latency Probe");
        assert_eq!(long[0], "Nova Latency Probe");
        assert!(long.contains(&"Nova Lat".to_string()));
        assert!(long.windows(2).all(|pair| pair[0].len() > pair[1].len()));
    }

    #[test]
    fn meter_kinds_are_the_codes_plugin_toml_values_become() {
        let code = |name: &str| nova_manifest::aax::aax_meter_type(name).unwrap();
        assert_eq!(meter_type(code("input")), AAX_eMeterType_Input);
        assert_eq!(meter_type(code("output")), AAX_eMeterType_Output);
        assert_eq!(meter_type(code("gain-reduction")), AAX_eMeterType_CLGain);
        assert_eq!(
            meter_type(code("expander-gain-reduction")),
            AAX_eMeterType_EGGain
        );
        assert_eq!(meter_type(code("analysis")), AAX_eMeterType_Analysis);
        assert_eq!(meter_type(code("other")), AAX_eMeterType_Other);
        for (name, kind) in nova_manifest::aax::METER_KINDS {
            assert_eq!(
                is_reduction_meter(*kind),
                name.ends_with("gain-reduction"),
                "{name}"
            );
        }
    }

    #[test]
    fn meter_ids_count_up() {
        assert_eq!(meter_id(0).to_be_bytes(), *b"NvM0");
        assert_eq!(meter_id(2).to_be_bytes(), *b"NvM2");
    }
}
