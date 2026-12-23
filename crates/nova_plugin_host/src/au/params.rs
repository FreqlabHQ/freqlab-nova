//! Parameters: the unit's parameter list (AU flags mapped to CLAP's), values and text.

use super::*;

impl AuInstance {
    /// The unit's parameters (global scope), with AU flags mapped to CLAP's.
    pub fn params(&self) -> Vec<ParamInfo> {
        let unit = self.raw();
        let mut size = 0;
        let mut writable = 0;
        // SAFETY: valid out-pointers.
        if unsafe {
            AudioUnitGetPropertyInfo(
                unit,
                kAudioUnitProperty_ParameterList,
                kAudioUnitScope_Global,
                0,
                &mut size,
                &mut writable,
            )
        } != 0
        {
            return Vec::new();
        }
        let mut ids = vec![0_u32; size as usize / size_of::<u32>()];
        // SAFETY: a live unit; `ids` holds the `size` bytes the property reported, and the call
        // writes at most the `size` passed back.
        if unsafe {
            AudioUnitGetProperty(
                unit,
                kAudioUnitProperty_ParameterList,
                kAudioUnitScope_Global,
                0,
                ids.as_mut_ptr() as *mut c_void,
                &mut size,
            )
        } != 0
        {
            return Vec::new();
        }
        ids.truncate(size as usize / size_of::<u32>());
        let mut clumps: Vec<(u32, String)> = Vec::new();
        ids.into_iter()
            .filter_map(|id| {
                let mut raw = std::mem::MaybeUninit::<AudioUnitParameterInfo>::zeroed();
                let mut size = size_of::<AudioUnitParameterInfo>() as u32;
                // SAFETY: storage for the struct.
                let ok = unsafe {
                    AudioUnitGetProperty(
                        unit,
                        kAudioUnitProperty_ParameterInfo,
                        kAudioUnitScope_Global,
                        id,
                        raw.as_mut_ptr() as *mut c_void,
                        &mut size,
                    )
                } == 0;
                if !ok {
                    return None;
                }
                // SAFETY: filled by the unit.
                let raw = unsafe { raw.assume_init() };
                let mut info = param_info(id, &raw);
                if raw.flags & kAudioUnitParameterFlag_HasClump != 0
                    && raw.clumpID != kAudioUnitClumpID_System
                {
                    info.module = match clumps.iter().find(|(clump, _)| *clump == raw.clumpID) {
                        Some((_, name)) => name.clone(),
                        None => {
                            let name = self.clump_name(raw.clumpID);
                            clumps.push((raw.clumpID, name.clone()));
                            name
                        }
                    };
                }
                Some(info)
            })
            .collect()
    }

    /// A parameter clump's name (`kAudioUnitProperty_ParameterClumpName`), or its number
    /// when the unit has no name for it.
    fn clump_name(&self, clump: u32) -> String {
        let mut request = AudioUnitParameterNameInfo {
            inID: clump,
            inDesiredLength: 256,
            outName: ptr::null(),
        };
        let mut size = size_of::<AudioUnitParameterNameInfo>() as u32;
        // SAFETY: storage for the struct; the unit returns an owned string.
        let ok = unsafe {
            AudioUnitGetProperty(
                self.raw(),
                kAudioUnitProperty_ParameterClumpName,
                kAudioUnitScope_Global,
                0,
                &mut request as *mut _ as *mut c_void,
                &mut size,
            )
        } == 0;
        if !ok || request.outName.is_null() {
            return clump.to_string();
        }
        // SAFETY: the unit's string (checked non-null), the host's to release.
        unsafe {
            let name = cf_string(request.outName);
            CFRelease(request.outName);
            name
        }
    }

    /// The names of an indexed parameter's values (`kAudioUnitProperty_ParameterValueStrings`),
    /// index 0 first.
    pub fn param_value_strings(&self, id: u32) -> Vec<String> {
        let Some(array) = get::<CFArrayRef>(
            self.raw(),
            kAudioUnitProperty_ParameterValueStrings,
            kAudioUnitScope_Global,
            id,
        ) else {
            return Vec::new();
        };
        if array.is_null() {
            return Vec::new();
        }
        // SAFETY: an owned array of strings (released below).
        let names = unsafe {
            (0..CFArrayGetCount(array))
                .map(|index| cf_string(CFArrayGetValueAtIndex(array, index)))
                .collect()
        };
        // SAFETY: `array` is owned by this call (the property copies it out); the names were copied
        // out of it above, so this is its last use.
        unsafe { CFRelease(array) };
        names
    }

    /// A parameter's current plain value; `None` if the unit doesn't know the ID.
    pub fn param_value(&self, id: u32) -> Option<f32> {
        let mut value = 0.0;
        // SAFETY: a valid out-pointer.
        (unsafe { AudioUnitGetParameter(self.raw(), id, kAudioUnitScope_Global, 0, &mut value) }
            == 0)
            .then_some(value)
    }

    /// Sets a parameter (its plain value); Audio Units take this from any thread.
    ///
    /// # Errors
    ///
    /// [`HostError::Status`] if `AudioUnitSetParameter` fails (an unknown parameter, say).
    pub fn set_param(&mut self, id: u32, value: f32) -> Result<(), HostError> {
        status(
            "AudioUnitSetParameter",
            // SAFETY: a live unit.
            unsafe { AudioUnitSetParameter(self.raw(), id, kAudioUnitScope_Global, 0, value, 0) },
        )
    }

    /// A value as the unit shows it, for parameters with value strings.
    pub fn param_to_text(&self, id: u32, value: f32) -> Option<String> {
        let mut request = AudioUnitParameterStringFromValue {
            inParamID: id,
            inValue: &value,
            outString: ptr::null(),
        };
        let mut size = size_of::<AudioUnitParameterStringFromValue>() as u32;
        // SAFETY: storage for the struct; the unit returns an owned string.
        let ok = unsafe {
            AudioUnitGetProperty(
                self.raw(),
                kAudioUnitProperty_ParameterStringFromValue,
                kAudioUnitScope_Global,
                0,
                &mut request as *mut _ as *mut c_void,
                &mut size,
            )
        } == 0;
        if !ok || request.outString.is_null() {
            return None;
        }
        // SAFETY: the unit returned `outString` owned (checked non-null above); it is
        // released once the text is copied out of it.
        unsafe {
            let text = cf_string(request.outString);
            CFRelease(request.outString);
            Some(text)
        }
    }

    /// The value for text, parsed by the unit when it answers
    /// `kAudioUnitProperty_ParameterValueFromString`.
    ///
    /// Otherwise it is the index of a matching value string, else the number in the text.
    /// When the unit shows its values in other units than its plain values (clap-wrapper's
    /// AUs show a 0..1 value as decibels), it is the value whose text shows that number,
    /// found by bisection over the parameter's range through
    /// `kAudioUnitProperty_ParameterStringFromValue`.
    pub fn text_to_param(&self, id: u32, text: &str) -> Option<f32> {
        if let Some(value) = self.unit_text_to_param(id, text) {
            return Some(value);
        }
        let text = text.trim();
        let strings = self.param_value_strings(id);
        if let Some(index) = strings
            .iter()
            .position(|name| name.trim().eq_ignore_ascii_case(text))
        {
            return Some(index as f32);
        }
        let number = leading_number(text)?;
        let info = self.params().into_iter().find(|p| p.id == id)?;
        let (min, max) = (info.min as f32, info.max as f32);
        let shown = |value: f32| {
            self.param_to_text(id, value)
                .as_deref()
                .and_then(leading_number)
        };
        // The unit shows plain values (or nothing): the number is the value.
        match shown(number.clamp(min, max)) {
            None => return Some(number.clamp(min, max)),
            Some(back) if (back - number).abs() <= 1e-3 * number.abs().max(1.0) => {
                return Some(number.clamp(min, max));
            }
            _ => {}
        }
        let (Some(low), Some(high)) = (shown(min), shown(max)) else {
            return None;
        };
        if low == high {
            return None;
        }
        let rising = high > low;
        if (rising && number <= low) || (!rising && number >= low) {
            return Some(min);
        }
        if (rising && number >= high) || (!rising && number <= high) {
            return Some(max);
        }
        // The values showing the number make a range (the text is rounded): find both
        // its ends and take the middle.
        let target = if rising { number } else { -number };
        let key = |value: f32| shown(value).map(|at| if rising { at } else { -at });
        let first = |strict: bool| -> Option<f32> {
            let (mut lo, mut hi) = (min, max);
            for _ in 0..40 {
                let middle = 0.5 * (lo + hi);
                let at = key(middle)?;
                if at > target || (!strict && at >= target) {
                    hi = middle;
                } else {
                    lo = middle;
                }
            }
            Some(hi)
        };
        let (from, to) = (first(false)?, first(true)?);
        Some(0.5 * (from + to))
    }

    fn unit_text_to_param(&self, id: u32, text: &str) -> Option<f32> {
        let string = CfString::new(text)?;
        let mut request = AudioUnitParameterValueFromString {
            inParamID: id,
            inString: string.0,
            outValue: 0.0,
        };
        let mut size = size_of::<AudioUnitParameterValueFromString>() as u32;
        // SAFETY: storage for the struct.
        (unsafe {
            AudioUnitGetProperty(
                self.raw(),
                kAudioUnitProperty_ParameterValueFromString,
                kAudioUnitScope_Global,
                0,
                &mut request as *mut _ as *mut c_void,
                &mut size,
            )
        } == 0)
            .then_some(request.outValue)
    }
}

/// The number a value's text starts with ("-6.0 dB" is -6), ignoring a leading "+".
fn leading_number(text: &str) -> Option<f32> {
    let text = text.trim_start();
    let text = text.strip_prefix('+').unwrap_or(text);
    // A sign is part of the number at the start or right after the exponent marker.
    let mut previous = None;
    let end = text
        .char_indices()
        .find(|&(index, c)| {
            let sign_allowed = index == 0 || matches!(previous, Some('e' | 'E'));
            previous = Some(c);
            !(c.is_ascii_digit()
                || matches!(c, '.' | 'e' | 'E')
                || (sign_allowed && matches!(c, '-' | '+')))
        })
        .map_or(text.len(), |(index, _)| index);
    // A trailing exponent marker without digits ("3e", "3e-"): back off to the digits.
    let mut number = &text[..end];
    while let Some(stripped) = number.strip_suffix(['e', 'E', '-', '+']) {
        number = stripped;
    }
    number.parse().ok().filter(|value: &f32| value.is_finite())
}

fn param_info(id: u32, raw: &AudioUnitParameterInfo) -> ParamInfo {
    use clap_sys::ext::params::{
        CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_HIDDEN,
        CLAP_PARAM_IS_READONLY, CLAP_PARAM_IS_STEPPED,
    };
    let name = if raw.flags & kAudioUnitParameterFlag_HasCFNameString != 0
        && !raw.cfNameString.is_null()
    {
        // SAFETY: the flag says the unit set a CFString (checked non-null).
        let name = unsafe { cf_string(raw.cfNameString) };
        if raw.flags & kAudioUnitParameterFlag_CFNameRelease != 0 {
            // SAFETY: the unit asked the host to release it.
            unsafe { CFRelease(raw.cfNameString) };
        }
        name
    } else {
        crate::strings::fixed_text(&raw.name)
    };
    let writable = raw.flags & kAudioUnitParameterFlag_IsWritable != 0;
    let mut flags = 0;
    if writable && raw.flags & kAudioUnitParameterFlag_NonRealTime == 0 {
        flags |= CLAP_PARAM_IS_AUTOMATABLE;
    }
    if !writable || raw.flags & kAudioUnitParameterFlag_MeterReadOnly != 0 {
        flags |= CLAP_PARAM_IS_READONLY;
    }
    if raw.unit == kAudioUnitParameterUnit_Indexed || raw.unit == kAudioUnitParameterUnit_Boolean {
        flags |= CLAP_PARAM_IS_STEPPED;
        if raw.flags & kAudioUnitParameterFlag_ValuesHaveStrings != 0 {
            flags |= CLAP_PARAM_IS_ENUM;
        }
    }
    if raw.flags & kAudioUnitParameterFlag_ExpertMode != 0 {
        flags |= CLAP_PARAM_IS_HIDDEN;
    }
    ParamInfo {
        id,
        name,
        module: String::new(),
        min: raw.minValue as f64,
        max: raw.maxValue as f64,
        default: raw.defaultValue as f64,
        flags,
    }
}

#[cfg(test)]
mod tests {
    use super::leading_number;

    #[test]
    fn the_number_a_value_text_starts_with_is_read() {
        assert_eq!(leading_number("-6.0 dB"), Some(-6.0));
        assert_eq!(leading_number(" +3 dB"), Some(3.0));
        assert_eq!(leading_number("440Hz"), Some(440.0));
        assert_eq!(leading_number("1e3"), Some(1000.0));
        assert_eq!(leading_number("12 e"), Some(12.0));
        assert_eq!(leading_number("off"), None);
        assert_eq!(leading_number(""), None);
    }

    #[test]
    fn a_negative_exponent_is_read() {
        assert_eq!(leading_number("1e-3 s"), Some(1e-3));
        assert_eq!(leading_number("-2.5E-2"), Some(-2.5e-2));
        assert_eq!(leading_number("1e+3"), Some(1000.0));
        assert_eq!(leading_number("3-5"), Some(3.0));
        assert_eq!(leading_number("4e-"), Some(4.0));
    }
}
