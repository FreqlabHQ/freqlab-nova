use crate::{PluginRenderMode, PluginResult};

/// Realtime or offline rendering (CLAP render, VST3 process mode, AU `OfflineRender`).
pub trait PluginRenderExtension: Send + Sync + 'static {
    /// The plugin must run in realtime: no offline bounce, no prefetch (VST3
    /// `kIsNeverPrefetchable`). `[realtime-safe & thread-safe]`
    fn has_hard_realtime_requirement(&self) -> bool {
        false
    }

    /// The mode the next blocks are rendered in.
    /// `[non-realtime & thread-safe]`
    ///
    /// # Errors
    ///
    /// When the plugin can't render in `mode` (offline, with a hard realtime
    /// requirement). CLAP `render.set` returns false; VST3 and AU log it and carry on.
    fn set_render_mode(&self, mode: PluginRenderMode) -> PluginResult<()>;
}
