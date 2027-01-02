//! [`PluginFormat`]: which plugin format or runner an instance runs in.

/// The plugin format or runner a plugin instance runs in, in
/// [`DspContext::plugin_format`](crate::DspContext::plugin_format) and the editor's
/// `runtime.pluginFormat`. Each format backend says which format the host loaded: the
/// native VST3, AU, AAX and standalone backends their own, and the CLAP backend CLAP,
/// or the format clap-wrapper wraps it as when the plugin was built that way.
///
/// This is the plugin's view of `nova_plugin_api::LoadedFormat`, which the backends
/// report: the two Audio Unit versions read as [`Au`](Self::Au), and the two runners
/// that have no host are added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[non_exhaustive]
pub enum PluginFormat {
    /// A CLAP host, unwrapped (also the default for hosts that say nothing).
    #[default]
    Clap,
    /// VST3.
    Vst3,
    /// Audio Unit (v2 or v3).
    Au,
    /// AAX (Pro Tools).
    Aax,
    /// The standalone application.
    Standalone,
    /// The web build (`nova web`): WebAssembly in an AudioWorklet, or a WAM.
    Web,
    /// No host: [`OfflineRunner`](crate::offline::OfflineRunner) (tests and offline
    /// renders) and a node of a processor graph.
    Offline,
    /// LV2.
    Lv2,
}

impl PluginFormat {
    /// `"clap"`, `"vst3"`, `"au"`, `"aax"`, `"standalone"`, `"web"`, `"offline"` or `"lv2"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clap => "clap",
            Self::Vst3 => "vst3",
            Self::Au => "au",
            Self::Aax => "aax",
            Self::Standalone => "standalone",
            Self::Web => "web",
            Self::Offline => "offline",
            Self::Lv2 => "lv2",
        }
    }

    /// The value the C editor ABI reports (`nova_editor.h`'s `NOVA_FORMAT_*`).
    #[cfg(all(feature = "native-editor", not(target_family = "wasm")))]
    pub(crate) const fn to_u8(self) -> u8 {
        self as u8
    }
}

#[cfg(not(target_family = "wasm"))]
impl From<nova_plugin_api::LoadedFormat> for PluginFormat {
    fn from(format: nova_plugin_api::LoadedFormat) -> Self {
        use nova_plugin_api::LoadedFormat;
        match format {
            LoadedFormat::Clap => Self::Clap,
            LoadedFormat::Vst3 => Self::Vst3,
            LoadedFormat::Auv2 | LoadedFormat::Auv3 => Self::Au,
            LoadedFormat::Aax => Self::Aax,
            LoadedFormat::Standalone => Self::Standalone,
            LoadedFormat::Lv2 => Self::Lv2,
        }
    }
}
