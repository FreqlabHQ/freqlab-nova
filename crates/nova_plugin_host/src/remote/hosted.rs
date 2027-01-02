//! [`HostedPlugin`] for a plugin in a helper process: each call a request, the answers
//! asked again and again kept on the host's side ([`cache`](super::cache)).

use nova_graph::Node;

use super::RemotePlugin;
use super::protocol::{Reply, Request};
use crate::format::HostedPlugin;
use crate::{
    HostError, HostRequest, NoteName, ParamInfo, PluginPreset, PortRequest, PortShapes, PresetRef,
    RemoteControlsPage, Tail, TrackInfo, VoiceInfo,
};

impl HostedPlugin for RemotePlugin {
    fn format(&self) -> crate::PluginFormat {
        self.inner.borrow().description.format
    }

    fn name(&self) -> String {
        self.inner.borrow().name.clone()
    }

    fn params(&self) -> Vec<ParamInfo> {
        if let Some(params) = self.inner.borrow().cache.params() {
            return params;
        }
        let Some(params) = self.ask(Request::Params, |reply| match reply {
            Reply::Params(params) => Some(params),
            _ => None,
        }) else {
            return Vec::new();
        };
        self.inner.borrow_mut().cache.keep_params(&params);
        params
    }

    /// Asked of the helper the first time; after that the value kept on the host's side,
    /// which the plugin's own changes, the host's and each poll after automation refresh.
    fn param_value(&self, id: u32) -> Option<f64> {
        if let Some(value) = self.inner.borrow().cache.value(id) {
            return value;
        }
        let value = self.ask(Request::ParamValue(id), |reply| match reply {
            Reply::Value(value) => Some(value),
            _ => None,
        })?;
        self.inner.borrow_mut().cache.keep_value(id, value);
        value
    }

    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        self.inner.get_mut().set_param(id, value)
    }

    fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        if let Some(text) = self.inner.borrow().cache.text(id, value) {
            return text;
        }
        let text = self.ask(Request::ParamToText(id, value), |reply| match reply {
            Reply::Text(text) => Some(text),
            _ => None,
        })?;
        self.inner
            .borrow_mut()
            .cache
            .keep_text(id, value, text.clone());
        text
    }

    fn save_state(&self) -> Result<Vec<u8>, HostError> {
        self.inner.borrow_mut().save_state()
    }

    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        // A value's text may follow other state (a synced time, say).
        let inner = self.inner.get_mut();
        inner.cache.clear();
        inner.load_state(bytes)
    }

    fn is_active(&self) -> bool {
        self.inner.borrow().is_active()
    }

    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError> {
        self.inner.get_mut().activate(sample_rate, max_block)
    }

    fn poll(&mut self) -> Vec<HostRequest> {
        self.inner.get_mut().poll()
    }

    fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        self.inner.get_mut().configure_ports(requests)
    }

    fn port_shapes(&self) -> PortShapes {
        self.ask(Request::PortShapes, |reply| match reply {
            Reply::Shapes(shapes) => Some(shapes),
            _ => None,
        })
        .unwrap_or_default()
    }
    fn note_ports(&self) -> crate::NotePorts {
        self.ask(Request::NotePorts, |reply| match reply {
            Reply::NotePorts(ports) => Some(ports),
            _ => None,
        })
        .unwrap_or_default()
    }
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        RemotePlugin::set_offline(self, offline)
    }
    /// Asked of the helper, which runs the plugin's preset discovery: it may crawl many
    /// files, so it has as long as a load.
    fn presets(&mut self) -> Vec<PluginPreset> {
        let inner = self.inner.get_mut();
        let timeout = inner.options.load_timeout;
        match inner.call_with(Request::Presets, &[], &[], timeout) {
            Ok((Reply::Presets(presets), _)) => presets,
            Ok(_) => Vec::new(),
            Err(error) => {
                log::warn!(target: "nova_plugin_host::remote", "{}: presets: {error}", inner.name);
                Vec::new()
            }
        }
    }
    fn load_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        let inner = self.inner.get_mut();
        inner.cache.clear();
        let timeout = inner.options.load_timeout;
        inner
            .call_with(Request::LoadPreset(preset.clone()), &[], &[], timeout)
            .map(drop)
    }
    fn set_context_menu_items(&mut self, items: &[crate::MenuItem]) {
        self.set_menu_items(items);
    }
    fn popup_menu(&mut self, target: crate::ContextMenuTarget) -> Option<crate::PopupMenu> {
        self.menu(target)
    }
    fn choose_context_menu_item(
        &mut self,
        target: crate::ContextMenuTarget,
        choice: crate::MenuChoice,
    ) -> Result<(), HostError> {
        self.choose(target, choice)
    }
    fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        self.ask(
            Request::TextToParam(id, text.to_owned()),
            |reply| match reply {
                Reply::Value(value) => Some(value),
                _ => None,
            },
        )
        .flatten()
    }
    fn tail(&self, sample_rate: f64) -> Option<Tail> {
        self.tail_at(sample_rate).and_then(|(tail, _)| tail)
    }
    fn tail_is_estimate(&self) -> bool {
        let rate = self
            .inner
            .borrow()
            .activation
            .map_or(48_000.0, |activation| activation.sample_rate);
        self.tail_at(rate).is_some_and(|(_, estimate)| estimate)
    }
    fn remote_control_pages(&self) -> Vec<RemoteControlsPage> {
        self.ask(Request::RemoteControls, |reply| match reply {
            Reply::RemoteControls(pages) => Some(pages),
            _ => None,
        })
        .unwrap_or_default()
    }
    fn note_names(&self) -> Vec<NoteName> {
        self.ask(Request::NoteNames, |reply| match reply {
            Reply::NoteNames(names) => Some(names),
            _ => None,
        })
        .unwrap_or_default()
    }
    fn voice_info(&self) -> Option<VoiceInfo> {
        self.ask(Request::VoiceInfo, |reply| match reply {
            Reply::Voices(voices) => Some(voices),
            _ => None,
        })
        .flatten()
    }
    /// Kept, and told a restarted helper's plugin again.
    fn set_track_info(&mut self, info: &TrackInfo) -> bool {
        self.inner.get_mut().track = Some(info.clone());
        self.ask(Request::SetTrackInfo(info.clone()), flag)
            .unwrap_or(false)
    }
    fn can_save_presets(&self) -> bool {
        self.ask(Request::CanSavePresets, flag).unwrap_or(false)
    }
    fn save_preset(&mut self, name: &str) -> Result<PluginPreset, HostError> {
        let inner = self.inner.get_mut();
        let timeout = inner.options.load_timeout;
        match inner.call_with(Request::SavePreset(name.to_owned()), &[], &[], timeout)? {
            (Reply::Preset(preset), _) => Ok(preset),
            _ => Err(HostError::Remote("unexpected answer to save_preset".into())),
        }
    }
    fn delete_preset(&mut self, preset: &PresetRef) -> Result<(), HostError> {
        self.inner
            .get_mut()
            .call(Request::DeletePreset(preset.clone()), &[])
            .map(drop)
    }
}

impl RemotePlugin {
    /// The tail at `sample_rate` and whether it is an estimate, from the cache or asked.
    fn tail_at(&self, sample_rate: f64) -> Option<(Option<Tail>, bool)> {
        if let Some(known) = self.inner.borrow().cache.tail(sample_rate) {
            return Some(known);
        }
        let answer = self.ask(Request::Tail(sample_rate), |reply| match reply {
            Reply::Tail { tail, estimate } => Some((tail, estimate)),
            _ => None,
        })?;
        self.inner
            .borrow_mut()
            .cache
            .keep_tail(sample_rate, answer.0, answer.1);
        Some(answer)
    }

    /// Asks the helper something [`HostedPlugin`] has no error for: `None` without an
    /// answer. A helper that died or hung is logged and reported by `poll` already; any
    /// other failure is logged here.
    pub(super) fn ask<T>(
        &self,
        request: Request,
        answer: impl FnOnce(Reply) -> Option<T>,
    ) -> Option<T> {
        let mut inner = self.inner.borrow_mut();
        let name = request.name();
        match inner.call(request, &[]) {
            Ok((reply, _)) => {
                let answered = answer(reply);
                if answered.is_none() {
                    log::warn!(
                        target: "nova_plugin_host::remote",
                        "{}: unexpected answer to {name}",
                        inner.name
                    );
                }
                answered
            }
            Err(HostError::Crashed(_) | HostError::TimedOut { .. }) => None,
            Err(error) => {
                log::warn!(target: "nova_plugin_host::remote", "{}: {name}: {error}", inner.name);
                None
            }
        }
    }
}

/// A [`Reply::Flag`]'s answer.
fn flag(reply: Reply) -> Option<bool> {
    match reply {
        Reply::Flag(flag) => Some(flag),
        _ => None,
    }
}
