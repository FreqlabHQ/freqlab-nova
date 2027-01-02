//! The unit's `AUAudioUnitBus` arrays, made from the same buses the AU v2 build reports
//! (`nova_au_common::elements`): one per plugin audio port, the placeholder input an effect
//! without ports gets, their names and formats. A host changes a bus's format through
//! `setFormat:error:`, which asks [`Unit::should_change_format`] first; the widths allowed
//! are those the AU v2 build allows, and only canonical (non-interleaved Float32) formats.
//!
//! The buses and arrays are small subclasses: a bus answers `supportedChannelLayoutTags`
//! from its element, as the AU v2 build answers `SupportedChannelLayoutTags`, and an array
//! lets the host choose how many buses it has (`setBusCount:error:`) when the plugin's bus
//! sets differ in that, as the AU v2 build's `ElementCount`. A port rescan the plugin asks
//! for replaces the arrays' buses (`replaceBusses:`, which tells the host), or renames them.

use std::ffi::CString;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use nova_au_common::elements::{Buses, MAX_BUS_CHANNELS, float32_format};
use nova_au_common::guard;
use nova_au_common::layouts::Layout;
use nova_plugin_api::AudioPortsRescanFlags;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{ClassType, msg_send, sel};
use objc2_audio_toolbox::{AUAudioUnit, AUAudioUnitBus, AUAudioUnitBusArray, AUAudioUnitBusType};
use objc2_foundation::{NSArray, NSError, NSNumber, NSString};

use crate::sys::*;
use crate::unit::Unit;

/// `AVAudioPCMFormatFloat32`.
const PCM_FORMAT_FLOAT32: usize = 1;

/// The bus and bus array subclasses, registered once per process.
struct BusClasses {
    bus: &'static AnyClass,
    array: &'static AnyClass,
}

static CLASSES: OnceLock<BusClasses> = OnceLock::new();

/// Registers the bus and bus array subclasses under `prefix`, once per process.
pub(crate) fn register(prefix: &str) -> bool {
    if CLASSES.get().is_some() {
        return true;
    }
    let class = |name: String, superclass: &AnyClass, add: &dyn Fn(&mut ClassBuilder)| {
        let name = CString::new(name).ok()?;
        if let Some(existing) = AnyClass::get(&name) {
            return Some(existing);
        }
        let mut builder = ClassBuilder::new(&name, superclass)?;
        add(&mut builder);
        Some(builder.register())
    };
    let bus = class(
        format!("{prefix}_Bus"),
        AUAudioUnitBus::class(),
        &|builder| {
            // SAFETY: the function has the signature of the getter it implements.
            unsafe {
                builder.add_method(
                    sel!(supportedChannelLayoutTags),
                    supported_tags as unsafe extern "C-unwind" fn(_, _) -> _,
                );
            }
        },
    );
    let array = class(
        format!("{prefix}_BusArray"),
        AUAudioUnitBusArray::class(),
        &|builder| {
            // SAFETY: each function has the signature of the method it implements.
            unsafe {
                builder.add_method(
                    sel!(isCountChangeable),
                    count_changeable as unsafe extern "C-unwind" fn(_, _) -> _,
                );
                builder.add_method(
                    sel!(setBusCount:error:),
                    set_bus_count as unsafe extern "C-unwind" fn(_, _, _, _) -> _,
                );
            }
        },
    );
    let (Some(bus), Some(array)) = (bus, array) else {
        return false;
    };
    CLASSES.get_or_init(|| BusClasses { bus, array });
    true
}

/// The unit that owns a bus or a bus array (its `ownerAudioUnit`), and whether the object
/// is an input's.
///
/// # Safety
///
/// `object` must be a live `AUAudioUnitBus` or `AUAudioUnitBusArray`.
unsafe fn owner(object: &AnyObject) -> Option<(std::sync::Arc<Unit>, bool)> {
    // SAFETY: both classes answer these two getters (the caller's guarantee); the owner is
    // nil or the unit's live `AUAudioUnit`, one of ours.
    unsafe {
        let owner: *mut AnyObject = msg_send![object, ownerAudioUnit];
        let kind: AUAudioUnitBusType = msg_send![object, busType];
        let unit = crate::classes::unit_of(owner.as_ref()?)?;
        Some((unit, kind == AUAudioUnitBusType::Input))
    }
}

unsafe extern "C-unwind" fn supported_tags(this: *mut AnyObject, _sel: Sel) -> *mut AnyObject {
    guard(
        "auv3 supportedChannelLayoutTags",
        std::ptr::null_mut(),
        || {
            // SAFETY: the runtime calls with one of our buses.
            let bus = unsafe { &*this };
            // SAFETY: as above.
            let Some((unit, is_input)) = (unsafe { owner(bus) }) else {
                return std::ptr::null_mut();
            };
            // SAFETY: a bus's index in its array.
            let index: usize = unsafe { msg_send![bus, index] };
            let tags = unit.with_host(|host| host.buses.tags(is_input, index));
            if tags.is_empty() {
                return std::ptr::null_mut();
            }
            let numbers: Vec<Retained<NSNumber>> =
                tags.into_iter().map(NSNumber::new_u32).collect();
            Retained::autorelease_return(NSArray::from_retained_slice(&numbers)).cast()
        },
    )
}

unsafe extern "C-unwind" fn count_changeable(this: *mut AnyObject, _sel: Sel) -> Bool {
    guard("auv3 isCountChangeable", Bool::NO, || {
        // SAFETY: the runtime calls with one of our bus arrays.
        let Some((unit, is_input)) = (unsafe { owner(&*this) }) else {
            return Bool::NO;
        };
        Bool::new(Buses::bus_count_writable(&unit.engine.sources, is_input))
    })
}

unsafe extern "C-unwind" fn set_bus_count(
    this: *mut AnyObject,
    _sel: Sel,
    count: usize,
    error: *mut *mut NSError,
) -> Bool {
    let status = guard(
        "auv3 setBusCount",
        kAudioUnitErr_FailedInitialization,
        || {
            // SAFETY: the runtime calls with one of our bus arrays.
            let Some((unit, is_input)) = (unsafe { owner(&*this) }) else {
                return kAudioUnitErr_Uninitialized;
            };
            unit.set_bus_count(is_input, count)
        },
    );
    if status == NO_ERR {
        return Bool::YES;
    }
    if !error.is_null() {
        // SAFETY: the host's `NSError **`, filled with an autoreleased error.
        unsafe {
            let made = NSError::errorWithDomain_code_userInfo(
                objc2_foundation::NSOSStatusErrorDomain,
                status as isize,
                None,
            );
            *error = Retained::autorelease_ptr(made);
        }
    }
    Bool::NO
}

/// A standard (non-interleaved Float32) `AVAudioFormat`.
fn standard_format(rate: f64, channels: u32) -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"AVAudioFormat")?;
    // SAFETY: `-[AVAudioFormat initStandardFormatWithSampleRate:channels:]`; nil for a
    // width AVFAudio doesn't take.
    unsafe {
        let format: *mut AnyObject = msg_send![class, alloc];
        let format: *mut AnyObject =
            msg_send![format, initStandardFormatWithSampleRate: rate, channels: channels];
        Retained::from_raw(format)
    }
}

/// The buses of one scope, as the unit's elements describe them.
fn buses(unit: &Unit, is_input: bool) -> Option<Vec<Retained<AUAudioUnitBus>>> {
    let specs: Vec<(f64, u32, Option<String>)> = unit.with_host(|host| {
        host.buses
            .list(is_input)
            .iter()
            .map(|bus| {
                (
                    bus.format.mSampleRate,
                    bus.channels(),
                    bus.name.as_ref().map(ToString::to_string),
                )
            })
            .collect()
    });
    let class = CLASSES
        .get()
        .map_or(AUAudioUnitBus::class(), |classes| classes.bus);
    let mut buses: Vec<Retained<AUAudioUnitBus>> = Vec::with_capacity(specs.len());
    for (rate, channels, name) in specs {
        let format = standard_format(rate, channels)?;
        let mut error: *mut NSError = std::ptr::null_mut();
        // SAFETY: `-[AUAudioUnitBus initWithFormat:error:]` with a standard format, on an
        // instance of the bus class or our subclass of it.
        let bus: Option<Retained<AUAudioUnitBus>> = unsafe {
            let bus: *mut AUAudioUnitBus = msg_send![class, alloc];
            let bus: *mut AUAudioUnitBus =
                msg_send![bus, initWithFormat: &*format, error: &mut error];
            Retained::from_raw(bus)
        };
        let Some(bus) = bus else {
            log::warn!("auv3: a {channels}-channel bus was refused");
            return None;
        };
        // SAFETY: a new bus, before the host sees it.
        unsafe {
            if let Some(name) = name {
                bus.setName(Some(&NSString::from_str(&name)));
            }
            // The widths `shouldChangeToFormat:forBus:` decides on.
            bus.setMaximumChannelCount(MAX_BUS_CHANNELS);
        }
        buses.push(bus);
    }
    Some(buses)
}

/// One bus array of the unit's `object`.
fn bus_array(
    unit: &Unit,
    object: &AUAudioUnit,
    is_input: bool,
) -> Option<Retained<AUAudioUnitBusArray>> {
    let buses = buses(unit, is_input)?;
    let kind = if is_input {
        AUAudioUnitBusType::Input
    } else {
        AUAudioUnitBusType::Output
    };
    let class = CLASSES
        .get()
        .map_or(AUAudioUnitBusArray::class(), |classes| classes.array);
    // SAFETY: the designated initialiser of the bus array class (or our subclass of it),
    // with the unit's own buses.
    unsafe {
        let array: *mut AUAudioUnitBusArray = msg_send![class, alloc];
        let array: *mut AUAudioUnitBusArray = msg_send![
            array,
            initWithAudioUnit: object,
            busType: kind,
            busses: &*NSArray::from_retained_slice(&buses)
        ];
        Retained::from_raw(array)
    }
}

/// The unit's input and output bus arrays.
pub(crate) fn make(
    unit: &Unit,
    object: &AUAudioUnit,
) -> Option<(Retained<AUAudioUnitBusArray>, Retained<AUAudioUnitBusArray>)> {
    Some((
        bus_array(unit, object, true)?,
        bus_array(unit, object, false)?,
    ))
}

impl Unit {
    /// The host chose how many buses a scope has (`setBusCount:error:`): the plugin's bus
    /// set with that many ports, picked as the AU v2 build picks one for `ElementCount`.
    /// Only while render resources are free. `[host lock]`
    pub(crate) fn set_bus_count(&self, is_input: bool, count: usize) -> OSStatus {
        let _host = self.enter();
        if self.allocated.load(Ordering::Acquire) {
            return kAudioUnitErr_Initialized;
        }
        let sources = &self.engine.sources;
        let Ok(count) = u32::try_from(count) else {
            return kAudioUnitErr_FormatNotSupported;
        };
        if count == Buses::port_count(sources, is_input) {
            return NO_ERR;
        }
        let Some(sets) = sources.bus_sets.clone() else {
            return kAudioUnitErr_PropertyNotWritable;
        };
        let Some(chosen) = self.with_host(|host| host.buses.bus_set_for(sources, is_input, count))
        else {
            return kAudioUnitErr_FormatNotSupported;
        };
        // The plugin's own rescan from inside the selection is what is read next anyway.
        self.with_host(|host| host.scanning_ports = true);
        let selected = sets.select(chosen);
        self.with_host(|host| host.scanning_ports = false);
        self.rescan_buses();
        if !selected || Buses::port_count(sources, is_input) != count {
            return kAudioUnitErr_FormatNotSupported;
        }
        NO_ERR
    }

    /// Whether the unit can follow the plugin's port rescan of this kind now: names at
    /// any time, the rest while render resources are free.
    pub(crate) fn port_rescan_allowed(&self, flag: AudioPortsRescanFlags) -> bool {
        !flag.is_empty()
            && (flag == AudioPortsRescanFlags::NAMES || !self.allocated.load(Ordering::Acquire))
    }

    /// The plugin's port rescan: new buses while render resources are free, else new
    /// names only. `[host lock]`
    pub(crate) fn plugin_rescanned_ports(&self, flags: AudioPortsRescanFlags) {
        if flags.is_empty() || self.with_host(|host| host.scanning_ports) {
            return;
        }
        let _host = self.enter();
        if flags != AudioPortsRescanFlags::NAMES && !self.allocated.load(Ordering::Acquire) {
            self.rescan_buses();
            return;
        }
        if flags != AudioPortsRescanFlags::NAMES {
            log::info!("auv3: audio_ports.rescan ignored while allocated, apart from names");
        }
        if flags.contains(AudioPortsRescanFlags::NAMES) {
            self.rename_buses();
        }
    }

    /// Reads the plugin's ports again and gives the arrays the buses they make.
    /// `[host lock]`
    fn rescan_buses(&self) {
        self.with_host(|host| host.buses.scan(&self.engine.sources));
        let Some(arrays) = self.bus_arrays.get() else {
            return;
        };
        for (is_input, array) in [(true, &arrays.0), (false, &arrays.1)] {
            let Some(buses) = buses(self, is_input) else {
                continue;
            };
            // SAFETY: `-[AUAudioUnitBusArray replaceBusses:]` on the unit's own array with
            // buses made for it; the base class tells the host.
            unsafe {
                let _: () = msg_send![
                    &**array,
                    replaceBusses: &*NSArray::from_retained_slice(&buses)
                ];
            }
        }
    }

    /// Gives the buses the names the plugin's ports have now. `[host lock]`
    fn rename_buses(&self) {
        let Some(ports) = self.engine.caps.audio_ports.clone() else {
            return;
        };
        let arrays = self.bus_arrays.get();
        for is_input in [true, false] {
            let count = self.with_host(|host| host.buses.list(is_input).len());
            for index in 0..count {
                let Some(info) = ports.audio_port_info(index as u32, is_input) else {
                    continue;
                };
                self.with_host(|host| {
                    host.buses.list_mut(is_input)[index].name =
                        Some(nova_au_common::cf::cf_string(&info.name));
                });
                let array = arrays.map(|pair| if is_input { &pair.0 } else { &pair.1 });
                if let Some(array) = array {
                    // SAFETY: the unit's own array, asked for a bus below its count, and
                    // that bus's name setter.
                    unsafe {
                        if index < array.count() {
                            array
                                .objectAtIndexedSubscript(index)
                                .setName(Some(&NSString::from_str(&info.name)));
                        }
                    }
                }
            }
        }
    }

    /// `shouldChangeToFormat:forBus:`: a canonical format of a width the plugin takes on
    /// that bus, while render resources are free. The bus's element takes it (and its
    /// channel layout, which fixes the channel order) for the next allocation.
    pub(crate) fn should_change_format(&self, format: &AnyObject, bus: &AUAudioUnitBus) -> bool {
        if self.allocated.load(Ordering::Acquire) {
            return false;
        }
        // SAFETY: an `AVAudioFormat` and the bus the host passes for the call.
        let (common, interleaved, channels, rate, layout_tag, index, kind) = unsafe {
            let common: usize = msg_send![format, commonFormat];
            let interleaved: Bool = msg_send![format, isInterleaved];
            let channels: u32 = msg_send![format, channelCount];
            let rate: f64 = msg_send![format, sampleRate];
            let layout: *mut AnyObject = msg_send![format, channelLayout];
            let tag: Option<u32> = layout.as_ref().map(|layout| msg_send![layout, layoutTag]);
            (
                common,
                interleaved.as_bool(),
                channels,
                rate,
                tag,
                bus.index(),
                bus.busType(),
            )
        };
        if common != PCM_FORMAT_FLOAT32 || interleaved || rate.is_nan() || rate <= 0.0 {
            return false;
        }
        let is_input = kind == AUAudioUnitBusType::Input;
        let _host = self.enter();
        self.with_host(|host| {
            if !host.buses.valid_channels(is_input, index, channels, false) {
                return false;
            }
            let Some(element) = host.buses.list_mut(is_input).get_mut(index) else {
                return false;
            };
            element.set_format(float32_format(rate, channels));
            element.layout = layout_tag
                .filter(|&tag| tag != 0 && nova_au_common::layouts::tag_channels(tag) == channels)
                .map(Layout::of_tag);
            true
        })
    }

    /// `channelCapabilities`: the main-bus widths, as pairs of input and output; `None` when
    /// the plugin names none (a MIDI processor's placeholder bus), as the AU v2 build
    /// answers `SupportedNumChannels` with no property.
    pub(crate) fn channel_capabilities(&self) -> Option<Retained<NSArray<NSNumber>>> {
        let pairs: Vec<Retained<NSNumber>> = self.with_host(|host| {
            host.buses
                .channel_info()
                .iter()
                .flat_map(|info| {
                    [
                        NSNumber::new_i16(info.inChannels),
                        NSNumber::new_i16(info.outChannels),
                    ]
                })
                .collect()
        });
        (!pairs.is_empty()).then(|| NSArray::from_retained_slice(&pairs))
    }
}
