use std::sync::Arc;

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};
use crate::clap_draft::{
    CLAP_EXT_MINI_CURVE_DISPLAY, ClapHostMiniCurveDisplay, ClapMiniCurveDisplayCurveHints,
};

// SAFETY: `clap.mini-curve-display/3` is published as a `clap_host_mini_curve_display_t`.
unsafe impl ClapHostExtension for ClapHostMiniCurveDisplay {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_MINI_CURVE_DISPLAY];
}

/// Adapter-internal: the host's side of the curves the plugin draws for it.
pub(crate) struct HostCurveDisplayProxy {
    display: HostExtension<ClapHostMiniCurveDisplay>,
}

impl HostCurveDisplayProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            display: HostExtension::new(host, gate),
        }
    }

    /// `[main-thread]` The axes the host wants for a curve of CLAP kind `kind`; `None`
    /// when it doesn't say.
    pub(crate) fn hints(&self, kind: u32) -> Option<ClapMiniCurveDisplayCurveHints> {
        let get_hints = self.display.callback("get_hints", |d| d.get_hints)?;
        let mut hints = ClapMiniCurveDisplayCurveHints::default();
        // SAFETY: `[main-thread]`, where every caller runs; `hints` outlives the call.
        unsafe { get_hints(self.display.host(), kind, &mut hints) }.then_some(hints)
    }

    /// `[main-thread]` Tells the host the curves change on their own (they follow the
    /// parameters), so it renders them again as it draws.
    pub(crate) fn set_dynamic(&self) {
        if let Some(set_dynamic) = self.display.callback("set_dynamic", |d| d.set_dynamic) {
            // SAFETY: `[main-thread]`, where every caller runs.
            unsafe { set_dynamic(self.display.host(), true) };
        }
    }
}
