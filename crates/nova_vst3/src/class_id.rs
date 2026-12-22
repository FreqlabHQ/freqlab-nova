//! Class IDs, from Nova's descriptor order to the SDK's.

use std::ffi::c_char;

use vst3::Steinberg::TUID;

/// A class ID as the SDK takes it, from Nova's descriptor order (the UUID's first three
/// fields byte-swapped). clap-wrapper swaps them back on macOS and Linux
/// (`makeCIDComCompatible`), where the SDK keeps UUIDs in string order, and leaves them on
/// Windows, where TUIDs are COM GUIDs.
pub(crate) fn class_tuid(descriptor_order: [u8; 16]) -> TUID {
    let mut bytes = descriptor_order;
    if !cfg!(windows) {
        bytes.swap(0, 3);
        bytes.swap(1, 2);
        bytes.swap(4, 5);
        bytes.swap(6, 7);
    }
    bytes.map(|byte| byte as c_char)
}

/// 32 uppercase hex digits, as the validator prints a class ID, from Nova's descriptor
/// order.
pub(crate) fn class_id_string(descriptor_order: [u8; 16]) -> String {
    let mut bytes = descriptor_order;
    bytes.swap(0, 3);
    bytes.swap(1, 2);
    bytes.swap(4, 5);
    bytes.swap(6, 7);
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tuid_bytes(tuid: &TUID) -> [u8; 16] {
        tuid.map(|byte| byte as u8)
    }

    #[test]
    fn class_ids_are_in_string_order_except_on_windows() {
        let descriptor = [
            0x36, 0xbf, 0x05, 0xc9, 0x4a, 0x23, 0xd0, 0x54, 0x94, 0xf6, 0x70, 0xd7, 0x3f, 0x16,
            0xa0, 0x8e,
        ];
        assert_eq!(
            class_id_string(descriptor),
            "C905BF36234A54D094F670D73F16A08E"
        );
        let tuid = tuid_bytes(&class_tuid(descriptor));
        if cfg!(windows) {
            assert_eq!(tuid, descriptor);
        } else {
            assert_eq!(tuid[..4], [0xc9, 0x05, 0xbf, 0x36]);
        }
    }
}
