//! The host's ACF objects: reference counted, recording what the plug-in tells them.

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU32, Ordering};

use nova_aax::sys::*;
use parking_lot::Mutex;

use super::HostConfig;

pub(crate) fn same_iid(a: &acfIID, b: &acfIID) -> bool {
    a.Data1 == b.Data1 && a.Data2 == b.Data2 && a.Data3 == b.Data3 && a.Data4 == b.Data4
}

/// A host object: the vtable pointer first, as ACF requires.
#[repr(C)]
pub(crate) struct Obj<T: 'static> {
    vtbl: *const c_void,
    refs: AtomicU32,
    iids: &'static [&'static acfIID],
    pub(crate) data: T,
}

impl<T: 'static> Obj<T> {
    /// A new object with one reference, owned by the caller.
    pub(crate) fn create(
        vtbl: *const c_void,
        iids: &'static [&'static acfIID],
        data: T,
    ) -> *mut c_void {
        Box::into_raw(Box::new(Self {
            vtbl,
            refs: AtomicU32::new(1),
            iids,
            data,
        }))
        .cast()
    }

    /// # Safety
    ///
    /// `this` is a live `Obj<T>`.
    pub(crate) unsafe fn data<'a>(this: *mut c_void) -> &'a T {
        // SAFETY: the caller's guarantee.
        unsafe { &(*this.cast::<Self>()).data }
    }
}

pub(crate) unsafe extern "system" fn query_interface<T: 'static>(
    this: *mut c_void,
    iid: *const acfIID,
    out: *mut *mut c_void,
) -> ACFRESULT {
    // SAFETY: called through this object's vtable, so `this` is a live `Obj<T>`.
    let object = unsafe { &*this.cast::<Obj<T>>() };
    // SAFETY: the plug-in passes a valid ID for the call.
    let iid = unsafe { &*iid };
    if same_iid(iid, &IID_IACFUnknown) || object.iids.iter().any(|known| same_iid(iid, known)) {
        object.refs.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the plug-in passes an out pointer valid for the call.
        unsafe { *out = this };
        ACF_OK
    } else {
        // SAFETY: the plug-in passes an out pointer valid for the call.
        unsafe { *out = std::ptr::null_mut() };
        ACF_E_NOINTERFACE
    }
}

pub(crate) unsafe extern "system" fn add_ref<T: 'static>(this: *mut c_void) -> acfUInt32 {
    // SAFETY: called through this object's vtable, so `this` is a live `Obj<T>`.
    let object = unsafe { &*this.cast::<Obj<T>>() };
    object.refs.fetch_add(1, Ordering::Relaxed) + 1
}

pub(crate) unsafe extern "system" fn release<T: 'static>(this: *mut c_void) -> acfUInt32 {
    // SAFETY: called through this object's vtable, so `this` is a live `Obj<T>`.
    let object = unsafe { &*this.cast::<Obj<T>>() };
    let remaining = object.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if remaining == 0 {
        // SAFETY: the last reference is gone, and the object came from `Box::into_raw` in
        // `create`.
        drop(unsafe { Box::from_raw(this.cast::<Obj<T>>()) });
    }
    remaining
}

/// Releases a reference to any ACF object.
pub(crate) fn release_any(this: *mut c_void) {
    if this.is_null() {
        return;
    }
    // SAFETY: not null, so a live ACF object the caller holds a reference to, whose vtable
    // starts with IACFUnknown's slots.
    unsafe { ((**this.cast::<*const IACFUnknownVtbl>()).Release)(this) };
}

pub(crate) fn c_str(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the plug-in passes a NUL-terminated string valid for the call.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

// Property maps.

#[derive(Debug, Default, Clone)]
pub(crate) struct Properties(pub(crate) Vec<(AAX_EProperty, i64)>);

impl Properties {
    pub(crate) fn get(&self, property: AAX_EProperty) -> Option<i64> {
        self.0
            .iter()
            .rev()
            .find(|(key, _)| *key == property)
            .map(|(_, value)| *value)
    }
}

pub(crate) type PropertyMap = Mutex<Properties>;

unsafe extern "system" fn map_get(
    this: *mut c_void,
    property: AAX_EProperty,
    out: *mut AAX_CPropertyValue,
) -> AAX_CBoolean {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    let map = unsafe { Obj::<PropertyMap>::data(this) }.lock();
    match map.get(property) {
        Some(value) => {
            // SAFETY: the plug-in passes an out pointer valid for the call.
            unsafe { *out = value as AAX_CPropertyValue };
            1
        }
        None => 0,
    }
}

unsafe extern "system" fn map_add(
    this: *mut c_void,
    property: AAX_EProperty,
    value: AAX_CPropertyValue,
) -> AAX_Result {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<PropertyMap>::data(this) }
        .lock()
        .0
        .push((property, i64::from(value)));
    AAX_SUCCESS
}

unsafe extern "system" fn map_remove(this: *mut c_void, property: AAX_EProperty) -> AAX_Result {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<PropertyMap>::data(this) }
        .lock()
        .0
        .retain(|(key, _)| *key != property);
    AAX_SUCCESS
}

unsafe extern "system" fn map_add_ids(
    _this: *mut c_void,
    _property: AAX_EProperty,
    _ids: *const AAX_SPlugInIdentifierTriad,
    _count: u32,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn map_get_ids(
    _this: *mut c_void,
    _property: AAX_EProperty,
    _ids: *mut *const AAX_SPlugInIdentifierTriad,
    _count: *mut u32,
) -> AAX_CBoolean {
    0
}

unsafe extern "system" fn map_get64(
    this: *mut c_void,
    property: AAX_EProperty,
    out: *mut AAX_CPropertyValue64,
) -> AAX_CBoolean {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    let map = unsafe { Obj::<PropertyMap>::data(this) }.lock();
    match map.get(property) {
        Some(value) => {
            // SAFETY: the plug-in passes an out pointer valid for the call.
            unsafe { *out = value };
            1
        }
        None => 0,
    }
}

unsafe extern "system" fn map_add64(
    this: *mut c_void,
    property: AAX_EProperty,
    value: AAX_CPropertyValue64,
) -> AAX_Result {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<PropertyMap>::data(this) }
        .lock()
        .0
        .push((property, value));
    AAX_SUCCESS
}

static MAP_VTBL: AAX_IACFPropertyMap_V3Vtbl = AAX_IACFPropertyMap_V3Vtbl {
    AddProperty: map_add,
    AddProperty64: map_add64,
    AddPropertyWithIDArray: map_add_ids,
    AddRef: add_ref::<PropertyMap>,
    GetProperty: map_get,
    GetProperty64: map_get64,
    GetPropertyWithIDArray: map_get_ids,
    QueryInterface: query_interface::<PropertyMap>,
    Release: release::<PropertyMap>,
    RemoveProperty: map_remove,
};

static MAP_IIDS: [&acfIID; 3] = [
    &IID_IAAXPropertyMapV1,
    &IID_IAAXPropertyMapV2,
    &IID_IAAXPropertyMapV3,
];

fn new_property_map() -> *mut c_void {
    Obj::create(
        (&MAP_VTBL as *const AAX_IACFPropertyMap_V3Vtbl).cast(),
        &MAP_IIDS,
        PropertyMap::default(),
    )
}

/// The properties of a map the plug-in passes back (one this host made).
pub(crate) fn properties_of(map: *mut IACFUnknown) -> Properties {
    if map.is_null() {
        return Properties::default();
    }
    // SAFETY: the plug-in passes back a property map this host's factory made.
    unsafe { Obj::<PropertyMap>::data(map.cast()) }
        .lock()
        .clone()
}

// Component descriptors.

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Field {
    AudioIn,
    AudioOut,
    BufferLength,
    SideChain,
    DataIn {
        size: u32,
    },
    Private {
        size: i32,
    },
    MidiNode {
        kind: AAX_EMIDINodeType,
        name: String,
    },
    Meters {
        ids: Vec<AAX_CTypeID>,
    },
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Component {
    pub(crate) fields: Vec<(AAX_CFieldIndex, Field)>,
    /// The aux output stems the host accepted.
    pub(crate) aux_outputs: Vec<(i32, String)>,
    /// How many it accepts before refusing ([`HostConfig::aux_stems_accepted`]).
    aux_stems_accepted: usize,
    pub(crate) process: CProcessProc,
    pub(crate) properties: Properties,
}

type ComponentData = Mutex<Component>;

fn component(this: *mut c_void) -> parking_lot::MutexGuard<'static, Component> {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<ComponentData>::data(this) }.lock()
}

fn add_field(this: *mut c_void, index: AAX_CFieldIndex, field: Field) -> AAX_Result {
    let mut component = component(this);
    if component
        .fields
        .iter()
        .any(|(existing, _)| *existing == index)
    {
        return AAX_ERROR_INVALID_FIELD_INDEX;
    }
    component.fields.push((index, field));
    AAX_SUCCESS
}

unsafe extern "system" fn comp_clear(this: *mut c_void) -> AAX_Result {
    let mut component = component(this);
    *component = Component {
        aux_stems_accepted: component.aux_stems_accepted,
        ..Component::default()
    };
    AAX_SUCCESS
}

unsafe extern "system" fn comp_reserved(
    _this: *mut c_void,
    _index: AAX_CFieldIndex,
    _kind: u32,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn comp_audio_in(this: *mut c_void, index: AAX_CFieldIndex) -> AAX_Result {
    add_field(this, index, Field::AudioIn)
}

unsafe extern "system" fn comp_audio_out(this: *mut c_void, index: AAX_CFieldIndex) -> AAX_Result {
    add_field(this, index, Field::AudioOut)
}

unsafe extern "system" fn comp_buffer_length(
    this: *mut c_void,
    index: AAX_CFieldIndex,
) -> AAX_Result {
    add_field(this, index, Field::BufferLength)
}

unsafe extern "system" fn comp_unsupported_field(
    _this: *mut c_void,
    _index: AAX_CFieldIndex,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn comp_sidechain(this: *mut c_void, index: AAX_CFieldIndex) -> AAX_Result {
    add_field(this, index, Field::SideChain)
}

unsafe extern "system" fn comp_data_in(
    this: *mut c_void,
    index: AAX_CFieldIndex,
    size: u32,
    _kind: AAX_EDataInPortType,
) -> AAX_Result {
    add_field(this, index, Field::DataIn { size })
}

unsafe extern "system" fn comp_aux_output(
    this: *mut c_void,
    _index: AAX_CFieldIndex,
    format: i32,
    name: *const c_char,
) -> AAX_Result {
    let mut component = component(this);
    if component.aux_outputs.len() >= component.aux_stems_accepted {
        return AAX_ERROR_UNIMPLEMENTED;
    }
    component.aux_outputs.push((format, c_str(name)));
    AAX_SUCCESS
}

unsafe extern "system" fn comp_private(
    this: *mut c_void,
    index: AAX_CFieldIndex,
    size: i32,
    _options: u32,
) -> AAX_Result {
    add_field(this, index, Field::Private { size })
}

unsafe extern "system" fn comp_dma(
    _this: *mut c_void,
    _index: AAX_CFieldIndex,
    _mode: AAX_IDma_EMode,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn comp_midi_node(
    this: *mut c_void,
    index: AAX_CFieldIndex,
    kind: AAX_EMIDINodeType,
    name: *const c_char,
    _mask: u32,
) -> AAX_Result {
    add_field(
        this,
        index,
        Field::MidiNode {
            kind,
            name: c_str(name),
        },
    )
}

unsafe extern "system" fn comp_process_native(
    this: *mut c_void,
    process: AAX_CProcessProc,
    properties: *mut IACFUnknown,
    _init: AAX_CInstanceInitProc,
    _background: AAX_CBackgroundProc,
    selector: *mut AAX_CSelector,
) -> AAX_Result {
    let mut component = component(this);
    component.process = process;
    component.properties = properties_of(properties);
    if !selector.is_null() {
        // SAFETY: the plug-in passes an out pointer valid for the call.
        unsafe { *selector = 1 };
    }
    AAX_SUCCESS
}

unsafe extern "system" fn comp_process_ti(
    _this: *mut c_void,
    _dll: *const c_char,
    _symbol: *const c_char,
    _properties: *mut IACFUnknown,
    _init: *const c_char,
    _background: *const c_char,
    _selector: *mut AAX_CSelector,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn comp_meters(
    this: *mut c_void,
    index: AAX_CFieldIndex,
    ids: *const AAX_CTypeID,
    count: u32,
) -> AAX_Result {
    // SAFETY: the plug-in passes `count` IDs, valid for the call.
    let ids = unsafe { std::slice::from_raw_parts(ids, count as usize) }.to_vec();
    add_field(this, index, Field::Meters { ids })
}

unsafe extern "system" fn comp_temporary(
    _this: *mut c_void,
    _index: AAX_CFieldIndex,
    _size: u32,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn comp_process_v3(
    _this: *mut c_void,
    _properties: *mut IACFUnknown,
    _ids: *mut AAX_CSelector,
    _count: i32,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

static COMPONENT_VTBL: AAX_IACFComponentDescriptor_V3Vtbl = AAX_IACFComponentDescriptor_V3Vtbl {
    AddAudioBufferLength: comp_buffer_length,
    AddAudioIn: comp_audio_in,
    AddAudioOut: comp_audio_out,
    AddAuxOutputStem: comp_aux_output,
    AddClock: comp_unsupported_field,
    AddDataInPort: comp_data_in,
    AddDmaInstance: comp_dma,
    AddMeters: comp_meters,
    AddMIDINode: comp_midi_node,
    AddPrivateData: comp_private,
    AddProcessProc: comp_process_v3,
    AddProcessProc_Native: comp_process_native,
    AddProcessProc_TI: comp_process_ti,
    AddRef: add_ref::<ComponentData>,
    AddReservedField: comp_reserved,
    AddSampleRate: comp_unsupported_field,
    AddSideChainIn: comp_sidechain,
    AddTemporaryData: comp_temporary,
    Clear: comp_clear,
    QueryInterface: query_interface::<ComponentData>,
    Release: release::<ComponentData>,
};

static COMPONENT_IIDS: [&acfIID; 3] = [
    &IID_IAAXComponentDescriptorV1,
    &IID_IAAXComponentDescriptorV2,
    &IID_IAAXComponentDescriptorV3,
];

// Effect descriptors.

#[derive(Debug, Clone)]
pub(crate) struct Meter {
    pub(crate) id: AAX_CTypeID,
    pub(crate) name: String,
    pub(crate) properties: Properties,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Effect {
    pub(crate) id: String,
    pub(crate) names: Vec<String>,
    pub(crate) categories: Vec<u32>,
    pub(crate) procs: Vec<(AAX_CProcPtrID, usize)>,
    pub(crate) resources: Vec<(AAX_EResourceType, String)>,
    pub(crate) meters: Vec<Meter>,
    pub(crate) components: Vec<Component>,
    pub(crate) properties: Properties,
}

impl Effect {
    pub(crate) fn proc(&self, id: AAX_CProcPtrID) -> Option<usize> {
        self.procs
            .iter()
            .find(|(kind, _)| *kind == id)
            .map(|(_, pointer)| *pointer)
    }
}

type EffectData = Mutex<Effect>;

fn effect(this: *mut c_void) -> parking_lot::MutexGuard<'static, Effect> {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<EffectData>::data(this) }.lock()
}

unsafe extern "system" fn effect_add_component(
    this: *mut c_void,
    component: *mut IACFUnknown,
) -> AAX_Result {
    if component.is_null() {
        return AAX_ERROR_NULL_COMPONENT;
    }
    // SAFETY: the plug-in passes back a component descriptor this host's factory made.
    let described = unsafe { Obj::<ComponentData>::data(component.cast()) }
        .lock()
        .clone();
    effect(this).components.push(described);
    AAX_SUCCESS
}

unsafe extern "system" fn effect_add_name(this: *mut c_void, name: *const c_char) -> AAX_Result {
    effect(this).names.push(c_str(name));
    AAX_SUCCESS
}

unsafe extern "system" fn effect_add_category(this: *mut c_void, category: u32) -> AAX_Result {
    effect(this).categories.push(category);
    AAX_SUCCESS
}

unsafe extern "system" fn effect_add_category_bypass(
    _this: *mut c_void,
    _category: u32,
    _id: AAX_CParamID,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn effect_add_proc(
    this: *mut c_void,
    pointer: *mut c_void,
    id: AAX_CProcPtrID,
) -> AAX_Result {
    effect(this).procs.push((id, pointer as usize));
    AAX_SUCCESS
}

unsafe extern "system" fn effect_set_properties(
    this: *mut c_void,
    properties: *mut IACFUnknown,
) -> AAX_Result {
    effect(this).properties = properties_of(properties);
    AAX_SUCCESS
}

unsafe extern "system" fn effect_add_resource(
    this: *mut c_void,
    kind: AAX_EResourceType,
    info: *const c_char,
) -> AAX_Result {
    effect(this).resources.push((kind, c_str(info)));
    AAX_SUCCESS
}

unsafe extern "system" fn effect_add_meter(
    this: *mut c_void,
    id: AAX_CTypeID,
    name: *const c_char,
    properties: *mut IACFUnknown,
) -> AAX_Result {
    effect(this).meters.push(Meter {
        id,
        name: c_str(name),
        properties: properties_of(properties),
    });
    AAX_SUCCESS
}

unsafe extern "system" fn effect_add_control_midi(
    _this: *mut c_void,
    _id: AAX_CTypeID,
    _kind: AAX_EMIDINodeType,
    _name: *const c_char,
    _mask: u32,
) -> AAX_Result {
    AAX_SUCCESS
}

static EFFECT_VTBL: AAX_IACFEffectDescriptor_V2Vtbl = AAX_IACFEffectDescriptor_V2Vtbl {
    AddCategory: effect_add_category,
    AddCategoryBypassParameter: effect_add_category_bypass,
    AddComponent: effect_add_component,
    AddControlMIDINode: effect_add_control_midi,
    AddMeterDescription: effect_add_meter,
    AddName: effect_add_name,
    AddProcPtr: effect_add_proc,
    AddRef: add_ref::<EffectData>,
    AddResourceInfo: effect_add_resource,
    QueryInterface: query_interface::<EffectData>,
    Release: release::<EffectData>,
    SetProperties: effect_set_properties,
};

static EFFECT_IIDS: [&acfIID; 2] = [&IID_IAAXEffectDescriptorV1, &IID_IAAXEffectDescriptorV2];

// The collection.

#[derive(Debug, Default, Clone)]
pub(crate) struct Collection {
    pub(crate) effects: Vec<Effect>,
    pub(crate) manufacturer: String,
    pub(crate) package_names: Vec<String>,
    pub(crate) package_version: u32,
}

pub(crate) type CollectionData = Mutex<Collection>;

fn collection(this: *mut c_void) -> parking_lot::MutexGuard<'static, Collection> {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<CollectionData>::data(this) }.lock()
}

unsafe extern "system" fn definition_define(
    _this: *mut c_void,
    _attribute: *const acfUID,
    _kind: *const acfUID,
    _data: *const c_void,
    _size: acfUInt32,
) -> ACFRESULT {
    ACF_OK
}

unsafe extern "system" fn definition_info(
    _this: *mut c_void,
    _attribute: *const acfUID,
    _kind: *mut acfUID,
    _size: *mut acfUInt32,
) -> ACFRESULT {
    ACF_E_NOTIMPL
}

unsafe extern "system" fn definition_copy(
    _this: *mut c_void,
    _attribute: *const acfUID,
    _kind: *const acfUID,
    _data: *mut c_void,
    _size: acfUInt32,
) -> ACFRESULT {
    ACF_E_NOTIMPL
}

unsafe extern "system" fn definition_initialize(
    _this: *mut c_void,
    _uid: *const acfUID,
    _major: acfUInt32,
    _minor: acfUInt32,
    _name: *const acfWChar,
    _vendor: *const acfUID,
    _vendor_name: *const acfWChar,
    _count: acfUInt32,
    _cache: acfBool,
) -> ACFRESULT {
    ACF_OK
}

unsafe extern "system" fn collection_add_effect(
    this: *mut c_void,
    id: *const c_char,
    descriptor: *mut IACFUnknown,
) -> AAX_Result {
    if descriptor.is_null() {
        return AAX_ERROR_NULL_OBJECT;
    }
    // SAFETY: the plug-in passes back an effect descriptor this host's factory made.
    let mut described = unsafe { Obj::<EffectData>::data(descriptor.cast()) }
        .lock()
        .clone();
    described.id = c_str(id);
    let mut collection = collection(this);
    if collection
        .effects
        .iter()
        .any(|effect| effect.id == described.id)
    {
        return AAX_ERROR_DUPLICATE_EFFECT_ID;
    }
    collection.effects.push(described);
    AAX_SUCCESS
}

unsafe extern "system" fn collection_manufacturer(
    this: *mut c_void,
    name: *const c_char,
) -> AAX_Result {
    collection(this).manufacturer = c_str(name);
    AAX_SUCCESS
}

unsafe extern "system" fn collection_package_name(
    this: *mut c_void,
    name: *const c_char,
) -> AAX_Result {
    collection(this).package_names.push(c_str(name));
    AAX_SUCCESS
}

unsafe extern "system" fn collection_version(this: *mut c_void, version: u32) -> AAX_Result {
    collection(this).package_version = version;
    AAX_SUCCESS
}

unsafe extern "system" fn collection_properties(
    _this: *mut c_void,
    _properties: *mut IACFUnknown,
) -> AAX_Result {
    AAX_SUCCESS
}

static COLLECTION_VTBL: AAX_IACFCollectionVtbl = AAX_IACFCollectionVtbl {
    AddEffect: collection_add_effect,
    AddPackageName: collection_package_name,
    AddRef: add_ref::<CollectionData>,
    CopyAttribute: definition_copy,
    DefineAttribute: definition_define,
    GetAttributeInfo: definition_info,
    InitializePlugin: definition_initialize,
    QueryInterface: query_interface::<CollectionData>,
    Release: release::<CollectionData>,
    SetManufacturerName: collection_manufacturer,
    SetPackageVersion: collection_version,
    SetProperties: collection_properties,
};

static COLLECTION_IIDS: [&acfIID; 3] = [
    &IID_IAAXCollectionV1,
    &IID_IACFPluginDefinition,
    &IID_IACFDefinition,
];

/// What the plug-in described, read from the definition it returned.
pub(crate) fn collection_of(definition: *mut c_void) -> Collection {
    // SAFETY: the definition a describe call returned is this host's collection object,
    // still referenced.
    unsafe { Obj::<CollectionData>::data(definition) }
        .lock()
        .clone()
}

// The component factory and the host's unknown.

unsafe extern "system" fn factory_create(
    this: *mut c_void,
    component: *const acfUID,
    _outer: *mut IACFUnknown,
    iid: *const acfIID,
    out: *mut *mut c_void,
) -> ACFRESULT {
    // SAFETY: the plug-in passes a valid ID for the call.
    let component = unsafe { &*component };
    let created = if same_iid(component, &AAXCompID_AAXCollection) {
        Obj::create(
            (&COLLECTION_VTBL as *const AAX_IACFCollectionVtbl).cast(),
            &COLLECTION_IIDS,
            CollectionData::default(),
        )
    } else if same_iid(component, &AAXCompID_AAXEffectDescriptor) {
        Obj::create(
            (&EFFECT_VTBL as *const AAX_IACFEffectDescriptor_V2Vtbl).cast(),
            &EFFECT_IIDS,
            EffectData::default(),
        )
    } else if same_iid(component, &AAXCompID_AAXComponentDescriptor) {
        Obj::create(
            (&COMPONENT_VTBL as *const AAX_IACFComponentDescriptor_V3Vtbl).cast(),
            &COMPONENT_IIDS,
            ComponentData::new(Component {
                // SAFETY: called through the factory's vtable, on the factory.
                aux_stems_accepted: unsafe { Obj::<HostConfig>::data(this) }.aux_stems_accepted,
                ..Component::default()
            }),
        )
    } else if same_iid(component, &AAXCompID_AAXPropertyMap) {
        new_property_map()
    } else {
        // SAFETY: the plug-in passes an out pointer valid for the call.
        unsafe { *out = std::ptr::null_mut() };
        return ACF_E_NOINTERFACE;
    };
    // Hand out the asked interface (one reference), dropping the creation's.
    // SAFETY: the host's side of the contract.
    let result = unsafe { query_interface_any(created, iid, out) };
    release_any(created);
    result
}

/// `QueryInterface` on any ACF object.
pub(crate) unsafe fn query_interface_any(
    this: *mut c_void,
    iid: *const acfIID,
    out: *mut *mut c_void,
) -> ACFRESULT {
    // SAFETY: the caller's guarantee: a live ACF object, whose vtable starts with
    // IACFUnknown's slots.
    unsafe { ((**this.cast::<*const IACFUnknownVtbl>()).QueryInterface)(this, iid, out) }
}

unsafe extern "system" fn factory_create_instance(
    _this: *mut c_void,
    _class: *const acfCLSID,
    _outer: *mut IACFUnknown,
    _iid: *const acfIID,
    out: *mut *mut c_void,
) -> ACFRESULT {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = std::ptr::null_mut() };
    ACF_E_NOTIMPL
}

unsafe extern "system" fn factory_class_factory(
    _this: *mut c_void,
    _class: *const acfCLSID,
    _iid: *const acfIID,
    out: *mut *mut c_void,
) -> ACFRESULT {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = std::ptr::null_mut() };
    ACF_E_NOTIMPL
}

unsafe extern "system" fn factory_find(
    _this: *mut c_void,
    _uid: *const acfUID,
    _iid: *const acfIID,
    out: *mut *mut IACFDefinition,
) -> ACFRESULT {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = std::ptr::null_mut() };
    ACF_E_NOTIMPL
}

unsafe extern "system" fn factory_enum(
    _this: *mut c_void,
    _kind: *const acfUID,
    out: *mut *mut IACFEnumDefinitions,
) -> ACFRESULT {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = std::ptr::null_mut() };
    ACF_E_NOTIMPL
}

static FACTORY_VTBL: IACFComponentFactoryVtbl = IACFComponentFactoryVtbl {
    AddRef: add_ref::<HostConfig>,
    CreateComponent: factory_create,
    CreateInstance: factory_create_instance,
    EnumDefinitions: factory_enum,
    FindDefinition: factory_find,
    GetClassFactory: factory_class_factory,
    QueryInterface: query_interface::<HostConfig>,
    Release: release::<HostConfig>,
};

static FACTORY_IIDS: [&acfIID; 1] = [&IID_IACFComponentFactory];

/// The host's unknown the entry points get: it is the component factory.
pub(crate) fn new_host(config: HostConfig) -> *mut c_void {
    Obj::create(
        (&FACTORY_VTBL as *const IACFComponentFactoryVtbl).cast(),
        &FACTORY_IIDS,
        config,
    )
}

// Strings.

/// A host string (AAX_IString) the plug-in fills or reads.
#[repr(C)]
pub(crate) struct HostString {
    vtbl: *const AAX_IStringVtbl,
    text: Vec<u8>,
}

impl HostString {
    pub(crate) fn new(text: &str) -> Box<Self> {
        let mut string = Box::new(Self {
            vtbl: &STRING_VTBL,
            text: Vec::new(),
        });
        string.set(text.as_bytes());
        string
    }

    fn set(&mut self, bytes: &[u8]) {
        self.text.clear();
        self.text.extend_from_slice(bytes);
        self.text.push(0);
    }

    pub(crate) fn as_raw(&mut self) -> *mut AAX_IString {
        (self as *mut Self).cast()
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.text[..self.text.len() - 1]).into_owned()
    }
}

unsafe extern "system" fn string_length(this: *mut c_void) -> u32 {
    // SAFETY: called through a `HostString`'s vtable, so `this` is that string.
    (unsafe { &*this.cast::<HostString>() }.text.len() - 1) as u32
}

unsafe extern "system" fn string_max(_this: *mut c_void) -> u32 {
    255
}

unsafe extern "system" fn string_get(this: *mut c_void) -> *const c_char {
    // SAFETY: called through a `HostString`'s vtable, so `this` is that string.
    unsafe { &*this.cast::<HostString>() }.text.as_ptr().cast()
}

unsafe extern "system" fn string_set(this: *mut c_void, text: *const c_char) {
    let bytes = c_str(text);
    // SAFETY: called through a `HostString`'s vtable, so `this` is that string, which
    // nothing else borrows during the call.
    unsafe { &mut *this.cast::<HostString>() }.set(bytes.as_bytes());
}

unsafe extern "system" fn string_assign(
    this: *mut c_void,
    other: *const AAX_IString,
) -> *mut AAX_IString {
    // SAFETY: the plug-in passes a live string object, which starts with its vtable pointer.
    let text = unsafe { ((*(*other).vtbl).Get)(other.cast_mut().cast()) };
    // SAFETY: the same `this` and text this slot was called with.
    unsafe { string_set(this, text) };
    this.cast()
}

unsafe extern "system" fn string_assign_c(
    this: *mut c_void,
    text: *const c_char,
) -> *mut AAX_IString {
    // SAFETY: the same `this` and text this slot was called with.
    unsafe { string_set(this, text) };
    this.cast()
}

#[cfg(not(target_env = "msvc"))]
unsafe extern "system" fn string_destroy(_this: *mut c_void) {}

#[cfg(target_env = "msvc")]
unsafe extern "system" fn string_destroy(
    this: *mut c_void,
    _flags: std::ffi::c_uint,
) -> *mut c_void {
    this
}

static STRING_VTBL: AAX_IStringVtbl = AAX_IStringVtbl {
    #[cfg(not(target_env = "msvc"))]
    destructor_complete: string_destroy,
    #[cfg(not(target_env = "msvc"))]
    destructor_deleting: string_destroy,
    #[cfg(target_env = "msvc")]
    destructor_scalar_deleting: string_destroy,
    Get: string_get,
    Length: string_length,
    MaxLength: string_max,
    operator_assign_0: string_assign,
    operator_assign_1: string_assign_c,
    Set: string_set,
};
