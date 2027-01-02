//! The controller's COM class: one object layout with every interface the controller
//! implements, and a `queryInterface` that answers the optional ones only for plugins they
//! answer for, because hosts treat their presence as a promise. Each combination of
//! optional interfaces is its own class (`OPTIONAL`, a [`ControllerShape`]'s bits), since
//! COM interface lists are static here.

use std::ops::Deref;
use std::sync::Arc;

use vst3::Steinberg::FUnknown;
use vst3::Steinberg::Vst::ChannelContext::IInfoListener;
use vst3::Steinberg::Vst::{
    IAutomationState, IConnectionPoint, IEditController, IEditController2,
    IEditControllerHostEditing, IKeyswitchController, IMidiLearn, IMidiMapping,
    INoteExpressionController, INoteExpressionPhysicalUIMapping, IParameterFunctionName,
    IRemapParamID, IUnitInfo, IXmlRepresentationController,
};
use vst3::com_scrape_types::{
    Class, Construct, Guid, Interface, InterfaceList, MakeHeader, Wrapper,
};
use vst3::{ComPtr, ComWrapper};

use super::Controller;
use crate::entry::Vst3Entry;
use crate::instance::Instance;
use crate::sdk::{IGainReductionInfo, IMidiLearn2, IMidiMapping2};

/// Which optional controller interfaces an instance answers. Static per plugin (it comes
/// from plugin.toml), so the factory caches it to pick the controller's class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ControllerShape {
    /// `IMidiMapping` and `IMidiMapping2`: a note input that takes MIDI.
    pub(crate) midi_mapping: bool,
    /// `IParameterFunctionName`: some parameter has a role.
    pub(crate) function_names: bool,
    /// `IRemapParamID`: some parameter has old VST3 IDs.
    pub(crate) remap: bool,
    /// PreSonus `IGainReductionInfo`: the plugin meters its gain reduction in dB.
    pub(crate) gain_reduction: bool,
}

impl ControllerShape {
    pub(crate) const MIDI_MAPPING: u8 = 1;
    pub(crate) const FUNCTION_NAMES: u8 = 2;
    pub(crate) const REMAP: u8 = 4;
    pub(crate) const GAIN_REDUCTION: u8 = 8;
    #[cfg(test)]
    pub(crate) const ALL: u8 = 15;

    pub(crate) const fn bits(self) -> u8 {
        (self.midi_mapping as u8 * Self::MIDI_MAPPING)
            | (self.function_names as u8 * Self::FUNCTION_NAMES)
            | (self.remap as u8 * Self::REMAP)
            | (self.gain_reduction as u8 * Self::GAIN_REDUCTION)
    }

    #[cfg(test)]
    pub(crate) const fn from_bits(bits: u8) -> Self {
        Self {
            midi_mapping: bits & Self::MIDI_MAPPING != 0,
            function_names: bits & Self::FUNCTION_NAMES != 0,
            remap: bits & Self::REMAP != 0,
            gain_reduction: bits & Self::GAIN_REDUCTION != 0,
        }
    }
}

/// The controller as the class for the optional interfaces in `OPTIONAL`.
pub(crate) struct ControllerObject<const OPTIONAL: u8>(Controller);

impl<const OPTIONAL: u8> Deref for ControllerObject<OPTIONAL> {
    type Target = Controller;

    fn deref(&self) -> &Controller {
        &self.0
    }
}

impl<const OPTIONAL: u8> Class for ControllerObject<OPTIONAL> {
    type Interfaces = ControllerInterfaces<OPTIONAL>;
}

/// Each interface's slot in the object's header, one pointer each, and the
/// [`ControllerShape`] bit it needs (0: always).
macro_rules! interfaces {
    ($($interface:ident $index:literal $bit:expr;)*) => {
        #[repr(C)]
        pub(crate) struct ControllerHeader($($interface),*);

        /// Every interface of the controller, answered as `OPTIONAL` says.
        pub(crate) struct ControllerInterfaces<const OPTIONAL: u8>;

        const _: () = {
            let indices = [$($index),*];
            let mut at = 0;
            while at < indices.len() {
                assert!(indices[at] == at as isize, "slots are numbered in order");
                at += 1;
            }
        };

        // SAFETY: `query` answers the offset of the header's field for an interface that
        // inherits `iid`; the header is `repr(C)` with one pointer-sized field per slot.
        unsafe impl<const OPTIONAL: u8> InterfaceList for ControllerInterfaces<OPTIONAL> {
            type Header = ControllerHeader;

            fn query(iid: &Guid) -> Option<isize> {
                $(
                    if ($bit == 0 || OPTIONAL & $bit != 0) && $interface::inherits(iid) {
                        return Some($index * size_of::<*mut ()>() as isize);
                    }
                )*
                None
            }
        }

        // SAFETY: each field is its interface's object, made for the field's offset.
        unsafe impl<C, W, const OPTIONAL: u8> MakeHeader<C, W> for ControllerInterfaces<OPTIONAL>
        where
            C: Class,
            W: Wrapper<C>,
            $($interface: Construct<C, W, { $index * size_of::<*mut ()>() as isize }>,)*
        {
            const HEADER: ControllerHeader = ControllerHeader($(
                <$interface as Construct<C, W, { $index * size_of::<*mut ()>() as isize }>>::OBJ
            ),*);
        }
    };
}

interfaces! {
    IEditController 0 0;
    IEditController2 1 0;
    IMidiLearn 2 0;
    IMidiLearn2 3 0;
    INoteExpressionController 4 0;
    INoteExpressionPhysicalUIMapping 5 0;
    IKeyswitchController 6 0;
    IUnitInfo 7 0;
    IInfoListener 8 0;
    IAutomationState 9 0;
    IConnectionPoint 10 0;
    IXmlRepresentationController 11 0;
    IEditControllerHostEditing 12 0;
    IMidiMapping 13 ControllerShape::MIDI_MAPPING;
    IMidiMapping2 14 ControllerShape::MIDI_MAPPING;
    IParameterFunctionName 15 ControllerShape::FUNCTION_NAMES;
    IRemapParamID 16 ControllerShape::REMAP;
    IGainReductionInfo 17 ControllerShape::GAIN_REDUCTION;
}

fn wrap<const OPTIONAL: u8>(controller: Controller) -> Option<ComPtr<FUnknown>> {
    ComWrapper::new(ControllerObject::<OPTIONAL>(controller)).to_com_ptr::<FUnknown>()
}

/// A new controller object of the class for `shape`, as `FUnknown`.
pub(crate) fn create(
    entry: &'static Vst3Entry,
    plugin_index: usize,
    shape: ControllerShape,
    instance: Option<Arc<Instance>>,
) -> Option<ComPtr<FUnknown>> {
    let controller = Controller::new(entry, plugin_index, instance);
    macro_rules! classes {
        ($($bits:literal)*) => {
            match shape.bits() {
                $($bits => wrap::<$bits>(controller),)*
                _ => None,
            }
        };
    }
    classes!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)
}

#[cfg(test)]
impl ControllerObject<0> {
    /// A controller with no optional interfaces, as a test drives it.
    pub(crate) fn for_test(entry: &'static Vst3Entry, plugin_index: usize) -> Self {
        Self(Controller::new(entry, plugin_index, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_has_a_class() {
        assert_eq!(ControllerShape::ALL, 15);
        let (plugin, _) = nova_format_runtime::testing::FaultEntry::leak();
        let entry: &'static Vst3Entry = Box::leak(Box::new(Vst3Entry::new(plugin)));
        for bits in 0..=ControllerShape::ALL {
            let shape = ControllerShape::from_bits(bits);
            assert!(create(entry, 0, shape, None).is_some(), "{shape:?}");
        }
    }
}
