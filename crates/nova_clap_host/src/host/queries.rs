//! Queries of the plugin's smaller CLAP extensions (render mode, voice info,
//! parameter text, remote controls, note names and ports, latency, tail).

use super::*;

/// A parameter as `params.get_info` describes it (see [`ClapTestHost::param_info`]); the
/// name and module must be valid UTF-8.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamInfo {
    /// `CLAP_PARAM_*` flags.
    pub flags: u32,
    /// The display name.
    pub name: String,
    /// The module path (`"Filter/Envelope"`), empty for none.
    pub module: String,
    /// The lowest value, in the parameter's own (plain) range.
    pub min: f64,
    /// The highest value.
    pub max: f64,
    /// The default value.
    pub default: f64,
}

impl ClapTestHost {
    /// Sets the CLAP render mode (`true` = offline). Returns whether the plugin accepted it;
    /// false without the render extension.
    ///
    /// # Panics
    ///
    /// When the render extension lacks `set`.
    pub fn set_offline(&self, offline: bool) -> bool {
        use clap_sys::ext::render::{
            CLAP_EXT_RENDER, CLAP_RENDER_OFFLINE, CLAP_RENDER_REALTIME, clap_plugin_render,
        };
        let Some(render) = self.extension::<clap_plugin_render>(CLAP_EXT_RENDER) else {
            return false;
        };
        let mode = if offline {
            CLAP_RENDER_OFFLINE
        } else {
            CLAP_RENDER_REALTIME
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe { (render.set.unwrap())(self.plugin, mode) }
    }

    /// CLAP voice-info `(voice_count, voice_capacity, flags)`; `None` without it or when
    /// the plugin refuses `get`.
    ///
    /// # Panics
    ///
    /// When the voice-info extension lacks `get`.
    pub fn voice_info(&self) -> Option<(u32, u32, u64)> {
        use clap_sys::ext::voice_info::{
            CLAP_EXT_VOICE_INFO, clap_plugin_voice_info, clap_voice_info,
        };
        let ext = self.extension::<clap_plugin_voice_info>(CLAP_EXT_VOICE_INFO)?;
        let mut info = clap_voice_info {
            voice_count: 0,
            voice_capacity: 0,
            flags: 0,
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe { (ext.get.unwrap())(self.plugin, &mut info) }.then_some((
            info.voice_count,
            info.voice_capacity,
            info.flags,
        ))
    }

    /// CLAP flags of the parameter with `param_id`; `None` without the params extension or
    /// such a parameter.
    ///
    /// # Panics
    ///
    /// When the params extension lacks `count` or `get_info`.
    pub fn param_flags(&self, param_id: u32) -> Option<u32> {
        use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_param_info, clap_plugin_params};
        let params = self.extension::<clap_plugin_params>(CLAP_EXT_PARAMS)?;
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let count = unsafe { (params.count.unwrap())(self.plugin) };
        (0..count).find_map(|index| {
            // SAFETY: plain C data, for which all zeros is a value.
            let mut info: clap_param_info = unsafe { std::mem::zeroed() };
            // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
            unsafe { (params.get_info.unwrap())(self.plugin, index, &mut info) };
            (info.id == param_id).then_some(info.flags)
        })
    }

    /// What `params.get_info` reports for the parameter with `param_id`; `None` without the
    /// params extension or such a parameter, or when its name or module isn't UTF-8.
    ///
    /// # Panics
    ///
    /// When the params extension lacks `count` or `get_info`.
    pub fn param_info(&self, param_id: u32) -> Option<ParamInfo> {
        use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_param_info, clap_plugin_params};
        let params = self.extension::<clap_plugin_params>(CLAP_EXT_PARAMS)?;
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let count = unsafe { (params.count.unwrap())(self.plugin) };
        let text = |chars: &[c_char]| {
            let bytes: Vec<u8> = chars
                .iter()
                .take_while(|c| **c != 0)
                // c_char is i8 or u8 depending on the target.
                .map(|c| c.to_ne_bytes()[0])
                .collect();
            String::from_utf8(bytes).ok()
        };
        (0..count).find_map(|index| {
            // SAFETY: plain C data, for which all zeros is a value.
            let mut info: clap_param_info = unsafe { std::mem::zeroed() };
            // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
            if !unsafe { (params.get_info.unwrap())(self.plugin, index, &mut info) }
                || info.id != param_id
            {
                return None;
            }
            Some(ParamInfo {
                flags: info.flags,
                name: text(&info.name)?,
                module: text(&info.module)?,
                min: info.min_value,
                max: info.max_value,
                default: info.default_value,
            })
        })
    }

    /// The host value for `text` typed for parameter `param_id`, parsed by the plugin
    /// (CLAP `params.text_to_value`: units and choice names as the plugin reads them).
    pub fn param_from_text(&self, param_id: u32, text: &str) -> Option<f64> {
        use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_plugin_params};
        let params = self.extension::<clap_plugin_params>(CLAP_EXT_PARAMS)?;
        let text = CString::new(text).ok()?;
        let mut value = 0.0;
        let ok =
            // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
            unsafe { (params.text_to_value?)(self.plugin, param_id, text.as_ptr(), &mut value) };
        ok.then_some(value)
    }

    /// A parameter's current host value (CLAP `params.get_value`).
    pub fn param_value(&self, param_id: u32) -> Option<f64> {
        use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_plugin_params};
        let params = self.extension::<clap_plugin_params>(CLAP_EXT_PARAMS)?;
        let mut value = 0.0;
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe { (params.get_value?)(self.plugin, param_id, &mut value) }.then_some(value)
    }

    /// A parameter's value as the plugin shows it (CLAP `params.value_to_text`).
    pub fn param_text(&self, param_id: u32, value: f64) -> Option<String> {
        use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_plugin_params};
        let params = self.extension::<clap_plugin_params>(CLAP_EXT_PARAMS)?;
        let mut buffer = [0 as c_char; 256];
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let ok = unsafe {
            (params.value_to_text?)(
                self.plugin,
                param_id,
                value,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
            )
        };
        ok.then(|| {
            // SAFETY: the array was zeroed, and CLAP requires the plugin to NUL-terminate what
            // it writes into it.
            unsafe { CStr::from_ptr(buffer.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        })
    }

    /// CLAP remote-controls pages: `(page name, parameter IDs)`; empty without the
    /// extension. Pages the plugin refuses to describe are left out.
    ///
    /// # Panics
    ///
    /// When the remote-controls extension lacks `count` or `get`.
    pub fn remote_controls(&self) -> Vec<(String, [u32; 8])> {
        use clap_sys::ext::remote_controls::{
            CLAP_EXT_REMOTE_CONTROLS, clap_plugin_remote_controls, clap_remote_controls_page,
        };
        let Some(ext) = self.extension::<clap_plugin_remote_controls>(CLAP_EXT_REMOTE_CONTROLS)
        else {
            return Vec::new();
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let count = unsafe { (ext.count.unwrap())(self.plugin) };
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain C data, for which all zeros is a value.
                let mut page: clap_remote_controls_page = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, plugin valid until `drop`; the pointers passed
                // outlive the call.
                unsafe { (ext.get.unwrap())(self.plugin, index, &mut page) }.then(|| {
                    // SAFETY: the array was zeroed, and CLAP requires the plugin to
                    // NUL-terminate what it writes into it.
                    let name = unsafe { CStr::from_ptr(page.page_name.as_ptr()) }
                        .to_string_lossy()
                        .into_owned();
                    (name, page.param_ids)
                })
            })
            .collect()
    }

    /// CLAP note names `(key, channel, name)`; empty without the extension. Names the
    /// plugin refuses to describe are left out.
    ///
    /// # Panics
    ///
    /// When the note-name extension lacks `count` or `get`.
    pub fn note_names(&self) -> Vec<(i16, i16, String)> {
        use clap_sys::ext::note_name::{CLAP_EXT_NOTE_NAME, clap_note_name, clap_plugin_note_name};
        let Some(ext) = self.extension::<clap_plugin_note_name>(CLAP_EXT_NOTE_NAME) else {
            return Vec::new();
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let count = unsafe { (ext.count.unwrap())(self.plugin) };
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain C data, for which all zeros is a value.
                let mut note: clap_note_name = unsafe { std::mem::zeroed() };
                // SAFETY: main thread, plugin valid until `drop`; the pointers passed
                // outlive the call.
                unsafe { (ext.get.unwrap())(self.plugin, index, &mut note) }.then(|| {
                    // SAFETY: the array was zeroed, and CLAP requires the plugin to
                    // NUL-terminate what it writes into it.
                    let name = unsafe { CStr::from_ptr(note.name.as_ptr()) }
                        .to_string_lossy()
                        .into_owned();
                    (note.key, note.channel, name)
                })
            })
            .collect()
    }

    /// Note port counts `(inputs, outputs)`; `(0, 0)` without the note-ports extension.
    ///
    /// # Panics
    ///
    /// When the note-ports extension lacks `count`.
    pub fn note_ports(&self) -> (u32, u32) {
        use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_plugin_note_ports};
        self.extension::<clap_plugin_note_ports>(CLAP_EXT_NOTE_PORTS)
            // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
            .map_or((0, 0), |ports| unsafe {
                (
                    (ports.count.unwrap())(self.plugin, true),
                    (ports.count.unwrap())(self.plugin, false),
                )
            })
    }

    /// The latency the plugin reports, in samples (CLAP latency extension); `None` without
    /// the extension or its `get`.
    pub fn latency(&self) -> Option<u32> {
        use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
        let latency = self.extension::<clap_plugin_latency>(CLAP_EXT_LATENCY)?;
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        Some(unsafe { (latency.get?)(self.plugin) })
    }

    /// The plugin's tail in samples (`u32::MAX` = infinite), `None` without the extension.
    ///
    /// # Panics
    ///
    /// When the tail extension lacks `get`.
    pub fn tail(&self) -> Option<u32> {
        let tail = self.extension::<clap_plugin_tail>(CLAP_EXT_TAIL)?;
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        Some(unsafe { (tail.get.unwrap())(self.plugin) })
    }
}
