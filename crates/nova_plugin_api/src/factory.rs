use crate::{PluginDescriptor, PluginInstance, PluginInstanceContext};

/// Creates plugin instances and describes them.
///
/// Backends snapshot the descriptors once (during serialized initialization), while
/// instances may be created concurrently by independent host calls.
pub trait PluginFactory: Send + Sync + 'static {
    /// `[non-realtime]`
    fn plugin_count(&self) -> u32;

    /// `[non-realtime]`
    fn plugin_descriptor(&self, index: u32) -> Option<PluginDescriptor>;

    /// Instances may initialize concurrently, so synchronize shared factory state.
    /// `[non-realtime & thread-safe]`
    fn create_plugin(
        &self,
        plugin_id: &str,
        context: PluginInstanceContext,
    ) -> Option<Box<dyn PluginInstance>>;
}
