use std::ffi::CStr;
use std::sync::Arc;

use clap_sys::ext::context_menu::{
    CLAP_CONTEXT_MENU_TARGET_KIND_PARAM, CLAP_EXT_CONTEXT_MENU, CLAP_EXT_CONTEXT_MENU_COMPAT,
    clap_context_menu_target, clap_host_context_menu,
};
use clap_sys::ext::draft::transport_control::{
    CLAP_EXT_TRANSPORT_CONTROL, clap_host_transport_control,
};
use clap_sys::ext::gui::{CLAP_EXT_GUI, clap_host_gui};
use clap_sys::ext::track_info::{
    CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT, CLAP_TRACK_INFO_HAS_AUDIO_CHANNEL,
    CLAP_TRACK_INFO_HAS_TRACK_COLOR, CLAP_TRACK_INFO_HAS_TRACK_NAME, CLAP_TRACK_INFO_IS_FOR_BUS,
    CLAP_TRACK_INFO_IS_FOR_MASTER, CLAP_TRACK_INFO_IS_FOR_RETURN_TRACK, clap_host_track_info,
    clap_track_info,
};
use clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR;

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};
use crate::nova_h::{CONTROL_CLICK_SECONDARY, HOST_PARAM_CONTROL_CLICK, NovaHostParamControlClick};
use nova_plugin_api::{GuiSize, HostGui, PluginError, PluginResult, TrackInfo, TransportRequest};

// SAFETY: `clap.gui` is published as a `clap_host_gui`.
unsafe impl ClapHostExtension for clap_host_gui {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_GUI];
}
// SAFETY: `clap.transport-control/1` is published as a `clap_host_transport_control`.
unsafe impl ClapHostExtension for clap_host_transport_control {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_TRANSPORT_CONTROL];
}
// SAFETY: the stable and the draft (compat) context-menu IDs share `clap_host_context_menu`.
unsafe impl ClapHostExtension for clap_host_context_menu {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_CONTEXT_MENU, CLAP_EXT_CONTEXT_MENU_COMPAT];
}
// SAFETY: the stable and the draft (compat) track-info IDs share `clap_host_track_info`.
unsafe impl ClapHostExtension for clap_host_track_info {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT];
}

// SAFETY: clap-wrapper publishes this ID as a `nova_host_param_control_click_t`, which
// the struct mirrors (`crate::nova_h`).
unsafe impl ClapHostExtension for NovaHostParamControlClick {
    const IDS: &'static [&'static CStr] = &[HOST_PARAM_CONTROL_CLICK];
}

/// The host extensions the editor talks to. Every `HostGui` method is `[main-thread]`, which
/// is what each CLAP callback below requires.
pub(crate) struct HostGuiProxy {
    gui: HostExtension<clap_host_gui>,
    transport_control: HostExtension<clap_host_transport_control>,
    context_menu: HostExtension<clap_host_context_menu>,
    track_info: HostExtension<clap_host_track_info>,
    control_click: HostExtension<NovaHostParamControlClick>,
}

impl HostGuiProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            gui: HostExtension::new(host, gate.clone()),
            transport_control: HostExtension::new(host, gate.clone()),
            context_menu: HostExtension::new(host, gate.clone()),
            track_info: HostExtension::new(host, gate.clone()),
            control_click: HostExtension::new(host, gate),
        }
    }

    /// A `clap_host_gui` callback. A host GUI extension without `request_resize` counts as
    /// missing altogether: the editor can't work without resizing.
    fn gui_callback<F>(
        &self,
        callback_name: &str,
        field: impl FnOnce(&clap_host_gui) -> Option<F>,
    ) -> Option<F> {
        self.gui
            .callback(callback_name, |gui| gui.request_resize.and(field(gui)))
    }
}

impl HostGui for HostGuiProxy {
    fn request_transport(&self, request: TransportRequest) -> bool {
        use TransportRequest as R;
        let Some(control) = self.transport_control.vtable() else {
            return false;
        };
        let beats = |beats: f64| (beats * CLAP_BEATTIME_FACTOR as f64).round() as i64;
        let host = self.transport_control.host();
        // SAFETY: `[main-thread]`; each function pointer is checked before the call.
        unsafe {
            match request {
                R::Start => control.request_start.map(|f| f(host)),
                R::Stop => control.request_stop.map(|f| f(host)),
                R::Continue => control.request_continue.map(|f| f(host)),
                R::Pause => control.request_pause.map(|f| f(host)),
                R::TogglePlay => control.request_toggle_play.map(|f| f(host)),
                R::Jump(position) => control.request_jump.map(|f| f(host, beats(position))),
                R::LoopRegion(start, length) => control
                    .request_loop_region
                    .map(|f| f(host, beats(start), beats(length))),
                R::ToggleLoop => control.request_toggle_loop.map(|f| f(host)),
                R::EnableLoop(on) => control.request_enable_loop.map(|f| f(host, on)),
                R::Record(on) => control.request_record.map(|f| f(host, on)),
                R::ToggleRecord => control.request_toggle_record.map(|f| f(host)),
            }
            .is_some()
        }
    }

    fn popup_param_menu(&self, param_id: u32, x: i32, y: i32) -> bool {
        let Some(menu) = self.context_menu.vtable() else {
            return false;
        };
        let (Some(can_popup), Some(popup)) = (menu.can_popup, menu.popup) else {
            return false;
        };
        let host = self.context_menu.host();
        let target = clap_context_menu_target {
            kind: CLAP_CONTEXT_MENU_TARGET_KIND_PARAM,
            id: param_id,
        };
        // SAFETY: `[main-thread]`; `target` outlives the call. With an embedded editor the
        // coordinates are relative to it, and screen index 0 is ignored.
        unsafe { can_popup(host) && popup(host, &target, 0, x, y) }
    }

    fn takes_param_control_clicks(&self) -> bool {
        self.control_click
            .vtable()
            .is_some_and(|click| click.mouse_down.is_some())
    }

    fn param_control_click(&self, param_id: u32, secondary: bool) -> bool {
        let Some(mouse_down) = self.control_click.callback("mouse_down", |c| c.mouse_down) else {
            return false;
        };
        let flags = if secondary {
            CONTROL_CLICK_SECONDARY
        } else {
            0
        };
        // SAFETY: `[main-thread]`.
        unsafe { mouse_down(self.control_click.host(), param_id, flags) }
    }

    fn track_info(&self) -> Option<TrackInfo> {
        let get = self.track_info.callback("get", |t| t.get)?;
        // SAFETY: an all-zero `clap_track_info` is valid (no flags, empty name, null port
        // type).
        let mut info: clap_track_info = unsafe { std::mem::zeroed() };
        // SAFETY: `[main-thread]`; the host fills `info`, which outlives the call.
        if !unsafe { get(self.track_info.host(), &mut info) } {
            return None;
        }
        let has = |flag: u64| info.flags & flag != 0;
        let name = has(CLAP_TRACK_INFO_HAS_TRACK_NAME).then(|| {
            let bytes: Vec<u8> = info
                .name
                .iter()
                .take_while(|c| **c != 0)
                // c_char is i8 or u8 depending on the target.
                .map(|c| c.to_ne_bytes()[0])
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        });
        let color = has(CLAP_TRACK_INFO_HAS_TRACK_COLOR).then_some([
            info.color.red,
            info.color.green,
            info.color.blue,
            info.color.alpha,
        ]);
        Some(TrackInfo {
            name,
            color,
            channel_count: has(CLAP_TRACK_INFO_HAS_AUDIO_CHANNEL)
                .then_some(info.audio_channel_count),
            is_return: has(CLAP_TRACK_INFO_IS_FOR_RETURN_TRACK),
            is_bus: has(CLAP_TRACK_INFO_IS_FOR_BUS),
            is_master: has(CLAP_TRACK_INFO_IS_FOR_MASTER),
            // CLAP's track-info has no position, placement or ID.
            ..TrackInfo::default()
        })
    }

    fn resize_hints_changed(&self) {
        if let Some(resize_hints_changed) =
            self.gui_callback("resize_hints_changed", |g| g.resize_hints_changed)
        {
            // SAFETY: `[main-thread]`.
            unsafe { resize_hints_changed(self.gui.host()) };
        }
    }

    fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        let Some(request_resize) = self.gui_callback("request_resize", |g| g.request_resize) else {
            return Err(PluginError::Message(
                "host does not expose CLAP GUI extension".into(),
            ));
        };
        // SAFETY: `[main-thread]`.
        if unsafe { request_resize(self.gui.host(), size.width, size.height) } {
            Ok(())
        } else {
            Err(PluginError::Message(
                "host rejected GUI resize request".into(),
            ))
        }
    }

    fn request_show(&self) -> bool {
        self.gui_callback("request_show", |g| g.request_show)
            // SAFETY: `[main-thread]`.
            .is_some_and(|request_show| unsafe { request_show(self.gui.host()) })
    }

    fn request_hide(&self) -> bool {
        self.gui_callback("request_hide", |g| g.request_hide)
            // SAFETY: `[main-thread]`.
            .is_some_and(|request_hide| unsafe { request_hide(self.gui.host()) })
    }

    fn closed(&self, was_destroyed: bool) {
        if let Some(closed) = self.gui_callback("closed", |g| g.closed) {
            // SAFETY: `[main-thread]`.
            unsafe { closed(self.gui.host(), was_destroyed) };
        }
    }
}
