//! Devices: the PCMs ALSA's name hints list, and what each direction of one takes.

use std::ffi::{CStr, c_int, c_uint, c_ulong, c_void};

use super::ffi::*;
use super::stream::Direction;
use super::{MAX_PERIOD, MIN_PERIOD};
use crate::{AudioApi, AudioError, AudioResult, DeviceInfo, STANDARD_RATES};

/// The most channels listed for a device: `plughw:` and `default` take any number.
const MAX_LISTED_CHANNELS: u32 = 32;

/// A PCM device as name hints list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hint {
    pub(super) name: String,
    description: String,
    pub(super) input: bool,
    pub(super) output: bool,
}

/// The hints worth listing: `default`, then the `hw:` and `plughw:` PCMs, each with its
/// description's first line ("HDA Intel PCH, ALC892 Analog") and `(direct)` or
/// `(converted)` after it so the two can be told apart.
pub(super) fn listed_hints(raw: impl IntoIterator<Item = RawHint>) -> Vec<Hint> {
    let mut hints = Vec::new();
    for (name, description, ioid) in raw {
        let kind = if name == "default" {
            None
        } else if name.starts_with("hw:") {
            Some("direct")
        } else if name.starts_with("plughw:") {
            Some("converted")
        } else {
            continue;
        };
        let first_line = description
            .as_deref()
            .and_then(|d| d.lines().next())
            .filter(|line| !line.is_empty())
            .unwrap_or(&name)
            .to_owned();
        let description = match kind {
            Some(kind) => format!("{first_line} ({kind})"),
            None => first_line,
        };
        let (input, output) = match ioid.as_deref() {
            Some("Input") => (true, false),
            Some("Output") => (false, true),
            _ => (true, true),
        };
        if !hints.iter().any(|h: &Hint| h.name == name) {
            hints.push(Hint {
                name,
                description,
                input,
                output,
            });
        }
    }
    hints.sort_by_key(|hint| hint.name != "default");
    hints
}

/// A name hint's `NAME`, `DESC` and `IOID`.
type RawHint = (String, Option<String>, Option<String>);

/// ALSA's PCM name hints.
pub(super) fn name_hints(alsa: &Asound) -> AudioResult<Vec<RawHint>> {
    let mut hints: *mut *mut c_void = std::ptr::null_mut();
    // SAFETY: card -1 is every card; an out array, freed below.
    let result = unsafe { (alsa.snd_device_name_hint)(-1, c"pcm".as_ptr(), &mut hints) };
    if result < 0 || hints.is_null() {
        return Err(AudioError::Os {
            context: "listing ALSA devices".into(),
            code: result.into(),
        });
    }
    let get = |hint: *const c_void, id: &CStr| -> Option<String> {
        // SAFETY: a hint from the list; the string is malloc'd and ours to free.
        unsafe {
            let value = (alsa.snd_device_name_get_hint)(hint, id.as_ptr());
            if value.is_null() {
                return None;
            }
            let text = CStr::from_ptr(value).to_string_lossy().into_owned();
            libc::free(value as *mut c_void);
            Some(text)
        }
    };
    let mut list = Vec::new();
    // SAFETY: a null-terminated array of hints, freed once.
    unsafe {
        let mut entry = hints;
        while !(*entry).is_null() {
            if let Some(name) = get(*entry, c"NAME") {
                list.push((name, get(*entry, c"DESC"), get(*entry, c"IOID")));
            }
            entry = entry.add(1);
        }
        (alsa.snd_device_name_free_hint)(hints);
    }
    Ok(list)
}

/// What one direction of a device takes.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Capabilities {
    channels: u32,
    rates: Vec<u32>,
    min_period: u32,
    max_period: u32,
}

/// Opens `name` without waiting (a busy device answers at once) and asks what it takes.
pub(super) fn probe(
    alsa: &'static Asound,
    name: &str,
    direction: Direction,
) -> AudioResult<Capabilities> {
    let pcm = Pcm::open(alsa, name, direction)?;
    let params = Params::hardware(&pcm)?;
    let mut channels: c_uint = 0;
    let mut min_period: c_ulong = 0;
    let mut max_period: c_ulong = 0;
    let mut dir: c_int = 0;
    // SAFETY: `pcm` is open and `params` its hardware parameter set, both alive for the
    // block; the out arguments are live locals of the types the declarations give.
    let rates = unsafe {
        (alsa.snd_pcm_hw_params_get_channels_max)(params.ptr(), &mut channels);
        (alsa.snd_pcm_hw_params_get_period_size_min)(params.ptr(), &mut min_period, &mut dir);
        (alsa.snd_pcm_hw_params_get_period_size_max)(params.ptr(), &mut max_period, &mut dir);
        STANDARD_RATES
            .into_iter()
            .filter(|&rate| {
                (alsa.snd_pcm_hw_params_test_rate)(pcm.ptr(), params.ptr(), rate, 0) == 0
            })
            .collect()
    };
    let period = |frames: c_ulong| (frames.min(c_ulong::from(MAX_PERIOD)) as u32).max(MIN_PERIOD);
    Ok(Capabilities {
        channels: channels.min(MAX_LISTED_CHANNELS),
        rates,
        min_period: period(min_period),
        max_period: period(max_period),
    })
}

/// A device from its hint and what each direction answered (`None`: not that way, or busy).
pub(super) fn device_info(
    hint: &Hint,
    input: Option<&Capabilities>,
    output: Option<&Capabilities>,
) -> DeviceInfo {
    let mut rates: Vec<u32> = input
        .into_iter()
        .chain(output)
        .flat_map(|c| c.rates.clone())
        .collect();
    rates.sort_unstable();
    rates.dedup();
    let periods = input.into_iter().chain(output);
    DeviceInfo {
        api: AudioApi::Alsa,
        id: hint.name.clone(),
        name: hint.description.clone(),
        input_channels: input.map_or(0, |c| c.channels),
        output_channels: output.map_or(0, |c| c.channels),
        input_channel_names: Vec::new(),
        output_channel_names: Vec::new(),
        sample_rates: rates,
        current_sample_rate: 0,
        min_period: periods.clone().map(|c| c.min_period).max().unwrap_or(0),
        max_period: periods.map(|c| c.max_period).min().unwrap_or(0),
        is_default_input: hint.name == "default" && input.is_some(),
        is_default_output: hint.name == "default" && output.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(name: &str, desc: Option<&str>, ioid: Option<&str>) -> RawHint {
        (name.into(), desc.map(Into::into), ioid.map(Into::into))
    }

    #[test]
    fn hw_plughw_and_default_are_listed_with_card_ids() {
        let hints = listed_hints([
            raw("null", Some("Discard all samples"), None),
            raw(
                "hw:CARD=PCH,DEV=0",
                Some(
                    "HDA Intel PCH, ALC892 Analog\nDirect hardware device without any conversions",
                ),
                None,
            ),
            raw(
                "plughw:CARD=PCH,DEV=0",
                Some("HDA Intel PCH, ALC892 Analog\nHardware device with all software conversions"),
                None,
            ),
            raw("sysdefault:CARD=PCH", Some("HDA Intel PCH"), None),
            raw(
                "hw:CARD=Mic,DEV=0",
                Some("USB Mic, USB Audio"),
                Some("Input"),
            ),
            raw(
                "default",
                Some("Default ALSA Output (currently PipeWire Media Server)"),
                None,
            ),
            raw("hw:CARD=PCH,DEV=0", None, None),
        ]);
        let names: Vec<&str> = hints.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "default",
                "hw:CARD=PCH,DEV=0",
                "plughw:CARD=PCH,DEV=0",
                "hw:CARD=Mic,DEV=0"
            ]
        );
        assert_eq!(
            hints[0].description,
            "Default ALSA Output (currently PipeWire Media Server)"
        );
        assert_eq!(
            hints[1].description,
            "HDA Intel PCH, ALC892 Analog (direct)"
        );
        assert_eq!(
            hints[2].description,
            "HDA Intel PCH, ALC892 Analog (converted)"
        );
        assert!(hints[3].input && !hints[3].output);
        assert!(hints[1].input && hints[1].output);
    }

    #[test]
    fn a_device_combines_what_each_direction_answered() {
        let hint = Hint {
            name: "default".into(),
            description: "Default".into(),
            input: true,
            output: true,
        };
        let input = Capabilities {
            channels: 2,
            rates: vec![44_100, 48_000],
            min_period: 32,
            max_period: 4096,
        };
        let output = Capabilities {
            channels: 8,
            rates: vec![48_000, 96_000],
            min_period: 64,
            max_period: 8192,
        };
        let device = device_info(&hint, Some(&input), Some(&output));
        assert_eq!((device.input_channels, device.output_channels), (2, 8));
        assert_eq!(device.sample_rates, vec![44_100, 48_000, 96_000]);
        assert_eq!((device.min_period, device.max_period), (64, 4096));
        assert!(device.is_default_input && device.is_default_output);

        let output_only = device_info(&hint, None, Some(&output));
        assert_eq!(output_only.input_channels, 0);
        assert!(!output_only.is_default_input);
    }
}
