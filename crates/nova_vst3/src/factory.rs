//! The plugin factory (`IPluginFactory3`): the classes a bundle offers and their info.
//!
//! Per plugin: the processor ("Audio Module Class", the class ID the clap-wrapper builds
//! registered) and its controller ("Component Controller Class"); then, when a plugin
//! replaces others, the bundle's compatibility class (`IPluginCompatibility`), named and
//! filled as clap-wrapper did.

use std::ffi::c_void;

use parking_lot::Mutex;
use vst3::Steinberg::Vst::IHostApplication;
use vst3::Steinberg::{
    FIDString, FUnknown, IBStream, IPluginCompatibility, IPluginCompatibilityTrait,
    IPluginFactory2Trait, IPluginFactory3, IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo,
    PClassInfo2, PClassInfoW, PFactoryInfo, TUID, int32, kInvalidArgument, kResultFalse, kResultOk,
    kResultTrue, tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use crate::class_id::{class_id_string, class_tuid};
use crate::entry::Vst3Entry;
use crate::guard;
use crate::instance::Instance;
use crate::stream::write_stream;
use crate::text::{copy_c, copy_utf16};

const AUDIO_EFFECT_CLASS: &str = "Audio Module Class";
const CONTROLLER_CLASS: &str = "Component Controller Class";
const COMPATIBILITY_CLASS: &str = "Plugin Compatibility Class";
/// The SDK version clap-wrapper's builds reported (`kVstVersionString`).
const SDK_VERSION: &str = "VST 3.8.0";
/// `PClassInfo::kManyInstances`.
const MANY_INSTANCES: int32 = 0x7FFF_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClassKind {
    Processor,
    Controller,
    Compatibility,
}

pub(crate) struct ClassEntry {
    pub(crate) kind: ClassKind,
    pub(crate) plugin_index: usize,
    pub(crate) cid: TUID,
    name: String,
    category: &'static str,
    sub_categories: String,
    vendor: String,
    version: String,
}

pub(crate) struct Classes {
    pub(crate) classes: Vec<ClassEntry>,
    vendor: String,
    url: String,
    email: String,
    compatibility_json: Option<String>,
}

impl Classes {
    pub(crate) fn new(entry: &'static Vst3Entry) -> Self {
        let count = entry
            .plugin_factory()
            .map_or(0, |factory| factory.plugin_count()) as usize;
        let descriptors: Vec<_> = (0..count)
            .filter_map(|index| entry.descriptor(index))
            .collect();
        let mut classes = Vec::new();
        for (index, descriptor) in descriptors.iter().enumerate() {
            let Some(vst3) = descriptor.vst3 else {
                continue;
            };
            let vendor = if descriptor.vendor.is_empty() {
                "Unspecified Vendor"
            } else {
                descriptor.vendor
            };
            classes.push(ClassEntry {
                kind: ClassKind::Processor,
                plugin_index: index,
                cid: class_tuid(vst3.component_id),
                name: descriptor.name.to_string(),
                category: AUDIO_EFFECT_CLASS,
                sub_categories: vst3.subcategories.to_string(),
                vendor: vendor.to_string(),
                version: descriptor.version.to_string(),
            });
            classes.push(ClassEntry {
                kind: ClassKind::Controller,
                plugin_index: index,
                cid: class_tuid(vst3.controller_id),
                name: descriptor.name.to_string(),
                category: CONTROLLER_CLASS,
                sub_categories: String::new(),
                vendor: vendor.to_string(),
                version: descriptor.version.to_string(),
            });
        }
        let first = descriptors.first();
        let vendor = first
            .map(|descriptor| descriptor.vendor)
            .filter(|vendor| !vendor.is_empty())
            .unwrap_or("Unspecified Vendor")
            .to_string();
        let compatibility_json = compatibility_json(&descriptors);
        if compatibility_json.is_some()
            && let Some(vst3) = first.and_then(|descriptor| descriptor.vst3)
        {
            classes.push(ClassEntry {
                kind: ClassKind::Compatibility,
                plugin_index: 0,
                cid: class_tuid(vst3.compatibility_id),
                name: "Compatibility".into(),
                category: COMPATIBILITY_CLASS,
                sub_categories: String::new(),
                vendor: vendor.clone(),
                version: String::new(),
            });
        }
        Self {
            classes,
            url: first.map_or("", |descriptor| descriptor.url).to_string(),
            email: first
                .map_or("", |descriptor| {
                    email_from_support_url(descriptor.support_url)
                })
                .to_string(),
            vendor,
            compatibility_json,
        }
    }

    fn find(&self, cid: &TUID) -> Option<&ClassEntry> {
        self.classes.iter().find(|class| &class.cid == cid)
    }
}

/// The support address when the plugin's support URL is a `mailto:` one.
fn email_from_support_url(support_url: &str) -> &str {
    support_url
        .strip_prefix("mailto:")
        .map(|address| address.split('?').next().unwrap_or(""))
        .filter(|address| address.contains('@'))
        .unwrap_or("")
}

/// `[ { "New": "<class>", "Old": [ "<class>", ... ] } ]` for the plugins that replace
/// others, as the wrapper builds served it; `None` when none do.
pub(crate) fn compatibility_json(
    descriptors: &[nova_plugin_api::PluginDescriptor],
) -> Option<String> {
    let entries: Vec<String> = descriptors
        .iter()
        .filter_map(|descriptor| descriptor.vst3)
        .filter(|vst3| !vst3.replaces.is_empty())
        .map(|vst3| {
            let old: Vec<String> = vst3.replaces.iter().map(|id| format!("\"{id}\"")).collect();
            format!(
                "{{ \"New\": \"{}\", \"Old\": [ {} ] }}",
                class_id_string(vst3.component_id),
                old.join(", ")
            )
        })
        .collect();
    (!entries.is_empty()).then(|| format!("[ {} ]", entries.join(", ")))
}

pub(crate) struct Factory {
    entry: &'static Vst3Entry,
    host: Mutex<Option<ComPtr<FUnknown>>>,
}

impl Class for Factory {
    type Interfaces = (IPluginFactory3,);
}

impl Factory {
    pub(crate) fn new(entry: &'static Vst3Entry) -> Self {
        Self {
            entry,
            host: Mutex::new(None),
        }
    }

    fn class(&self, index: int32) -> Option<&'static ClassEntry> {
        self.entry
            .classes()
            .classes
            .get(usize::try_from(index).ok()?)
    }
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        guard("vst3 IPluginFactory::getFactoryInfo", kResultFalse, || {
            // SAFETY: the host's out-parameter.
            let Some(info) = (unsafe { info.as_mut() }) else {
                return kInvalidArgument;
            };
            let classes = self.entry.classes();
            copy_c(&classes.vendor, &mut info.vendor);
            copy_c(&classes.url, &mut info.url);
            copy_c(&classes.email, &mut info.email);
            info.flags = vst3::Steinberg::PFactoryInfo_::FactoryFlags_::kUnicode as int32;
            kResultOk
        })
    }

    unsafe fn countClasses(&self) -> int32 {
        guard("vst3 IPluginFactory::countClasses", 0, || {
            self.entry.classes().classes.len() as int32
        })
    }

    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        guard("vst3 IPluginFactory::getClassInfo", kResultFalse, || {
            // SAFETY: the host's out-parameter for the call, or null.
            let (Some(class), Some(info)) = (self.class(index), unsafe { info.as_mut() }) else {
                return kInvalidArgument;
            };
            info.cid = class.cid;
            info.cardinality = MANY_INSTANCES;
            copy_c(class.category, &mut info.category);
            copy_c(&class.name, &mut info.name);
            kResultOk
        })
    }

    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        object: *mut *mut c_void,
    ) -> tresult {
        guard("vst3 IPluginFactory::createInstance", kResultFalse, || {
            if cid.is_null() || iid.is_null() || object.is_null() {
                return kInvalidArgument;
            }
            // SAFETY: the host's out-parameter; cleared first in case nothing is made.
            unsafe { *object = std::ptr::null_mut() };
            // SAFETY: a class ID is 16 bytes.
            let cid = unsafe { &*(cid as *const TUID) };
            let Some(class) = self.entry.classes().find(cid) else {
                return kInvalidArgument;
            };
            let created: Option<ComPtr<FUnknown>> = match class.kind {
                ClassKind::Processor => ComWrapper::new(crate::processor::Processor::new(
                    self.entry,
                    class.plugin_index,
                ))
                .to_com_ptr::<FUnknown>(),
                ClassKind::Controller => {
                    // A host that creates the controller before any processor of this
                    // plugin: the controller's own instance says which interfaces it needs.
                    let (shape, instance) = match self.entry.shape(class.plugin_index) {
                        Some(shape) => (Some(shape), None),
                        None => {
                            let host = self
                                .host
                                .lock()
                                .as_ref()
                                .and_then(|host| host.cast::<IHostApplication>());
                            let instance = Instance::create(self.entry, class.plugin_index, host);
                            (instance.as_ref().map(|instance| instance.shape), instance)
                        }
                    };
                    shape.and_then(|shape| {
                        crate::controller::create(self.entry, class.plugin_index, shape, instance)
                    })
                }
                ClassKind::Compatibility => ComWrapper::new(Compatibility {
                    json: self
                        .entry
                        .classes()
                        .compatibility_json
                        .clone()
                        .unwrap_or_default(),
                })
                .to_com_ptr::<FUnknown>(),
            };
            let Some(created) = created else {
                return kResultFalse;
            };
            // SAFETY: our own object; the query adds the reference the host takes.
            unsafe {
                let unknown = created.as_ptr();
                ((*(*unknown).vtbl).queryInterface)(unknown, iid as *const TUID, object)
            }
        })
    }
}

impl IPluginFactory2Trait for Factory {
    unsafe fn getClassInfo2(&self, index: int32, info: *mut PClassInfo2) -> tresult {
        guard("vst3 IPluginFactory2::getClassInfo2", kResultFalse, || {
            // SAFETY: the host's out-parameter for the call, or null.
            let (Some(class), Some(info)) = (self.class(index), unsafe { info.as_mut() }) else {
                return kInvalidArgument;
            };
            info.cid = class.cid;
            info.cardinality = MANY_INSTANCES;
            copy_c(class.category, &mut info.category);
            copy_c(&class.name, &mut info.name);
            info.classFlags = 0;
            copy_c(&class.sub_categories, &mut info.subCategories);
            copy_c(&class.vendor, &mut info.vendor);
            copy_c(&class.version, &mut info.version);
            copy_c(SDK_VERSION, &mut info.sdkVersion);
            kResultOk
        })
    }
}

impl IPluginFactory3Trait for Factory {
    unsafe fn getClassInfoUnicode(&self, index: int32, info: *mut PClassInfoW) -> tresult {
        guard(
            "vst3 IPluginFactory3::getClassInfoUnicode",
            kResultFalse,
            || {
                // SAFETY: the host's out-parameter for the call, or null.
                let (Some(class), Some(info)) = (self.class(index), unsafe { info.as_mut() })
                else {
                    return kInvalidArgument;
                };
                info.cid = class.cid;
                info.cardinality = MANY_INSTANCES;
                copy_c(class.category, &mut info.category);
                copy_utf16(&class.name, &mut info.name);
                info.classFlags = 0;
                copy_c(&class.sub_categories, &mut info.subCategories);
                copy_utf16(&class.vendor, &mut info.vendor);
                copy_utf16(&class.version, &mut info.version);
                copy_utf16(SDK_VERSION, &mut info.sdkVersion);
                kResultOk
            },
        )
    }

    unsafe fn setHostContext(&self, context: *mut FUnknown) -> tresult {
        guard("vst3 IPluginFactory3::setHostContext", kResultFalse, || {
            // SAFETY: the host's context, or null.
            *self.host.lock() =
                unsafe { ComRef::from_raw(context) }.map(|context| context.to_com_ptr());
            kResultOk
        })
    }
}

struct Compatibility {
    json: String,
}

impl Class for Compatibility {
    type Interfaces = (IPluginCompatibility,);
}

impl IPluginCompatibilityTrait for Compatibility {
    unsafe fn getCompatibilityJSON(&self, stream: *mut IBStream) -> tresult {
        guard(
            "vst3 IPluginCompatibility::getCompatibilityJSON",
            kResultFalse,
            || {
                // SAFETY: the host's stream for the call.
                if unsafe { write_stream(stream, self.json.as_bytes()) } {
                    kResultTrue
                } else {
                    kResultFalse
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::{PluginDescriptor, Vst3Descriptor};

    fn descriptor(replaces: &'static [&'static str]) -> PluginDescriptor {
        PluginDescriptor {
            id: "com.example.p",
            name: "P",
            vendor: "Example",
            url: "",
            manual_url: "",
            support_url: "mailto:help@example.com?subject=P",
            version: "1.0.0",
            description: "",
            features: &[],
            auv2: None,
            vst3: Some(Vst3Descriptor {
                subcategories: "Fx",
                component_id: [
                    0x36, 0xbf, 0x05, 0xc9, 0x4a, 0x23, 0xd0, 0x54, 0x94, 0xf6, 0x70, 0xd7, 0x3f,
                    0x16, 0xa0, 0x8e,
                ],
                controller_id: [0; 16],
                compatibility_id: [0; 16],
                replaces,
            }),
            aax: None,
        }
    }

    #[test]
    fn the_compatibility_json_names_classes_as_the_wrapper_builds_did() {
        assert_eq!(compatibility_json(&[descriptor(&[])]), None);
        assert_eq!(
            compatibility_json(&[descriptor(&["00000000111122223333444444444444"])]).as_deref(),
            Some(
                r#"[ { "New": "C905BF36234A54D094F670D73F16A08E", "Old": [ "00000000111122223333444444444444" ] } ]"#
            )
        );
        assert_eq!(
            email_from_support_url("mailto:help@example.com?subject=P"),
            "help@example.com"
        );
        assert_eq!(email_from_support_url("https://example.com"), "");
    }
}
