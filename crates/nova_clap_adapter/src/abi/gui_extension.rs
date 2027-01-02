use std::ffi::{CStr, c_char};
use std::ops::Deref;

use clap_sys::ext::gui::{
    CLAP_WINDOW_API_COCOA, CLAP_WINDOW_API_WAYLAND, CLAP_WINDOW_API_WIN32, CLAP_WINDOW_API_X11,
    clap_gui_resize_hints, clap_plugin_gui, clap_window,
};
use clap_sys::plugin::clap_plugin;
use parking_lot::MutexGuard;

use super::ffi::{ffi_bool, ffi_unit};
use super::{PluginInstanceState, Via};
use nova_plugin_api::{GuiApi, GuiConfig, GuiSize, HostWindow, PluginGuiExtension};

pub(super) static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(gui_is_api_supported),
    get_preferred_api: Some(gui_get_preferred_api),
    create: Some(gui_create),
    destroy: Some(gui_destroy),
    set_scale: Some(gui_set_scale),
    get_size: Some(gui_get_size),
    can_resize: Some(gui_can_resize),
    get_resize_hints: Some(gui_get_resize_hints),
    adjust_size: Some(gui_adjust_size),
    set_size: Some(gui_set_size),
    set_parent: Some(gui_set_parent),
    // Never null, floating editor or not (`quirks`: Bitwig rejects the extension
    // otherwise).
    set_transient: Some(gui_set_transient),
    suggest_title: Some(gui_suggest_title),
    show: Some(gui_show),
    hide: Some(gui_hide),
};

unsafe extern "C" fn gui_is_api_supported(
    plugin: *const clap_plugin,
    api: *const c_char,
    is_floating: bool,
) -> bool {
    ffi_bool(|| {
        // Wrappers ask this from their render path, hence the real-time logger.
        //
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, gui)) = (unsafe {
            PluginInstanceState::extension(
                plugin,
                "gui.is_api_supported",
                Via::Realtime,
                |runtime| runtime.gui.as_ref(),
            )
        }) else {
            return false;
        };
        // SAFETY: the host's API name for the call: null or NUL-terminated.
        let Some(api) = (unsafe { gui_api_from_c(api) }) else {
            nova_log::rtwarn!("gui.is_api_supported: invalid API pointer");
            return false;
        };
        gui.api_support().is_api_supported(api, is_floating)
    })
}

unsafe extern "C" fn gui_get_preferred_api(
    plugin: *const clap_plugin,
    api: *mut *const c_char,
    is_floating: *mut bool,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's two outputs to fill, writable for the call, or null.
        let (Some(api), Some(is_floating)) = (unsafe { (api.as_mut(), is_floating.as_mut()) })
        else {
            log::warn!("gui.get_preferred_api: null output pointer");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_query(plugin, "gui.get_preferred_api") }) else {
            return false;
        };
        let Some(configuration) = gui.query().preferred_api() else {
            log::debug!("gui.get_preferred_api: plugin has no preferred API");
            return false;
        };

        *api = gui_api_cstr(configuration.api).as_ptr();
        *is_floating = configuration.is_floating;
        true
    })
}

unsafe extern "C" fn gui_create(
    plugin: *const clap_plugin,
    api: *const c_char,
    is_floating: bool,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let _log = unsafe { PluginInstanceState::from_plugin(plugin) }
            .map(PluginInstanceState::forward_log);
        // SAFETY: as above.
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "create") }) else {
            return false;
        };
        // SAFETY: the host's API name for the call: null or NUL-terminated.
        let Some(api) = (unsafe { gui_api_from_c(api) }) else {
            log::warn!("gui.create: invalid API pointer");
            return false;
        };
        match gui.main_thread().create(GuiConfig { api, is_floating }) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("gui.create: plugin create failed: {error}");
                false
            }
        }
    })
}

unsafe extern "C" fn gui_destroy(plugin: *const clap_plugin) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "destroy") }) else {
            return;
        };
        gui.main_thread().destroy();
        gui.clear_lifecycle_thread();
    });
}

unsafe extern "C" fn gui_set_scale(plugin: *const clap_plugin, scale: f64) -> bool {
    ffi_bool(|| {
        if nova_format_runtime::host_scale_is_refused() {
            log::debug!("gui.set_scale: refused, sizes are logical here: {scale}");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "set_scale") }) else {
            return false;
        };
        match gui.main_thread().set_scale(scale) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("gui.set_scale: plugin set_scale failed: {error}");
                false
            }
        }
    })
}

unsafe extern "C" fn gui_get_size(
    plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's two outputs to fill, writable for the call, or null.
        let (Some(width), Some(height)) = (unsafe { (width.as_mut(), height.as_mut()) }) else {
            log::warn!("gui.get_size: null output pointer");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_query(plugin, "gui.get_size") }) else {
            return false;
        };
        let size = match gui.query().get_size() {
            Ok(size) => size,
            Err(error) => {
                log::warn!("gui.get_size: plugin get_size failed: {error}");
                return false;
            }
        };
        *width = size.width;
        *height = size.height;
        true
    })
}

unsafe extern "C" fn gui_can_resize(plugin: *const clap_plugin) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_query(plugin, "gui.can_resize") }) else {
            return false;
        };
        gui.query().can_resize()
    })
}

unsafe extern "C" fn gui_get_resize_hints(
    plugin: *const clap_plugin,
    hints: *mut clap_gui_resize_hints,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's `clap_gui_resize_hints` to fill, writable for the call, or null.
        let Some(hints) = (unsafe { hints.as_mut() }) else {
            log::warn!("gui.get_resize_hints: null output pointer");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_query(plugin, "gui.get_resize_hints") }) else {
            return false;
        };
        let Some(resize_hints) = gui.query().resize_hints() else {
            log::debug!("gui.get_resize_hints: plugin has no resize hints");
            return false;
        };
        hints.can_resize_horizontally = resize_hints.can_resize_horizontally;
        hints.can_resize_vertically = resize_hints.can_resize_vertically;
        hints.preserve_aspect_ratio = resize_hints.preserve_aspect_ratio;
        hints.aspect_ratio_width = resize_hints.aspect_ratio_width;
        hints.aspect_ratio_height = resize_hints.aspect_ratio_height;
        true
    })
}

unsafe extern "C" fn gui_adjust_size(
    plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's size, read and then rewritten, valid for the call, or null.
        let (Some(width), Some(height)) = (unsafe { (width.as_mut(), height.as_mut()) }) else {
            log::warn!("gui.adjust_size: null size pointer");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_query(plugin, "gui.adjust_size") }) else {
            return false;
        };
        let requested = GuiSize {
            width: *width,
            height: *height,
        };
        let adjusted = match gui.query().adjust_size(requested) {
            Ok(adjusted) => adjusted,
            Err(error) => {
                log::warn!("gui.adjust_size: plugin adjust_size failed: {error}");
                return false;
            }
        };
        *width = adjusted.width;
        *height = adjusted.height;
        true
    })
}

unsafe extern "C" fn gui_set_size(plugin: *const clap_plugin, width: u32, height: u32) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "set_size") }) else {
            return false;
        };
        match gui.main_thread().set_size(GuiSize { width, height }) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("gui.set_size: plugin set_size failed: {error}");
                false
            }
        }
    })
}

unsafe extern "C" fn gui_set_parent(
    plugin: *const clap_plugin,
    window: *const clap_window,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's window description for the call, or null.
        let Some(window) = (unsafe { window.as_ref() }) else {
            log::warn!("gui.set_parent: null window pointer");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let _log = unsafe { PluginInstanceState::from_plugin(plugin) }
            .map(PluginInstanceState::forward_log);
        // SAFETY: as above.
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "set_parent") }) else {
            return false;
        };
        // SAFETY: a `clap_window` from the host, its union member matching its API name.
        let Some(parent) = (unsafe { clap_window_to_rust(window) }) else {
            log::warn!("gui.set_parent: unsupported or invalid window API");
            return false;
        };
        match gui.main_thread().set_parent(parent) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("gui.set_parent: plugin set_parent failed: {error}");
                false
            }
        }
    })
}

/// Floating editors only: the window to stay above.
unsafe extern "C" fn gui_set_transient(
    plugin: *const clap_plugin,
    window: *const clap_window,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "set_transient") }) else {
            return false;
        };
        // SAFETY: the host's window description for the call, or null; when present, its
        // union member matches its API name.
        let Some(window) = (unsafe {
            match window.as_ref() {
                Some(window) => clap_window_to_rust(window),
                None => None,
            }
        }) else {
            log::warn!("gui.set_transient: null, unsupported or invalid window");
            return false;
        };
        match gui.main_thread().set_transient(window) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("gui.set_transient: plugin set_transient failed: {error}");
                false
            }
        }
    })
}

/// Floating editors only: the window's title.
unsafe extern "C" fn gui_suggest_title(plugin: *const clap_plugin, title: *const c_char) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "suggest_title") }) else {
            return;
        };
        if title.is_null() {
            log::warn!("gui.suggest_title: null title");
            return;
        }
        // SAFETY: checked non-null; a NUL-terminated string from the host for the call.
        let title = unsafe { CStr::from_ptr(title) }.to_string_lossy();
        gui.main_thread().suggest_title(&title);
    });
}

unsafe extern "C" fn gui_show(plugin: *const clap_plugin) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "show") }) else {
            return false;
        };
        match gui.main_thread().show() {
            Ok(()) => true,
            Err(error) => {
                log::warn!("gui.show: plugin show failed: {error}");
                false
            }
        }
    })
}

unsafe extern "C" fn gui_hide(plugin: *const clap_plugin) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(gui) = (unsafe { plugin_gui_mutation(plugin, "hide") }) else {
            return false;
        };
        match gui.main_thread().hide() {
            Ok(()) => true,
            Err(error) => {
                log::warn!("gui.hide: plugin hide failed: {error}");
                false
            }
        }
    })
}

/// The plugin's GUI capability for a query, which GUI mutations in flight don't block.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn plugin_gui_query<'a>(
    plugin: *const clap_plugin,
    callback: &str,
) -> Option<&'a dyn PluginGuiExtension> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |runtime| {
            runtime.gui.as_ref()
        })
    }
    .map(|(_, gui)| gui)
}

/// The plugin's GUI capability for one mutating callback, holding the re-entry guard.
struct GuiMutationAccess<'a> {
    instance: &'a PluginInstanceState,
    gui: &'a (dyn PluginGuiExtension + 'static),
    _guard: MutexGuard<'a, ()>,
}

impl Deref for GuiMutationAccess<'_> {
    type Target = dyn PluginGuiExtension;

    fn deref(&self) -> &Self::Target {
        self.gui
    }
}

impl GuiMutationAccess<'_> {
    fn clear_lifecycle_thread(&self) {
        self.instance.clear_gui_lifecycle_thread();
    }
}

/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn plugin_gui_mutation<'a>(
    plugin: *const clap_plugin,
    callback_name: &'static str,
) -> Option<GuiMutationAccess<'a>> {
    // SAFETY: guaranteed by the caller.
    let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
        log::warn!("gui.{callback_name}: missing plugin instance");
        return None;
    };
    let Some(guard) = instance.gui_callback_busy.try_lock() else {
        log::error!("rejecting reentrant or concurrent CLAP GUI callback: {callback_name}");
        return None;
    };
    // Only the frozen capability is read: GUI callbacks never wait on the core's lifecycle
    // lock (the GUI runtime has its own thread rules).
    let Some(gui) = instance
        .runtime
        .get()
        .and_then(|runtime| runtime.gui.as_deref())
    else {
        log::debug!("gui.{callback_name}: plugin has no GUI");
        return None;
    };
    if !instance.enter_gui_lifecycle_thread(callback_name) {
        return None;
    }
    Some(GuiMutationAccess {
        instance,
        gui,
        _guard: guard,
    })
}

/// # Safety
///
/// `window` must come from the host: `api` null or NUL-terminated, and the `specific` union
/// member matching `api`.
unsafe fn clap_window_to_rust(window: &clap_window) -> Option<HostWindow> {
    // SAFETY: guaranteed by the caller.
    let api = unsafe { gui_api_from_c(window.api) }?;
    // SAFETY: each arm reads the union member CLAP defines for that API.
    unsafe {
        match api {
            GuiApi::Cocoa => HostWindow::cocoa(window.specific.cocoa),
            GuiApi::Win32 => HostWindow::win32(window.specific.win32),
            #[allow(
                clippy::unnecessary_cast,
                reason = "clap-sys's X11 window ID is a C `unsigned long`: 32 bits on \
                          wasm32 and Windows, already 64 elsewhere"
            )]
            GuiApi::X11 => HostWindow::x11(window.specific.x11 as u64),
            // A Wayland editor floats: there is no window to embed in or to stay above.
            GuiApi::Wayland => None,
        }
    }
}

/// # Safety
///
/// `api` must be null or a NUL-terminated string.
unsafe fn gui_api_from_c(api: *const c_char) -> Option<GuiApi> {
    if api.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    let api = unsafe { CStr::from_ptr(api) };
    if api == CLAP_WINDOW_API_COCOA {
        Some(GuiApi::Cocoa)
    } else if api == CLAP_WINDOW_API_WIN32 {
        Some(GuiApi::Win32)
    } else if api == CLAP_WINDOW_API_X11 {
        Some(GuiApi::X11)
    } else if api == CLAP_WINDOW_API_WAYLAND {
        Some(GuiApi::Wayland)
    } else {
        None
    }
}

fn gui_api_cstr(api: GuiApi) -> &'static CStr {
    match api {
        GuiApi::Cocoa => CLAP_WINDOW_API_COCOA,
        GuiApi::Win32 => CLAP_WINDOW_API_WIN32,
        GuiApi::X11 => CLAP_WINDOW_API_X11,
        GuiApi::Wayland => CLAP_WINDOW_API_WAYLAND,
    }
}
