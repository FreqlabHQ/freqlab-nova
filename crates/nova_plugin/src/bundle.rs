//! Several plugins in one library: one entry whose factory lists every product's
//! descriptors and creates each by its ID.

use nova_log::LogConfig;
use nova_plugin_api::{
    PluginDescriptor, PluginEntry, PluginFactory, PluginInstance, PluginInstanceContext,
    PresetDescriptor,
};

use crate::{Dsp, NovaEntry, PluginInfo};

/// One plugin a [`NovaBundle`] offers: a [`NovaEntry`] for one `Dsp`.
pub trait BundledPlugin: Send + Sync + 'static {
    /// The plugin's descriptors, one per format variant, for the bundle's factory.
    fn descriptors(&self) -> &'static [PluginDescriptor];
    /// The plugin's generated info.
    fn info(&self) -> &'static PluginInfo;
    /// An instance of the plugin with ID `plugin_id`; `None` when the ID isn't this
    /// plugin's.
    fn create(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>>;
}

impl<D: Dsp> BundledPlugin for NovaEntry<D> {
    fn descriptors(&self) -> &'static [PluginDescriptor] {
        self.descriptors
    }

    fn info(&self) -> &'static PluginInfo {
        self.info
    }

    fn create(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        PluginFactory::create_plugin(self, plugin_id, context)
    }
}

/// A CLAP entry offering several plugins from one library: every product's descriptors in
/// order, each instance created by the product that owns its ID, and their factory presets
/// together for preset discovery. Put it in a `static` and export it with
/// `nova_clap_adapter::export_clap_entry!`, as `export_plugin!` does for one plugin.
pub struct NovaBundle {
    plugins: &'static [&'static dyn BundledPlugin],
    log: LogConfig,
    presets: std::sync::OnceLock<&'static [PresetDescriptor]>,
}

impl std::fmt::Debug for NovaBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NovaBundle")
            .field("plugins", &self.plugins.len())
            .finish_non_exhaustive()
    }
}

impl NovaBundle {
    /// `name` names the shared log file; `dev_log_directory` is where a debug build puts
    /// it (`None` in release builds, which log to the user's log folder).
    pub const fn new(
        plugins: &'static [&'static dyn BundledPlugin],
        name: &'static str,
        dev_log_directory: Option<&'static str>,
    ) -> Self {
        Self {
            plugins,
            log: LogConfig::new(name, dev_log_directory),
            presets: std::sync::OnceLock::new(),
        }
    }

    /// The product that offers `plugin_id`.
    pub fn plugin_for(&self, plugin_id: &str) -> Option<&'static dyn BundledPlugin> {
        self.plugins
            .iter()
            .copied()
            .find(|plugin| plugin.descriptors().iter().any(|d| d.id == plugin_id))
    }
}

impl PluginEntry for NovaBundle {
    fn log_config(&'static self) -> Option<&'static LogConfig> {
        Some(&self.log)
    }

    fn deinit(&self) {
        crate::entry::wait_for_workers_before_unload();
    }

    fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        Some(self)
    }

    fn editor_size(&self, plugin_id: &str) -> Option<nova_plugin_api::GuiSize> {
        self.plugins
            .iter()
            .map(|plugin| plugin.info())
            .find(|info| info.id == plugin_id)
            .and_then(PluginInfo::editor_size)
    }

    fn presets(&self) -> &'static [PresetDescriptor] {
        self.presets.get_or_init(|| {
            // Built once, for the library's life: static data from then on.
            let all: Vec<PresetDescriptor> = self
                .plugins
                .iter()
                .flat_map(|plugin| plugin.info().preset_descriptors.iter().copied())
                .collect();
            Box::leak(all.into_boxed_slice())
        })
    }
}

impl PluginFactory for NovaBundle {
    fn plugin_count(&self) -> u32 {
        self.plugins
            .iter()
            .map(|plugin| plugin.descriptors().len() as u32)
            .sum()
    }

    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor> {
        self.plugins
            .iter()
            .flat_map(|plugin| plugin.descriptors().iter())
            .nth(index as usize)
            .copied()
    }

    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>> {
        self.plugin_for(plugin_id)?.create(plugin_id, context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Block, DspContext};

    struct Quiet;
    impl Dsp for Quiet {
        type Sample = f32;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            Quiet
        }
        fn process(&mut self, _: &mut Block<'_>) {}
    }
    struct Loud;
    impl Dsp for Loud {
        type Sample = f32;

        const ACTIVATE_ON_MAIN_THREAD: bool = true;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            Loud
        }
        fn process(&mut self, _: &mut Block<'_>) {}
    }

    const fn descriptor(id: &'static str) -> PluginDescriptor {
        PluginDescriptor {
            id,
            name: id,
            vendor: "Test",
            url: "",
            manual_url: "",
            support_url: "",
            version: "1.0.0",
            description: "",
            features: &[],
            auv2: None,
            vst3: None,
            lv2: None,
            aax: None,
        }
    }

    static A: &[PluginDescriptor] = &[descriptor("com.test.quiet")];
    static B: &[PluginDescriptor] = &[descriptor("com.test.loud")];
    static QUIET: NovaEntry<Quiet> = NovaEntry::new(
        A,
        &crate::offline::tests::INFO,
        crate::UiSource::DevServer("http://localhost"),
        None,
    );
    static LOUD: NovaEntry<Loud> = NovaEntry::new(
        B,
        &crate::offline::tests::INSTRUMENT_INFO,
        crate::UiSource::DevServer("http://localhost"),
        None,
    );
    static BUNDLE: NovaBundle = NovaBundle::new(&[&QUIET, &LOUD], "Test Bundle", None);

    #[cfg(feature = "testing")]
    #[test]
    fn a_dsp_that_activates_on_the_main_thread_says_so_to_the_backend() {
        use nova_plugin_api::LoadedFormat;
        use nova_plugin_api::testing::NativeTestHost;
        let quiet = NativeTestHost::new(&QUIET, "com.test.quiet", LoadedFormat::Clap).unwrap();
        assert!(!quiet.instance().activation_needs_main_thread());
        let loud = NativeTestHost::new(&LOUD, "com.test.loud", LoadedFormat::Clap).unwrap();
        assert!(loud.instance().activation_needs_main_thread());
    }

    #[test]
    fn a_bundle_lists_every_plugin_and_finds_each_by_id() {
        assert_eq!(BUNDLE.plugin_count(), 2);
        assert_eq!(BUNDLE.plugin_descriptor(0).unwrap().id, "com.test.quiet");
        assert_eq!(BUNDLE.plugin_descriptor(1).unwrap().id, "com.test.loud");
        assert!(BUNDLE.plugin_descriptor(2).is_none());
        let loud = BUNDLE.plugin_for("com.test.loud").unwrap();
        assert!(std::ptr::eq(
            loud.info(),
            &crate::offline::tests::INSTRUMENT_INFO
        ));
        assert!(BUNDLE.plugin_for("com.test.missing").is_none());
        let presets = BUNDLE.presets();
        assert_eq!(
            presets.len(),
            crate::offline::tests::INFO.preset_descriptors.len()
                + crate::offline::tests::INSTRUMENT_INFO
                    .preset_descriptors
                    .len()
        );
        assert!(std::ptr::eq(presets, BUNDLE.presets()), "built once");
    }
}
