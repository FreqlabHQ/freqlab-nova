//! The test plugin's optional capabilities.

use std::sync::Arc;

use nova_plugin_api::{
    GuiApi, GuiConfig, GuiResizeHints, GuiSize, HostWindow, PluginGuiApiSupportExtension,
    PluginGuiExtension, PluginGuiMainThreadExtension, PluginGuiQueryExtension,
    PluginLatencyExtension, PluginPresetLoadExtension, PluginResult, PluginStateExtension,
    PreparedStateSave, State,
};

use super::PluginLog;

/// Every optional capability of the test plugin, each recording into the plugin's log
/// (the first field); the others are the host as the plugin reaches it.
pub(super) struct TestExtensions(
    pub(super) Arc<PluginLog>,
    pub(super) Arc<dyn nova_plugin_api::HostParams>,
    pub(super) Arc<dyn nova_plugin_api::HostState>,
);

/// The test plugin's key switches (`Behaviour::with_keyswitches`).
pub(in crate::abi) static KEYSWITCHES: [nova_plugin_api::Keyswitch; 1] =
    [nova_plugin_api::Keyswitch {
        name: "Pizzicato",
        short_name: "Pizz",
        key_min: 12,
        key_max: 13,
    }];

impl nova_plugin_api::PluginKeyswitchExtension for TestExtensions {
    fn keyswitches(&self) -> &'static [nova_plugin_api::Keyswitch] {
        &KEYSWITCHES
    }
}

impl PluginLatencyExtension for TestExtensions {
    fn latency_frames(&self) -> u32 {
        0
    }
}

impl nova_plugin_api::PluginAutomationStateExtension for TestExtensions {
    fn set_automation_state(&self, state: nova_plugin_api::HostAutomationState) {
        self.0.call(format!(
            "automation state read={} write={}",
            state.read, state.write
        ));
    }
}

impl nova_plugin_api::PluginParamIndicationExtension for TestExtensions {
    fn set_mapping(
        &self,
        param_id: u32,
        mapped: bool,
        color: Option<[u8; 4]>,
        label: Option<String>,
        description: Option<String>,
    ) {
        self.0.call(format!(
            "mapping {param_id} {mapped} {color:?} {label:?} {description:?}"
        ));
    }

    fn set_automation(
        &self,
        param_id: u32,
        state: nova_plugin_api::ParamAutomation,
        color: Option<[u8; 4]>,
    ) {
        self.0
            .call(format!("automation {param_id} {state:?} {color:?}"));
    }
}

impl PluginPresetLoadExtension for TestExtensions {
    /// Tells the host of the new values and the changed state from inside the load, as
    /// a plugin's preset load does.
    fn load_preset(&self, location: Option<&str>, load_key: &str) -> PluginResult<()> {
        self.0
            .call(format!("load preset {location:?} {load_key:?}"));
        self.1.rescan(nova_plugin_api::ParamRescanFlags::VALUES);
        self.2.mark_dirty();
        Ok(())
    }
}

impl PluginStateExtension for TestExtensions {
    fn save_state(&self) -> PluginResult<PreparedStateSave> {
        self.0.call("save state".to_string());
        Ok(PreparedStateSave::new(State {
            bytes: vec![1, 2, 3],
        }))
    }

    fn restore_state(&self, state: State) -> PluginResult<()> {
        self.0.call(format!("restore state {:?}", state.bytes));
        Ok(())
    }

    fn restore_state_in_context(
        &self,
        state: State,
        context: &nova_plugin_api::StateContext,
    ) -> PluginResult<()> {
        self.0.call(format!(
            "restore state {:?} as {:?}",
            state.bytes, context.kind
        ));
        Ok(())
    }
}

impl PluginGuiExtension for TestExtensions {
    fn api_support(&self) -> &(dyn PluginGuiApiSupportExtension + Send + Sync) {
        self
    }

    fn query(&self) -> &(dyn PluginGuiQueryExtension + Send + Sync) {
        self
    }

    fn main_thread(&self) -> &dyn PluginGuiMainThreadExtension {
        self
    }
}

impl PluginGuiApiSupportExtension for TestExtensions {
    fn is_api_supported(&self, _api: GuiApi, is_floating: bool) -> bool {
        !is_floating
    }
}

impl PluginGuiQueryExtension for TestExtensions {
    fn preferred_api(&self) -> Option<GuiConfig> {
        None
    }

    fn get_size(&self) -> PluginResult<GuiSize> {
        Ok(GuiSize {
            width: 400,
            height: 300,
        })
    }

    fn can_resize(&self) -> bool {
        false
    }

    fn resize_hints(&self) -> Option<GuiResizeHints> {
        None
    }

    fn adjust_size(&self, size: GuiSize) -> PluginResult<GuiSize> {
        Ok(size)
    }
}

impl PluginGuiMainThreadExtension for TestExtensions {
    fn create(&self, _configuration: GuiConfig) -> PluginResult<()> {
        Ok(())
    }

    fn destroy(&self) {}

    fn set_scale(&self, scale: f64) -> PluginResult<()> {
        self.0.call(format!("set scale {scale}"));
        Ok(())
    }

    fn set_size(&self, _size: GuiSize) -> PluginResult<()> {
        Ok(())
    }

    fn set_parent(&self, _window: HostWindow) -> PluginResult<()> {
        Ok(())
    }

    fn show(&self) -> PluginResult<()> {
        Ok(())
    }

    fn hide(&self) -> PluginResult<()> {
        Ok(())
    }
}

/// The test plugin's one audio port (`Behaviour::nine_one_six_output`): a 9.1.6 output,
/// whose wide pair CLAP has no number for.
pub(in crate::abi) struct NineOneSixOutput;

impl NineOneSixOutput {
    /// 7.1.6, then the wide pair.
    pub(in crate::abi) const MAP: [u8; 16] = {
        use nova_plugin_api::layout::speaker::*;
        [
            FRONT_LEFT,
            FRONT_RIGHT,
            FRONT_CENTER,
            LOW_FREQUENCY,
            BACK_LEFT,
            BACK_RIGHT,
            SIDE_LEFT,
            SIDE_RIGHT,
            TOP_FRONT_LEFT,
            TOP_FRONT_RIGHT,
            TOP_BACK_LEFT,
            TOP_BACK_RIGHT,
            TOP_SIDE_LEFT,
            TOP_SIDE_RIGHT,
            WIDE_LEFT,
            WIDE_RIGHT,
        ]
    };
}

impl nova_plugin_api::PluginAudioPortsExtension for NineOneSixOutput {
    fn audio_port_count(&self, is_input: bool) -> u32 {
        u32::from(!is_input)
    }

    fn audio_port_info(
        &self,
        index: u32,
        is_input: bool,
    ) -> Option<nova_plugin_api::AudioPortInfo> {
        (index == 0 && !is_input).then(|| nova_plugin_api::AudioPortInfo {
            id: 0,
            name: "Main Out".into(),
            flags: nova_plugin_api::AudioPortFlags {
                is_main: true,
                ..nova_plugin_api::AudioPortFlags::default()
            },
            channel_count: 16,
            port_type: nova_plugin_api::AudioPortType::Surround,
            in_place_pair: None,
            default_active: true,
        })
    }
}

impl nova_plugin_api::PluginSurroundExtension for NineOneSixOutput {
    fn supports_speakers(&self, speakers: nova_plugin_api::layout::SpeakerMask) -> bool {
        speakers == nova_plugin_api::layout::SpeakerMask::from_positions(&Self::MAP)
    }

    fn channel_map(&self, is_input: bool, port_index: u32) -> Option<&'static [u8]> {
        (!is_input && port_index == 0).then_some(&Self::MAP[..])
    }

    fn supports_ambisonic(&self, _config: nova_plugin_api::layout::AmbisonicConfig) -> bool {
        false
    }

    fn ambisonic_config(
        &self,
        _is_input: bool,
        _port_index: u32,
    ) -> Option<nova_plugin_api::layout::AmbisonicConfig> {
        None
    }
}
