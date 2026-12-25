//! VST3 class IDs derived from plugin IDs, exactly as clap-wrapper derives them, so the
//! native VST3 build registers the classes its wrapper builds did.
//!
//! clap-wrapper names a class it invents with a name-based UUID (version 5, SHA-1, in the
//! DNS namespace: `Crypto::create_sha1_guid_from_name`) of `<plugin id><suffix>`. The
//! compatibility class uses `-compatibility`; the native build's controller class, which
//! the wrapper never had, uses [`CONTROLLER_SUFFIX`].

use crate::{Result, invalid};

/// The suffix of the plugin ID that names the native VST3 controller class.
pub const CONTROLLER_SUFFIX: &str = "-vst3-controller";

/// The suffix clap-wrapper gives the first plugin's ID to name the bundle's
/// `IPluginCompatibility` class.
pub const COMPATIBILITY_SUFFIX: &str = "-compatibility";

/// The DNS namespace UUID (RFC 4122 appendix C), in network byte order.
const DNS_NAMESPACE: [u8; 16] = [
    0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
];

/// The version 5 UUID of `name` in the DNS namespace, in network (string) byte order.
pub fn name_uuid(name: &str) -> [u8; 16] {
    let mut input = Vec::with_capacity(DNS_NAMESPACE.len() + name.len());
    input.extend_from_slice(&DNS_NAMESPACE);
    input.extend_from_slice(name.as_bytes());
    let hash = sha1(&input);
    let mut uuid = [0_u8; 16];
    uuid.copy_from_slice(&hash[..16]);
    uuid[6] = (uuid[6] & 0x0f) | 0x50;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    uuid
}

/// The UUID of a class derived from `plugin_id`: [`CONTROLLER_SUFFIX`] names the native
/// build's controller, [`COMPATIBILITY_SUFFIX`] the compatibility class.
pub fn derived_uuid(plugin_id: &str, suffix: &str) -> [u8; 16] {
    name_uuid(&format!("{plugin_id}{suffix}"))
}

/// A UUID in the byte order Nova's descriptors carry VST3 class IDs in
/// (`Vst3Descriptor::component_id`): the first three fields byte-swapped, which is the
/// order clap-wrapper hands the SDK on Windows. Applying it twice restores the input.
pub fn tuid_order(mut uuid: [u8; 16]) -> [u8; 16] {
    uuid.swap(0, 3);
    uuid.swap(1, 2);
    uuid.swap(4, 5);
    uuid.swap(6, 7);
    uuid
}

/// 32 uppercase hex digits, as the VST3 validator and moduleinfo.json print a class ID,
/// from a UUID in network byte order.
pub fn class_id_string(uuid: [u8; 16]) -> String {
    uuid.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// A VST3 class ID as hosts and the VST3 validator print it: 32 uppercase hex digits,
/// from a UUID or hex string (dashes, braces and spaces ignored).
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) when what is left after dropping dashes, braces
/// and spaces isn't exactly 32 hex digits.
pub fn vst3_class_id(value: &str) -> Result<String> {
    let hex: String = value
        .chars()
        .filter(|c| !matches!(c, '-' | '{' | '}' | ' '))
        .flat_map(char::to_uppercase)
        .collect();
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(
            "VST3 class ID",
            format_args!("{value:?} isn't 32 hex digits"),
        ));
    }
    Ok(hex)
}

/// A plugin.toml `vst3_component` UUID as the 16 bytes of the class ID, in
/// [`tuid_order`]. It is read as [`vst3_class_id`] reads it.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) when [`vst3_class_id`] refuses `value`.
pub fn vst3_component_id_bytes(value: &str) -> Result<[u8; 16]> {
    let hex = vst3_class_id(value)
        .map_err(|_| invalid("vst3_component", format_args!("{value:?} must be a UUID")))?;
    let mut bytes = [0_u8; 16];
    for (byte, digits) in bytes.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
        let nibble = |digit: u8| (digit as char).to_digit(16).unwrap_or(0) as u8;
        *byte = nibble(digits[0]) << 4 | nibble(digits[1]);
    }
    Ok(tuid_order(bytes))
}

/// SHA-1 (FIPS 180-4). Only for deriving the IDs above, never for security.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let mut message = data.to_vec();
    let bit_length = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_be_bytes());
    for chunk in message.chunks_exact(64) {
        let mut words = [0_u32; 80];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (value, add) in state.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut digest = [0_u8; 20];
    for (bytes, value) in digest.chunks_exact_mut(4).zip(state) {
        bytes.copy_from_slice(&value.to_be_bytes());
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_the_standard_vectors() {
        let hex = |digest: [u8; 20]| -> String {
            digest.iter().map(|byte| format!("{byte:02x}")).collect()
        };
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn name_uuids_are_rfc_4122_version_5() {
        // Python: uuid.uuid5(uuid.NAMESPACE_DNS, "python.org")
        assert_eq!(
            class_id_string(name_uuid("python.org")),
            "886313E13B8A53729B900C9AEE199E5D"
        );
    }

    #[test]
    fn tuid_order_swaps_the_first_three_fields_and_back() {
        let uuid = name_uuid("com.freqlab.nova.gain-compatibility");
        assert_ne!(tuid_order(uuid), uuid);
        assert_eq!(tuid_order(tuid_order(uuid)), uuid);
        assert_eq!(&tuid_order(uuid)[8..], &uuid[8..]);
    }

    #[test]
    fn component_ids_are_carried_in_tuid_order() {
        let bytes = [
            0x36, 0xbf, 0x05, 0xc9, 0x4a, 0x23, 0xd0, 0x54, 0x94, 0xf6, 0x70, 0xd7, 0x3f, 0x16,
            0xa0, 0x8e,
        ];
        assert_eq!(
            vst3_component_id_bytes("c905bf36-234a-54d0-94f6-70d73f16a08e").unwrap(),
            bytes
        );
        // Spelled any way a class ID is.
        assert_eq!(
            vst3_component_id_bytes("{C905BF36234A54D094F670D73F16A08E}").unwrap(),
            bytes
        );
        assert!(vst3_component_id_bytes("c905bf36-234a-54d0-94f6").is_err());
    }
}
