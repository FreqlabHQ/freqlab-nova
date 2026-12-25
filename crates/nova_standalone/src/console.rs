//! Console output: `--list-audio-devices` answers on stdout, and a failed launch says why
//! on stderr as well as in the log, which someone starting the app from a terminal isn't
//! reading.

use std::fmt::Display;
use std::io::{self, Write};

use nova_audio_device::{AudioApi, DeviceInfo};

/// A line on stderr. An app started without a console has none to write to; the caller
/// logs what matters as well.
pub(crate) fn error(message: impl Display) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

/// `--list-audio-devices`: every API, its devices and the MIDI ports, to `out`.
pub(crate) fn list_devices(out: &mut impl Write) -> io::Result<()> {
    for (index, api) in AudioApi::available().into_iter().enumerate() {
        writeln!(
            out,
            "audio api {} ({}){}",
            api.id(),
            api.display_name(),
            if index == 0 { ", the default" } else { "" }
        )?;
        match nova_audio_device::backend(api).and_then(|backend| backend.devices()) {
            Ok(devices) => {
                for device in &devices {
                    write_device(out, device)?;
                }
            }
            Err(error) => writeln!(out, "  {error}")?,
        }
    }
    match nova_midi_device::platform_backend("Nova") {
        Ok(midi) => {
            writeln!(out, "midi api {}", midi.api().id())?;
            for (direction, ports) in [("input", midi.inputs()), ("output", midi.outputs())] {
                match ports {
                    Ok(ports) => {
                        for port in ports {
                            writeln!(out, "  {direction} \"{}\"\n    id: {}", port.name, port.id)?;
                        }
                    }
                    Err(error) => writeln!(out, "  {direction}s: {error}")?,
                }
            }
        }
        Err(error) => writeln!(out, "midi: {error}")?,
    }
    Ok(())
}

fn write_device(out: &mut impl Write, device: &DeviceInfo) -> io::Result<()> {
    let rates: Vec<String> = device.sample_rates.iter().map(u32::to_string).collect();
    writeln!(out, "  \"{}\"", device.name)?;
    writeln!(out, "    id: {}", device.id)?;
    writeln!(
        out,
        "    inputs: {}{}",
        device.input_channels,
        names(&device.input_channel_names)
    )?;
    writeln!(
        out,
        "    outputs: {}{}",
        device.output_channels,
        names(&device.output_channel_names)
    )?;
    writeln!(
        out,
        "    rates: {} (now {})",
        rates.join(", "),
        device.current_sample_rate
    )?;
    writeln!(
        out,
        "    buffer: {} to {} frames",
        device.min_period, device.max_period
    )?;
    let mut flags = Vec::new();
    if device.is_default_input {
        flags.push("default input");
    }
    if device.is_default_output {
        flags.push("default output");
    }
    if !flags.is_empty() {
        writeln!(out, "    {}", flags.join(", "))?;
    }
    Ok(())
}

fn names(names: &[String]) -> String {
    if names.is_empty() {
        String::new()
    } else {
        format!(" - {}", names.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_listed_with_its_id_channels_rates_and_defaults() {
        let device = DeviceInfo {
            api: AudioApi::Null,
            id: "usb-1".into(),
            name: "Interface".into(),
            input_channels: 2,
            output_channels: 2,
            input_channel_names: vec!["Mic".into(), "Line".into()],
            output_channel_names: Vec::new(),
            sample_rates: vec![44_100, 48_000],
            current_sample_rate: 48_000,
            min_period: 32,
            max_period: 2048,
            is_default_input: false,
            is_default_output: true,
        };
        let mut out = Vec::new();
        write_device(&mut out, &device).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "  \"Interface\"\n    id: usb-1\n    inputs: 2 - Mic, Line\n    outputs: 2\n    \
             rates: 44100, 48000 (now 48000)\n    buffer: 32 to 2048 frames\n    \
             default output\n"
        );
    }

    #[test]
    fn the_listing_names_every_api_this_build_opens() {
        let mut out = Vec::new();
        list_devices(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        for api in AudioApi::available() {
            assert!(
                text.contains(&format!("audio api {} (", api.id())),
                "{text}"
            );
        }
        assert!(text.contains("\"No audio device\"") || text.contains("id: null"));
    }
}
