//! The two messages the processor and the controller exchange through `IConnectionPoint`
//! to share one instance: "here is mine" (a token for the process-wide registry, never a
//! pointer) and "which is yours?".
//!
//! Messages go through the host's `IMessage` when it makes one (some hosts put a proxy
//! between the two objects and pass only host messages), else through our own.

use std::ffi::{CStr, CString, c_char, c_void};

use crate::guard;
use parking_lot::Mutex;
use vst3::Steinberg::Vst::{
    IAttributeList, IAttributeList_::AttrID, IAttributeListTrait, IConnectionPoint,
    IConnectionPointTrait, IHostApplication, IHostApplicationTrait, IMessage, IMessageTrait, TChar,
};
use vst3::Steinberg::{
    FIDString, int64, kInvalidArgument, kResultFalse, kResultOk, tresult, uint32,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper, Interface};

const INSTANCE: &CStr = c"NovaVst3Instance";
const WHICH_INSTANCE: &CStr = c"NovaVst3WhichInstance";
const TOKEN: &CStr = c"token";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Message {
    /// The sender's instance, by its registry token.
    Instance(u64),
    /// The sender has no instance yet and asks for the other side's.
    WhichInstance,
}

/// Sends `message` to `peer`. `[main-thread]`
pub(crate) fn send(
    peer: &ComPtr<IConnectionPoint>,
    host: Option<&ComPtr<IHostApplication>>,
    message: Message,
) {
    let Some(object) = host.and_then(host_message).or_else(own_message) else {
        return;
    };
    let (id, token) = match message {
        Message::Instance(token) => (INSTANCE, Some(token)),
        Message::WhichInstance => (WHICH_INSTANCE, None),
    };
    // SAFETY: a live message; the ID and attribute names are static strings.
    unsafe {
        object.setMessageID(id.as_ptr());
        if let Some(token) = token
            && let Some(attributes) = ComRef::from_raw(object.getAttributes())
        {
            attributes.setInt(TOKEN.as_ptr(), token as int64);
        }
        peer.notify(object.as_ptr());
    }
}

/// Reads a message the other side sent, `None` for anything else.
///
/// # Safety
///
/// `message` must be null or a live `IMessage` for the call.
pub(crate) unsafe fn read(message: *mut IMessage) -> Option<Message> {
    // SAFETY: guaranteed by the caller.
    let message = unsafe { ComRef::from_raw(message) }?;
    // SAFETY: as above; the ID is a NUL-terminated string or null.
    let id = unsafe { crate::text::read_c(message.getMessageID()) }?;
    if id.as_bytes() == WHICH_INSTANCE.to_bytes() {
        return Some(Message::WhichInstance);
    }
    if id.as_bytes() != INSTANCE.to_bytes() {
        return None;
    }
    // SAFETY: as above.
    let attributes = unsafe { ComRef::from_raw(message.getAttributes()) }?;
    let mut token: int64 = 0;
    // SAFETY: as above.
    (unsafe { attributes.getInt(TOKEN.as_ptr(), &mut token) } == kResultOk)
        .then_some(Message::Instance(token as u64))
}

fn host_message(host: &ComPtr<IHostApplication>) -> Option<ComPtr<IMessage>> {
    let iid = IMessage::IID.map(|byte| byte as c_char);
    let mut object: *mut c_void = std::ptr::null_mut();
    // SAFETY: the host creates an object for the IID and hands over its reference.
    unsafe {
        if host.createInstance(
            iid.as_ptr().cast_mut().cast(),
            iid.as_ptr().cast_mut().cast(),
            &mut object,
        ) != kResultOk
        {
            return None;
        }
        ComPtr::from_raw(object.cast::<IMessage>())
    }
}

fn own_message() -> Option<ComPtr<IMessage>> {
    ComWrapper::new(OwnMessage {
        id: Mutex::new(CString::default()),
        attributes: ComWrapper::new(Attributes::default()),
    })
    .to_com_ptr::<IMessage>()
}

struct OwnMessage {
    id: Mutex<CString>,
    attributes: ComWrapper<Attributes>,
}

impl Class for OwnMessage {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for OwnMessage {
    unsafe fn getMessageID(&self) -> FIDString {
        guard("vst3 IMessage::getMessageID", std::ptr::null(), || {
            // The string lives as long as the message, and only `setMessageID` replaces it.
            self.id.lock().as_ptr()
        })
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        guard("vst3 IMessage::setMessageID", (), || {
            // SAFETY: the caller's NUL-terminated ID, or null.
            let id = unsafe { crate::text::read_c(id) }.unwrap_or_default();
            *self.id.lock() = CString::new(id).unwrap_or_default();
        })
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        guard("vst3 IMessage::getAttributes", std::ptr::null_mut(), || {
            // The SDK's messages hand out the list without a reference: the caller borrows it.
            self.attributes
                .as_com_ref::<IAttributeList>()
                .map_or(std::ptr::null_mut(), |list| list.as_ptr())
        })
    }
}

/// An attribute list that holds integers only: our messages carry nothing else.
#[derive(Default)]
struct Attributes {
    ints: Mutex<Vec<(CString, int64)>>,
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: AttrID, value: int64) -> tresult {
        guard("vst3 IAttributeList::setInt", kResultFalse, || {
            // SAFETY: the caller's NUL-terminated ID, or null.
            let Some(id) = (unsafe { crate::text::read_c(id) }) else {
                return kInvalidArgument;
            };
            let mut ints = self.ints.lock();
            ints.retain(|(name, _)| name.to_bytes() != id.as_bytes());
            ints.push((CString::new(id).unwrap_or_default(), value));
            kResultOk
        })
    }

    unsafe fn getInt(&self, id: AttrID, value: *mut int64) -> tresult {
        guard("vst3 IAttributeList::getInt", kResultFalse, || {
            // SAFETY: as above.
            let Some(id) = (unsafe { crate::text::read_c(id) }) else {
                return kInvalidArgument;
            };
            let ints = self.ints.lock();
            let Some((_, found)) = ints
                .iter()
                .find(|(name, _)| name.to_bytes() == id.as_bytes())
            else {
                return kResultFalse;
            };
            if value.is_null() {
                return kInvalidArgument;
            }
            // SAFETY: the caller's out-parameter.
            unsafe { *value = *found };
            kResultOk
        })
    }

    unsafe fn setFloat(&self, _id: AttrID, _value: f64) -> tresult {
        guard("vst3 IAttributeList::setFloat", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn getFloat(&self, _id: AttrID, _value: *mut f64) -> tresult {
        guard("vst3 IAttributeList::getFloat", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn setString(&self, _id: AttrID, _string: *const TChar) -> tresult {
        guard("vst3 IAttributeList::setString", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn getString(&self, _id: AttrID, _string: *mut TChar, _size: uint32) -> tresult {
        guard("vst3 IAttributeList::getString", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn setBinary(&self, _id: AttrID, _data: *const c_void, _size: uint32) -> tresult {
        guard("vst3 IAttributeList::setBinary", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn getBinary(
        &self,
        _id: AttrID,
        _data: *mut *const c_void,
        _size: *mut uint32,
    ) -> tresult {
        guard("vst3 IAttributeList::getBinary", kResultFalse, || {
            kResultFalse
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_messages_carry_the_token() {
        let message = own_message().expect("a message");
        // SAFETY: a live message of ours.
        unsafe {
            message.setMessageID(INSTANCE.as_ptr());
            let attributes = ComRef::from_raw(message.getAttributes()).expect("attributes");
            attributes.setInt(TOKEN.as_ptr(), 42);
            assert_eq!(read(message.as_ptr()), Some(Message::Instance(42)));
            message.setMessageID(WHICH_INSTANCE.as_ptr());
            assert_eq!(read(message.as_ptr()), Some(Message::WhichInstance));
            message.setMessageID(c"Other".as_ptr());
            assert_eq!(read(message.as_ptr()), None);
        }
    }
}
