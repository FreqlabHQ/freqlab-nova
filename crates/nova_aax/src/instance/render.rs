//! The render mode: offline while the host bounces or runs an AudioSuite pass, real-time
//! otherwise.

use nova_plugin_api::PluginRenderMode;

use super::Instance;
use crate::sys::{
    AAX_eProcessingState_BeginPassGroup, AAX_eProcessingState_EndPassGroup,
    AAX_eProcessingState_StartPass, AAX_eProcessingState_StopPass,
};

/// What has the host rendering offline. Pro Tools reports a bounce with the offline-mode
/// notifications and an AudioSuite render with processing-state notifications, which
/// come in passes, optionally inside a pass group.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Offline {
    bounce: bool,
    pass: bool,
    group: bool,
}

impl Offline {
    pub(crate) fn set_bounce(&mut self, bounce: bool) {
        self.bounce = bounce;
    }

    /// An AudioSuite processing state (`AAX_EProcessingState`); false for one it doesn't
    /// know, which changes nothing.
    #[allow(
        clippy::unnecessary_cast,
        reason = "the SDK's enums are `i32` under MSVC and `u32` elsewhere"
    )]
    pub(crate) fn set_audiosuite_state(&mut self, state: i32) -> bool {
        match state {
            _ if state == AAX_eProcessingState_StartPass as i32 => self.pass = true,
            _ if state == AAX_eProcessingState_StopPass as i32 => self.pass = false,
            _ if state == AAX_eProcessingState_BeginPassGroup as i32 => self.group = true,
            _ if state == AAX_eProcessingState_EndPassGroup as i32 => {
                self.group = false;
                self.pass = false;
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn mode(self) -> PluginRenderMode {
        if self.bounce || self.pass || self.group {
            PluginRenderMode::Offline
        } else {
            PluginRenderMode::Realtime
        }
    }
}

impl Instance {
    /// Changes what has the host rendering offline and tells the plug-in the mode when it
    /// changed. `[main-thread]`
    pub(crate) fn update_offline(&self, change: impl FnOnce(&mut Offline)) {
        let (before, after) = {
            let mut offline = self.offline.lock();
            let before = offline.mode();
            change(&mut offline);
            (before, offline.mode())
        };
        if before == after {
            return;
        }
        if let Some(render) = &self.caps.render
            && let Err(error) = render.set_render_mode(after)
        {
            log::debug!("aax: the plug-in kept its render mode: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(
        clippy::unnecessary_cast,
        reason = "the SDK's enums are `i32` under MSVC and `u32` elsewhere"
    )]
    fn state(value: crate::sys::AAX_EProcessingState) -> i32 {
        value as i32
    }

    #[test]
    fn an_audiosuite_pass_renders_offline_until_it_stops() {
        let mut offline = Offline::default();
        assert_eq!(offline.mode(), PluginRenderMode::Realtime);
        assert!(offline.set_audiosuite_state(state(AAX_eProcessingState_StartPass)));
        assert_eq!(offline.mode(), PluginRenderMode::Offline);
        assert!(offline.set_audiosuite_state(state(AAX_eProcessingState_StopPass)));
        assert_eq!(offline.mode(), PluginRenderMode::Realtime);
        assert!(!offline.set_audiosuite_state(99), "an unknown state");
    }

    #[test]
    fn a_pass_group_stays_offline_between_its_passes() {
        let mut offline = Offline::default();
        offline.set_audiosuite_state(state(AAX_eProcessingState_BeginPassGroup));
        offline.set_audiosuite_state(state(AAX_eProcessingState_StartPass));
        offline.set_audiosuite_state(state(AAX_eProcessingState_StopPass));
        assert_eq!(offline.mode(), PluginRenderMode::Offline);
        offline.set_audiosuite_state(state(AAX_eProcessingState_EndPassGroup));
        assert_eq!(offline.mode(), PluginRenderMode::Realtime);
    }

    #[test]
    fn a_bounce_and_a_pass_each_keep_the_mode_offline() {
        let mut offline = Offline::default();
        offline.set_bounce(true);
        offline.set_audiosuite_state(state(AAX_eProcessingState_StartPass));
        offline.set_bounce(false);
        assert_eq!(offline.mode(), PluginRenderMode::Offline);
    }
}
