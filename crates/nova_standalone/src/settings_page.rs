//! The Audio/MIDI settings page's side of the app, for a plugin with a web editor: the
//! state it shows, and the changes it sends, as the `standalone_*` commands of
//! `crates/nova_standalone/settings-ui` (the page, built into `ui/settings.html`). Every
//! command answers with the whole state, which the page also polls every second.

use nova_audio_device::{DeviceInfo, ShareMode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::app::App;
use crate::settings_view::{
    AudioRequest, Microphone, MidiRequest, PortView, SettingsView, TransportRequest,
};

/// `standalone_set_mute_input`.
#[derive(Debug, Deserialize)]
struct MuteRequest {
    mute: bool,
}

fn device_json(device: &DeviceInfo, input: bool) -> Value {
    json!({
        "id": device.id,
        "name": device.name,
        "channels": if input { device.input_channels } else { device.output_channels },
        "rates": device.sample_rates,
        "currentRate": device.current_sample_rate,
        "minPeriod": device.min_period,
        "maxPeriod": device.max_period,
    })
}

fn ports_json(ports: &[PortView]) -> Vec<Value> {
    ports
        .iter()
        .map(|port| {
            json!({
                "id": port.id,
                "name": port.name,
                "open": port.open,
                "wanted": port.wanted,
            })
        })
        .collect()
}

/// What the page shows (`settings-ui/src/state.ts`).
fn state_json(view: &SettingsView, plugin_name: &str) -> Value {
    let stream = view.stream.as_ref().map(|info| {
        json!({
            "sampleRate": info.sample_rate,
            "period": info.period,
            "inputChannels": info.input_channels,
            "outputChannels": info.output_channels,
            "inputLatency": info.input_latency,
            "outputLatency": info.output_latency,
            "joinedDevices": info.joined_devices,
            "unsyncedDevices": info.unsynced_devices,
            "shareMode": info.share_mode.map(|mode| match mode {
                ShareMode::Exclusive => "exclusive",
                ShareMode::Shared => "shared",
            }),
        })
    });
    let midi = view.midi.clone().unwrap_or_default();
    let (numerator, denominator) = view.time_signature;
    json!({
        "pluginName": plugin_name,
        "audio": {
            "apis": view
                .apis
                .iter()
                .map(|api| json!({ "id": api.id(), "name": api.display_name() }))
                .collect::<Vec<_>>(),
            "api": view.api.id(),
            "outputs": view.outputs().map(|d| device_json(d, false)).collect::<Vec<_>>(),
            "inputs": view.inputs().map(|d| device_json(d, true)).collect::<Vec<_>>(),
            "outputDevice": view.output_device,
            "inputDevice": view.input_device,
            "sampleRates": view.sample_rates,
            "sampleRate": view.sample_rate,
            "periods": view.periods,
            "period": view.period,
            "supportsShareMode": view.supports_share_mode,
            "sharedMode": view.shared_mode,
            "takesInput": view.takes_input,
            "muteInput": view.mute_input,
            "running": view.stream.is_some(),
            "error": view.error,
            "stream": stream,
            "xruns": view.xruns,
        },
        "midi": {
            "available": view.midi.is_some(),
            "inputs": ports_json(&midi.inputs),
            "outputs": ports_json(&midi.outputs),
        },
        "transport": {
            "tempo": view.tempo,
            "numerator": numerator,
            "denominator": denominator,
            "playing": view.playing,
        },
        "microphone": microphone_name(view.microphone),
    })
}

/// The page's `MicrophoneStatus`.
fn microphone_name(microphone: Microphone) -> &'static str {
    match microphone {
        Microphone::NotNeeded => "not-needed",
        Microphone::Granted => "granted",
        Microphone::Denied => "denied",
        Microphone::Undetermined => "undetermined",
    }
}

impl App {
    fn settings_state(&mut self) -> Value {
        let view = self.settings_view();
        state_json(&view, self.descriptor.name)
    }
}

/// Calls `f` with the app on the main thread; `None` when it is busy (a nested event loop).
pub(crate) type AppCall = fn(&mut dyn FnMut(&mut App) -> Value) -> Option<Value>;

/// Registers the page's `standalone_*` commands on `handler`.
pub(crate) fn register_commands(handler: &std::rc::Rc<wxp::WxpCommandHandler>, app: AppCall) {
    fn busy() -> String {
        crate::platform::APP_BUSY.to_string()
    }
    fn request<T: serde::de::DeserializeOwned + Default>(
        ctx: &wxp::CommandContext<'_>,
    ) -> Result<T, String> {
        match ctx.args_json().get("request") {
            Some(value) => serde_json::from_value(value.clone()).map_err(|error| error.to_string()),
            None => Ok(T::default()),
        }
    }
    handler.register_sync("standalone_get_state", move |_ctx| {
        app(&mut |app| app.settings_state()).ok_or_else(busy)
    });
    handler.register_sync("standalone_set_audio", move |ctx| {
        let mut change = Some(request::<AudioRequest>(&ctx)?);
        app(&mut |app| {
            if let Some(change) = change.take() {
                app.set_audio(change);
            }
            app.settings_state()
        })
        .ok_or_else(busy)
    });
    handler.register_sync("standalone_set_midi", move |ctx| {
        let mut change = Some(request::<MidiRequest>(&ctx)?);
        app(&mut |app| {
            if let Some(change) = change.take() {
                app.set_midi(change);
            }
            app.settings_state()
        })
        .ok_or_else(busy)
    });
    handler.register_sync("standalone_set_transport", move |ctx| {
        let mut change = Some(request::<TransportRequest>(&ctx)?);
        app(&mut |app| {
            if let Some(change) = change.take() {
                app.set_transport(change);
            }
            app.settings_state()
        })
        .ok_or_else(busy)
    });
    handler.register_sync("standalone_set_mute_input", move |ctx| {
        // No default: a request that can't be read must not unmute the input.
        let change: MuteRequest = ctx
            .args_json()
            .get("request")
            .ok_or_else(|| "standalone_set_mute_input needs a request".to_string())
            .and_then(|value| {
                serde_json::from_value(value.clone()).map_err(|error| error.to_string())
            })?;
        app(&mut |app| {
            app.set_mute_input(change.mute);
            app.settings_state()
        })
        .ok_or_else(busy)
    });
    handler.register_sync("standalone_request_microphone", move |_ctx| {
        crate::platform::request_microphone();
        app(&mut |app| app.settings_state()).ok_or_else(busy)
    });
}

#[cfg(test)]
mod tests {
    use nova_audio_device::AudioApi;

    use super::*;
    use crate::settings_view::MidiView;
    use crate::settings_view::tests::device;

    #[test]
    fn the_state_has_every_field_the_page_reads() {
        let view = SettingsView {
            apis: vec![AudioApi::Null],
            api: AudioApi::Null,
            devices: vec![device("out", 0, 2), device("in", 1, 0)],
            output_device: Some("out".into()),
            input_device: None,
            sample_rates: vec![48_000],
            sample_rate: 48_000,
            periods: vec![256],
            period: 256,
            supports_share_mode: false,
            shared_mode: true,
            takes_input: true,
            mute_input: false,
            stream: None,
            error: Some("no device".into()),
            xruns: 3,
            midi: Some(MidiView {
                inputs: vec![PortView {
                    id: "1".into(),
                    name: "Keys".into(),
                    open: true,
                    wanted: true,
                }],
                outputs: Vec::new(),
            }),
            tempo: 120.0,
            time_signature: (3, 4),
            playing: true,
            microphone: Microphone::Granted,
        };
        let state = state_json(&view, "Nova Gain");
        assert_eq!(state["pluginName"], "Nova Gain");
        assert_eq!(state["audio"]["api"], "null");
        assert_eq!(state["audio"]["outputs"][0]["id"], "out");
        assert_eq!(state["audio"]["inputs"][0]["channels"], 1);
        assert_eq!(state["audio"]["inputDevice"], Value::Null);
        assert_eq!(state["audio"]["running"], false);
        assert_eq!(state["audio"]["error"], "no device");
        assert_eq!(state["audio"]["xruns"], 3);
        assert_eq!(state["midi"]["available"], true);
        assert_eq!(state["midi"]["inputs"][0]["wanted"], true);
        assert_eq!(state["transport"]["numerator"], 3);
        assert_eq!(state["transport"]["playing"], true);
        assert_eq!(state["microphone"], "granted");
    }
}
