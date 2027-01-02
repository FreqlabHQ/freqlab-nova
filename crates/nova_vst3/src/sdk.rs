//! VST3 interfaces the `vst3` bindings lack or lay out wrongly, written from their SDK
//! headers in the bindings' own shape: the interface (a vtable pointer), its vtable, a
//! trait to implement and to call it by, and the COM glue.
//!
//! - `ITransportControl`: SDK 3.8.1 (`pluginterfaces/vst/ivsttransportcontrol.h`), newer
//!   than the bindings.
//! - `IMidiMapping2`, `IMidiLearn2`: SDK 3.8.1 (`ivstmidimapping2.h`, `ivstmidilearn.h`).
//!   The bindings (3.8.0) flatten `Midi2Controller`'s bit fields into four bytes; the SDK's
//!   struct is two, in 3.8.0 as in 3.8.1.
//! - `Presonus::IGainReductionInfo`: PreSonus's plug-in extensions (`ipslgainreduction.h`).

#![allow(
    non_snake_case,
    reason = "methods and fields keep the SDK's names, as the bindings do"
)]

use std::ffi::c_void;

use vst3::Steinberg::Vst::{BusDirections, CtrlNumber, ParamID};
use vst3::Steinberg::{FUnknown, FUnknownVtbl, int32, tresult, uint32};
use vst3::com_scrape_types::{
    Class, Construct, Guid, Header, Inherits, Interface, SmartPtr, Unknown, Wrapper,
};

/// An IID as the SDK's `DECLARE_CLASS_IID` writes it, in the byte order of the platform's
/// COM.
const fn iid(a: u32, b: u32, c: u32, d: u32) -> Guid {
    let tuid = vst3::uid(a, b, c, d);
    let mut guid = [0; 16];
    let mut at = 0;
    while at < 16 {
        guid[at] = tuid[at] as u8;
        at += 1;
    }
    guid
}

/// An interface: `plugin` ones the plugin implements, `host` ones it calls (and only tests
/// implement).
macro_rules! interface {
    (plugin $($interface:tt)*) => {
        interface!(@declare $($interface)*);
        interface!(@implement $($interface)*);
    };
    (host $($interface:tt)*) => {
        interface!(@declare $($interface)*);
        #[cfg(test)]
        interface!(@implement $($interface)*);
    };
    (
        @declare
        $(#[$doc:meta])*
        $name:ident, $vtbl:ident, $tr:ident = iid($a:literal, $b:literal, $c:literal, $d:literal) {
            $(fn $method:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*
        }
    ) => {
        $(#[$doc])*
        #[repr(C)]
        #[derive(Clone, Copy)]
        pub(crate) struct $name {
            vtbl: *const $vtbl,
        }

        // SAFETY: as for the bindings' interfaces: the pointer is the object's, whose methods
        // say which threads may call them.
        unsafe impl Send for $name {}
        // SAFETY: as above.
        unsafe impl Sync for $name {}

        #[repr(C)]
        #[derive(Clone, Copy)]
        pub(crate) struct $vtbl {
            base: FUnknownVtbl,
            $($method: unsafe extern "system" fn(this: *mut $name $(, $arg: $ty)*) -> $ret,)*
        }

        impl Unknown for $name {
            unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
                // SAFETY: every interface starts with FUnknown's vtable.
                unsafe { FUnknown::query_interface(this.cast(), iid) }
            }

            unsafe fn add_ref(this: *mut Self) -> usize {
                // SAFETY: as above.
                unsafe { FUnknown::add_ref(this.cast()) }
            }

            unsafe fn release(this: *mut Self) -> usize {
                // SAFETY: as above.
                unsafe { FUnknown::release(this.cast()) }
            }
        }

        // SAFETY: the vtable is the header's, after FUnknown's, for this IID.
        unsafe impl Interface for $name {
            type Vtbl = $vtbl;
            const IID: Guid = iid($a, $b, $c, $d);

            fn inherits(iid: &Guid) -> bool {
                iid == &Self::IID || FUnknown::inherits(iid)
            }
        }

        // SAFETY: the SDK derives it from FUnknown alone.
        unsafe impl Inherits<FUnknown> for $name {}

        pub(crate) trait $tr {
            $(unsafe fn $method(&self $(, $arg: $ty)*) -> $ret;)*
        }

        impl<P> $tr for P
        where
            P: SmartPtr,
            P::Target: Inherits<$name>,
        {
            $(
                unsafe fn $method(&self $(, $arg: $ty)*) -> $ret {
                    let this = self.ptr().cast::<$name>();
                    // SAFETY: a live interface pointer, the smart pointer's contract.
                    unsafe { ((*(*this).vtbl).$method)(this $(, $arg)*) }
                }
            )*
        }
    };
    (
        @implement
        $(#[$doc:meta])*
        $name:ident, $vtbl:ident, $tr:ident = iid($a:literal, $b:literal, $c:literal, $d:literal) {
            $(fn $method:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*
        }
    ) => {
        impl $name {
            const fn make_vtbl<C, W, const OFFSET: isize>() -> $vtbl
            where
                C: $tr + Class,
                W: Wrapper<C>,
            {
                $(
                    unsafe extern "system" fn $method<C, W, const OFFSET: isize>(
                        this: *mut $name $(, $arg: $ty)*
                    ) -> $ret
                    where
                        C: $tr + Class,
                        W: Wrapper<C>,
                    {
                        // SAFETY: `this` is this interface's object, `OFFSET` bytes into
                        // the header of a `C` that `W` wraps.
                        unsafe {
                            let header = this.cast::<u8>().offset(-OFFSET).cast::<Header<C>>();
                            (*W::data_from_header(header)).$method($($arg),*)
                        }
                    }
                )*
                $vtbl {
                    base: FUnknown::make_vtbl::<C, W, OFFSET>(),
                    $($method: $method::<C, W, OFFSET>,)*
                }
            }
        }

        // SAFETY: `OBJ` points at a vtable made for `C` at `OFFSET`.
        unsafe impl<C, W, const OFFSET: isize> Construct<C, W, OFFSET> for $name
        where
            C: $tr + Class,
            W: Wrapper<C>,
        {
            const OBJ: Self = Self {
                vtbl: &Self::make_vtbl::<C, W, OFFSET>(),
            };
        }
    };
}

interface! {
    plugin
    /// PreSonus `IGainReductionInfo`: the controller's gain reduction, which Studio One and
    /// Reaper show in their mixers. `[plug imp]`
    IGainReductionInfo, IGainReductionInfoVtbl, IGainReductionInfoTrait =
        iid(0x8e3c292c, 0x95924f9d, 0xb2590b1e, 0x100e4198)
    {
        fn getGainReductionValueInDb() -> f64;
    }
}

interface! {
    host
    /// `ITransportControl` (SDK 3.8.1): the plugin asks the host to move, start, stop or
    /// loop its transport. `[host imp]`, UI thread.
    ITransportControl, ITransportControlVtbl, ITransportControlTrait =
        iid(0xD752F52D, 0x004348A0, 0xB431B045, 0xF0DCA49C)
    {
        fn requestAction(action: int32, position: *mut TransportPosition) -> tresult;
        fn isActionSupported(action: int32) -> tresult;
    }
}

interface! {
    plugin
    /// `IMidiMapping2` (SDK 3.8.0): every controller assignment at once. A MIDI 2.0 host
    /// asks for it first and falls back to `IMidiMapping`. `[plug imp]`
    IMidiMapping2, IMidiMapping2Vtbl, IMidiMapping2Trait =
        iid(0x6DE14B88, 0x03F94F09, 0xA2552F0F, 0x9326593E)
    {
        fn getNumMidi2ControllerAssignments(direction: BusDirections) -> uint32;
        fn getMidi2ControllerAssignments(
            direction: BusDirections,
            list: *const Midi2ControllerParamIDAssignmentList
        ) -> tresult;
        fn getNumMidi1ControllerAssignments(direction: BusDirections) -> uint32;
        fn getMidi1ControllerAssignments(
            direction: BusDirections,
            list: *const Midi1ControllerParamIDAssignmentList
        ) -> tresult;
    }
}

interface! {
    plugin
    /// `IMidiLearn2` (SDK 3.8.0): a controller the user moved, MIDI 2.0 or 1.0. `[plug imp]`
    IMidiLearn2, IMidiLearn2Vtbl, IMidiLearn2Trait =
        iid(0xF07E498A, 0x78864327, 0x8B431CED, 0xA3C553FC)
    {
        fn onLiveMidi2ControllerInput(
            index: int32,
            channel: u8,
            midiCC: Midi2Controller
        ) -> tresult;
        fn onLiveMidi1ControllerInput(index: int32, channel: u8, midiCC: CtrlNumber) -> tresult;
    }
}

/// `ITransportControl::Action`.
pub(crate) mod transport_action {
    pub(crate) const LOCATE: i32 = 0;
    pub(crate) const PLAYBACK_START: i32 = 1;
    pub(crate) const PLAYBACK_STOP: i32 = 2;
    pub(crate) const RECORD_ON_PLAYBACK_START: i32 = 5;
    pub(crate) const RECORD_OFF: i32 = 7;
    pub(crate) const SET_CYCLE_START: i32 = 10;
    pub(crate) const SET_CYCLE_END: i32 = 11;
    pub(crate) const CYCLE_ON: i32 = 12;
    pub(crate) const CYCLE_OFF: i32 = 13;
}

/// `TransportPositionType::QuarterNotes`.
pub(crate) const POSITION_QUARTER_NOTES: int32 = 1;

/// `TransportPosition`: a position in samples or quarter notes.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct TransportPosition {
    pub(crate) kind: int32,
    pub(crate) value: TransportPositionValue,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union TransportPositionValue {
    pub(crate) samples: i64,
    pub(crate) quarter_notes: f64,
}

impl TransportPosition {
    pub(crate) fn quarter_notes(beats: f64) -> Self {
        Self {
            kind: POSITION_QUARTER_NOTES,
            value: TransportPositionValue {
                quarter_notes: beats,
            },
        }
    }
}

/// `Midi2Controller`: byte 1 holds the bank (bits 0-6) and whether the controller is a
/// registered one (bit 7), byte 2 the index (bits 0-6).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Midi2Controller {
    pub(crate) byte1: u8,
    pub(crate) byte2: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Midi2ControllerParamIDAssignment {
    pub(crate) pId: ParamID,
    pub(crate) busIndex: int32,
    pub(crate) channel: u8,
    pub(crate) controller: Midi2Controller,
}

#[repr(C)]
pub(crate) struct Midi2ControllerParamIDAssignmentList {
    pub(crate) count: uint32,
    pub(crate) map: *mut Midi2ControllerParamIDAssignment,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Midi1ControllerParamIDAssignment {
    pub(crate) pId: ParamID,
    pub(crate) busIndex: int32,
    pub(crate) channel: u8,
    pub(crate) controller: CtrlNumber,
}

#[repr(C)]
pub(crate) struct Midi1ControllerParamIDAssignmentList {
    pub(crate) count: uint32,
    pub(crate) map: *mut Midi1ControllerParamIDAssignment,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_are_the_sdk_headers() {
        assert_eq!(size_of::<Midi2Controller>(), 2);
        assert_eq!(size_of::<Midi2ControllerParamIDAssignment>(), 12);
        assert_eq!(size_of::<Midi1ControllerParamIDAssignment>(), 12);
        assert_eq!(size_of::<TransportPosition>(), 16);
        assert_eq!(std::mem::offset_of!(TransportPosition, value), 8);
    }

    #[test]
    fn iids_are_the_sdks_for_the_bindings_that_have_them() {
        use vst3::Steinberg::Vst::{IMidiLearn2_iid, IMidiMapping2_iid};
        assert_eq!(
            <IMidiMapping2 as Interface>::IID,
            IMidiMapping2_iid.map(|b| b as u8)
        );
        assert_eq!(
            <IMidiLearn2 as Interface>::IID,
            IMidiLearn2_iid.map(|b| b as u8)
        );
    }
}
