//! The unit's `AUAudioUnitBus` arrays, made from the same buses the AU v2 build reports
//! (`nova_au_common::elements`): one per plugin audio port, the placeholder input an effect
//! without ports gets, their names and formats. A host changes a bus's format through
//! `setFormat:error:`, which asks [`Unit::should_change_format`] first; the widths allowed
//! are those the AU v2 build allows, and only canonical (non-interleaved Float32) formats.

use std::sync::atomic::Ordering;

use nova_au_common::elements::{MAX_BUS_CHANNELS, float32_format};
use nova_au_common::layouts::Layout;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{AnyThread, ClassType, msg_send};
use objc2_audio_toolbox::{AUAudioUnit, AUAudioUnitBus, AUAudioUnitBusArray, AUAudioUnitBusType};
use objc2_foundation::{NSArray, NSError, NSNumber, NSString};

use crate::unit::Unit;

/// `AVAudioPCMFormatFloat32`.
const PCM_FORMAT_FLOAT32: usize = 1;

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

/// One bus array of the unit's `object`.
fn bus_array(
    unit: &Unit,
    object: &AUAudioUnit,
    is_input: bool,
) -> Option<Retained<AUAudioUnitBusArray>> {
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
    let mut buses: Vec<Retained<AUAudioUnitBus>> = Vec::with_capacity(specs.len());
    for (rate, channels, name) in specs {
        let format = standard_format(rate, channels)?;
        let mut error: *mut NSError = std::ptr::null_mut();
        // SAFETY: `-[AUAudioUnitBus initWithFormat:error:]` with a standard format.
        let bus: Option<Retained<AUAudioUnitBus>> = unsafe {
            let bus: *mut AUAudioUnitBus = msg_send![AUAudioUnitBus::class(), alloc];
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
    let kind = if is_input {
        AUAudioUnitBusType::Input
    } else {
        AUAudioUnitBusType::Output
    };
    // SAFETY: the unit's own buses.
    Some(unsafe {
        AUAudioUnitBusArray::initWithAudioUnit_busType_busses(
            AUAudioUnitBusArray::alloc(),
            object,
            kind,
            &NSArray::from_retained_slice(&buses),
        )
    })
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
