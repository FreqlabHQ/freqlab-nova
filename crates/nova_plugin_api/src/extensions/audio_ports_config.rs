use crate::{AudioPortInfo, AudioPortType};

/// A named set of ports the host may offer the user ("Main only", "Multi-out").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPortsConfig {
    /// The configuration's stable ID, passed to
    /// [`select`](PluginAudioPortsConfigExtension::select).
    pub id: u32,
    /// The name hosts show for the configuration.
    pub name: String,
    /// How many input ports the plugin has once this configuration is selected.
    pub input_port_count: u32,
    /// How many output ports the plugin has once this configuration is selected.
    pub output_port_count: u32,
    /// Channel count and type of the main input, if there is one.
    pub main_input: Option<(u32, AudioPortType)>,
    /// Channel count and type of the main output, if there is one.
    pub main_output: Option<(u32, AudioPortType)>,
}

/// The plugin lists port configurations and the host selects one while the plugin is
/// inactive, then rescans its audio ports: CLAP audio-ports-config, VST3 bus sets (the
/// largest set, with the extra buses off by default), AU writable `ElementCount`.
pub trait PluginAudioPortsConfigExtension: Send + Sync + 'static {
    /// Number of configurations. `[main-thread]`
    fn config_count(&self) -> u32;

    /// Configuration `index` (0-based; not its id). `[main-thread]`
    fn config(&self, index: u32) -> Option<AudioPortsConfig>;

    /// Selects the configuration with id `config_id`. Called only while inactive (the
    /// backend refuses otherwise). Returns false for an unknown id. `[main-thread]`
    fn select(&self, config_id: u32) -> bool;

    /// The selected configuration's id, or `None` when the ports match none.
    /// `[main-thread]`
    fn current_config(&self) -> Option<u32>;

    /// Port `port_index` of configuration `config_id`, as the audio-ports extension would
    /// describe it once that configuration is selected. `[main-thread]`
    fn config_port_info(
        &self,
        config_id: u32,
        port_index: u32,
        is_input: bool,
    ) -> Option<AudioPortInfo>;
}
