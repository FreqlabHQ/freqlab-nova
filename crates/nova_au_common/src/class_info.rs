//! The unit's state dictionary: AU v2's `ClassInfo` (sessions and `.aupreset` files) and
//! AUv3's `fullState`, which are the same.
//!
//! The layout is the clap-wrapper builds': `version` 0, `type`, `subtype` and `manufacturer`
//! as SInt32, the core's state bytes as `data`, and the present preset's name as `name`.
//! Sessions and presets saved with any Nova AU build load in the others.

use objc2_core_foundation::{
    CFData, CFDictionary, CFMutableDictionary, CFNumber, CFRetained, CFString, CFType,
};

use crate::cf::cf_string;
use crate::sys::AudioComponentDescription;

const VERSION_KEY: &str = "version";
const TYPE_KEY: &str = "type";
const SUBTYPE_KEY: &str = "subtype";
const MANUFACTURER_KEY: &str = "manufacturer";
const DATA_KEY: &str = "data";
const NAME_KEY: &str = "name";

/// The present preset's name when no preset is chosen, or a state names none.
pub const UNTITLED: &str = "Untitled";

/// What a state dictionary holds for the plugin.
#[derive(Debug)]
pub struct ClassInfo {
    /// The core's state bytes.
    pub bytes: Vec<u8>,
    /// The present preset's name, when the dictionary has one.
    pub name: Option<CFRetained<CFString>>,
}

/// Why a state dictionary was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    /// The state object is not a `CFDictionary`.
    NotADictionary,
    /// It names another unit's subtype or manufacturer.
    OtherUnit,
    /// It has no `data`.
    NoData,
}

/// The dictionary for `bytes`, saved by the unit `description` names.
pub fn write(
    description: &AudioComponentDescription,
    bytes: &[u8],
    name: &CFString,
) -> CFRetained<CFMutableDictionary<CFString, CFType>> {
    let dictionary = CFMutableDictionary::<CFString, CFType>::empty();
    let number = |key: &str, value: u32| {
        dictionary.set(&cf_string(key), &CFNumber::new_i32(value as i32));
    };
    number(VERSION_KEY, 0);
    number(TYPE_KEY, description.componentType);
    number(SUBTYPE_KEY, description.componentSubType);
    number(MANUFACTURER_KEY, description.componentManufacturer);
    dictionary.set(&cf_string(DATA_KEY), &CFData::from_bytes(bytes));
    dictionary.set(&cf_string(NAME_KEY), name);
    dictionary
}

/// Reads a dictionary for the unit `description` names. One of another unit is refused; one
/// without the codes is taken.
///
/// # Errors
///
/// - [`ReadError::NotADictionary`] when `object` is not a dictionary.
/// - [`ReadError::OtherUnit`] when its `subtype` or `manufacturer` differs from `description`'s.
/// - [`ReadError::NoData`] when it has no `data` bytes.
pub fn read(
    object: &CFType,
    description: &AudioComponentDescription,
) -> Result<ClassInfo, ReadError> {
    let Some(dictionary) = object.downcast_ref::<CFDictionary>() else {
        return Err(ReadError::NotADictionary);
    };
    // SAFETY: a CFDictionary of CF keys and values, read with CF types.
    let dictionary: &CFDictionary<CFString, CFType> = unsafe { dictionary.cast_unchecked() };
    let value = |key: &str| dictionary.get(&cf_string(key));
    for (key, expected) in [
        (SUBTYPE_KEY, description.componentSubType),
        (MANUFACTURER_KEY, description.componentManufacturer),
    ] {
        if let Some(number) = value(key).and_then(|value| value.downcast::<CFNumber>().ok())
            && number.as_i32().is_some_and(|code| code as u32 != expected)
        {
            return Err(ReadError::OtherUnit);
        }
    }
    let data = value(DATA_KEY)
        .and_then(|value| value.downcast::<CFData>().ok())
        .ok_or(ReadError::NoData)?;
    Ok(ClassInfo {
        bytes: data.to_vec(),
        name: value(NAME_KEY).and_then(|value| value.downcast::<CFString>().ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description(subtype: &[u8; 4]) -> AudioComponentDescription {
        AudioComponentDescription {
            componentType: u32::from_be_bytes(*b"aufx"),
            componentSubType: u32::from_be_bytes(*subtype),
            componentManufacturer: u32::from_be_bytes(*b"Frql"),
            componentFlags: 0,
            componentFlagsMask: 0,
        }
    }

    #[test]
    fn a_written_dictionary_reads_back_for_its_unit_only() {
        let gain = description(b"NvGn");
        let written = write(&gain, b"{\"gain\":0.5}", &cf_string("Loud"));
        let read_back = read(&written, &gain).unwrap();
        assert_eq!(read_back.bytes, b"{\"gain\":0.5}");
        assert_eq!(read_back.name.unwrap().to_string(), "Loud");
        assert_eq!(
            read(&written, &description(b"NvSy")).err(),
            Some(ReadError::OtherUnit)
        );
    }

    #[test]
    fn a_dictionary_without_data_or_one_that_isnt_is_refused() {
        let gain = description(b"NvGn");
        let empty = CFMutableDictionary::<CFString, CFType>::empty();
        assert_eq!(read(&empty, &gain).err(), Some(ReadError::NoData));
        assert_eq!(
            read(&cf_string("state"), &gain).err(),
            Some(ReadError::NotADictionary)
        );
    }
}
