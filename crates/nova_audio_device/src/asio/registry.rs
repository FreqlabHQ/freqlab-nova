//! Installed ASIO drivers, as their installers register them: a key per driver under
//! `HKEY_LOCAL_MACHINE\SOFTWARE\ASIO`, holding the driver's COM class ID (`CLSID`) and a
//! `Description`. A 64-bit process reads the 64-bit view, which lists the 64-bit drivers.

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows_sys::core::GUID;

/// One registered driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Registered {
    /// The CLSID as registered (`{...}`): Nova's device ID for it.
    pub(super) id: String,
    pub(super) clsid: Guid,
    /// The description, or the key's name when there is none.
    pub(super) name: String,
}

/// A CLSID, comparable (windows-sys's GUID isn't).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Guid(pub(super) u128);

impl Guid {
    pub(super) fn to_sys(self) -> GUID {
        GUID::from_u128(self.0)
    }
}

/// Every registered driver whose CLSID parses; none when there is no ASIO key.
pub(super) fn drivers() -> Vec<Registered> {
    let Some(root) = Key::open(HKEY_LOCAL_MACHINE, "SOFTWARE\\ASIO") else {
        return Vec::new();
    };
    let mut drivers = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        // SAFETY: an open key, a buffer of `length` UTF-16 units, no class or time.
        let status = unsafe {
            RegEnumKeyExW(
                root.0,
                index,
                name.as_mut_ptr(),
                &mut length,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            break;
        }
        let key_name = String::from_utf16_lossy(&name[..length as usize]);
        let Some(clsid_text) = root.string(&key_name, "CLSID") else {
            log::warn!("the ASIO driver {key_name} has no CLSID");
            continue;
        };
        let Some(clsid) = parse_clsid(&clsid_text) else {
            log::warn!("the ASIO driver {key_name} has a malformed CLSID {clsid_text:?}");
            continue;
        };
        let name = root
            .string(&key_name, "Description")
            .filter(|description| !description.trim().is_empty())
            .unwrap_or(key_name);
        drivers.push(Registered {
            id: format_clsid(clsid),
            clsid,
            name,
        });
    }
    drivers
}

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` (braces optional, any case).
pub(super) fn parse_clsid(text: &str) -> Option<Guid> {
    let text = text.trim();
    let text = text
        .strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .unwrap_or(text);
    let groups: Vec<&str> = text.split('-').collect();
    let lengths = [8, 4, 4, 4, 12];
    if groups.len() != lengths.len()
        || groups.iter().zip(lengths).any(|(group, length)| {
            group.len() != length || !group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return None;
    }
    u128::from_str_radix(&groups.concat(), 16).ok().map(Guid)
}

/// The registry's form, upper case with braces.
pub(super) fn format_clsid(clsid: Guid) -> String {
    let hex = format!("{:032X}", clsid.0);
    format!(
        "{{{}-{}-{}-{}-{}}}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// An open registry key, closed on drop.
struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str) -> Option<Key> {
        let path = wide(path);
        let mut key = std::ptr::null_mut();
        // SAFETY: a predefined parent key, a null-terminated path and an out key.
        let status = unsafe { RegOpenKeyExW(parent, path.as_ptr(), 0, KEY_READ, &mut key) };
        (status == ERROR_SUCCESS).then_some(Key(key))
    }

    /// The string value `value` of the subkey `subkey`.
    fn string(&self, subkey: &str, value: &str) -> Option<String> {
        let (subkey, value) = (wide(subkey), wide(value));
        let mut text = [0u16; 256];
        let mut bytes = std::mem::size_of_val(&text) as u32;
        // SAFETY: an open key, null-terminated names, and a buffer of `bytes` bytes;
        // RegGetValueW null-terminates what it writes.
        let status = unsafe {
            RegGetValueW(
                self.0,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                text.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let units = (bytes as usize / 2).min(text.len());
        let end = text[..units]
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units);
        Some(String::from_utf16_lossy(&text[..end]))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: a key this value opened, closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clsids_parse_with_or_without_braces_and_print_as_registered() {
        let clsid = parse_clsid("{232685C6-6548-49D8-846D-4141A3EF7560}").unwrap();
        assert_eq!(clsid, Guid(0x232685C6_6548_49D8_846D_4141A3EF7560));
        assert_eq!(
            parse_clsid(" 232685c6-6548-49d8-846d-4141a3ef7560 "),
            Some(clsid)
        );
        assert_eq!(
            format_clsid(clsid),
            "{232685C6-6548-49D8-846D-4141A3EF7560}"
        );
        let sys = clsid.to_sys();
        assert_eq!(sys.data1, 0x232685C6);
        assert_eq!(sys.data4, [0x84, 0x6D, 0x41, 0x41, 0xA3, 0xEF, 0x75, 0x60]);
    }

    #[test]
    fn malformed_clsids_are_refused() {
        for text in [
            "",
            "{}",
            "{232685C6-6548-49D8-846D}",
            "{232685C6-6548-49D8-846D-4141A3EF756}",
            "{232685C6-6548-49D8-846D-4141A3EF756G}",
            "{232685C665-48-49D8-846D-4141A3EF7560}",
        ] {
            assert_eq!(parse_clsid(text), None, "{text:?}");
        }
    }
}
