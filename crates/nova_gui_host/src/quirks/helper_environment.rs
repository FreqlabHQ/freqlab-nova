//! What a helper process must not inherit from the host's environment, or must have set,
//! one named entry each (Linux; the editor helper, `crate::helper`).
//!
//! A helper starts with a copy of the host's environment. Some hosts bundle their own
//! libraries and toolkit modules and point the environment at them, and some desktops set
//! variables for a window system the helper can't use there. Each entry says who does
//! what, what the helper does instead, where it was seen, and what would let it go; the
//! tests below hold each one in place.

use std::ffi::{OsStr, OsString};

/// The variables a helper starts with, in order.
pub(crate) type Variables = Vec<(OsString, OsString)>;

/// **Hosts that ship their own libraries point the loader at them**: Ardour's and Mixbus's
/// `.run` bundles set `LD_LIBRARY_PATH` to their bundled (older) GLib and GTK 2, and some
/// launchers set `LD_PRELOAD`. A helper started with them loads those copies instead of the
/// system's and WebKitGTK fails to start. The helper gets neither.
///
/// Source: Jun Murakami's report on web-view plugin editors on Linux (zenn.dev, July 2026);
/// Ardour's bundled GLib. Remove: never, while hosts bundle libraries. Test:
/// `tests::bundled_library_paths_are_dropped`.
pub(crate) const BUNDLED_LIBRARY_PATHS: &[&str] = &["LD_LIBRARY_PATH", "LD_PRELOAD"];

/// **Hosts that bundle GTK, GIO, GDK-Pixbuf or GStreamer modules point the toolkits at
/// them** (Ardour's bundles; hosts with an embedded Python): a GTK 3 helper would load GTK
/// 2 theme engines and input modules, or GIO and media modules built against the host's
/// copies. The helper drops these variables and uses the system's modules.
///
/// Source: the same report, and the GTK and GStreamer environment documentation. Remove:
/// never, while hosts bundle modules. Test: `tests::host_toolkit_module_paths_are_dropped`.
pub(crate) const HOST_TOOLKIT_MODULES: &[&str] = &[
    "GTK_PATH",
    "GTK_MODULES",
    "GTK2_RC_FILES",
    "GTK_RC_FILES",
    "GTK_EXE_PREFIX",
    "GTK_DATA_PREFIX",
    "GTK_IM_MODULE_FILE",
    "GIO_MODULE_DIR",
    "GIO_EXTRA_MODULES",
    "GDK_PIXBUF_MODULE_FILE",
    "GDK_PIXBUF_MODULEDIR",
    "GST_PLUGIN_PATH",
    "GST_PLUGIN_PATH_1_0",
    "GST_PLUGIN_SYSTEM_PATH",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
    "GST_PLUGIN_SCANNER",
    "GST_PLUGIN_SCANNER_1_0",
    "PYTHONHOME",
    "PYTHONPATH",
];

/// **Wayland sessions set `GDK_BACKEND=wayland`** for hosts that run under XWayland, but an
/// embedded editor is an X11 child window (GtkPlug, which exists only on X11), so GTK would
/// fail with "cannot open display". The helper's window system is the one its editor
/// needs: X11 when embedded; X11 or Wayland when floating, as the host asked.
///
/// Source: the same report ("GDK_BACKEND=wayland gives cannot open display"); another
/// plugin framework's Linux port also embeds through XWayland only. Remove: when hosts embed editors on
/// Wayland (no protocol for it exists). Test: `tests::the_window_system_is_the_editors`.
pub(crate) const WINDOW_SYSTEM: &str = "GDK_BACKEND";

/// **WebKitGTK's DMA-BUF renderer draws a blank or grey editor on some drivers**
/// (NVIDIA's proprietary driver above all, and some compositors). It is off in the helper
/// unless the user set the variable themselves, so they can turn it back on.
///
/// Source: the same report; WebKitGTK bug reports on NVIDIA. Remove: once WebKitGTK's
/// DMA-BUF path works on the drivers users have (re-check with each WebKitGTK release).
/// Test: `tests::the_dmabuf_renderer_is_off_unless_the_user_chose`.
pub(crate) const DMABUF_RENDERER: (&str, &str) = ("WEBKIT_DISABLE_DMABUF_RENDERER", "1");

/// **GTK scales windows by `GDK_SCALE`, a whole number**, but hosts size plugin windows in
/// physical pixels and say the scale through the plugin API (CLAP `set_scale`, which can
/// be fractional). The helper's windows are sized in physical pixels (`GDK_SCALE=1`) and
/// the page is zoomed by the host's scale, so a 1.5 display gets 1.5, not 1 or 2.
///
/// Source: CLAP's `gui.h` (X11 sizes are physical pixels).
/// Remove: never; this is how X11 sizes work. Test: `tests::windows_are_sized_in_pixels`.
pub(crate) const WINDOW_SCALE: (&str, &str) = ("GDK_SCALE", "1");

/// The window system a helper's window lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperWindowSystem {
    /// An X11 window (embedded editors, and floating ones on X11).
    X11,
    /// A Wayland window (floating editors whose host asked for Wayland).
    Wayland,
}

/// Applies every entry above to `variables`, the host's environment.
pub(crate) fn clean(variables: &mut Variables, window_system: HelperWindowSystem) {
    let mut dropped = Vec::new();
    variables.retain(|(key, _)| {
        let drop = [BUNDLED_LIBRARY_PATHS, HOST_TOOLKIT_MODULES]
            .iter()
            .any(|names| names.iter().any(|name| key == OsStr::new(name)));
        if drop {
            dropped.push(key.to_string_lossy().into_owned());
        }
        !drop
    });
    if !dropped.is_empty() {
        log::info!(
            "editor helper: not passing the host's {}",
            dropped.join(", ")
        );
    }
    let backend = match window_system {
        HelperWindowSystem::X11 => "x11",
        HelperWindowSystem::Wayland => "wayland",
    };
    set(variables, WINDOW_SYSTEM, backend);
    set(variables, WINDOW_SCALE.0, WINDOW_SCALE.1);
    if !variables
        .iter()
        .any(|(key, _)| key == OsStr::new(DMABUF_RENDERER.0))
    {
        set(variables, DMABUF_RENDERER.0, DMABUF_RENDERER.1);
    }
}

/// Sets (or replaces) one variable.
pub(crate) fn set(variables: &mut Variables, key: impl Into<OsString>, value: impl Into<OsString>) {
    let key = key.into();
    variables.retain(|(existing, _)| *existing != key);
    variables.push((key, value.into()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(pairs: &[(&str, &str)]) -> Variables {
        pairs
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    }

    fn cleaned(pairs: &[(&str, &str)], window_system: HelperWindowSystem) -> Variables {
        let mut variables = host(pairs);
        clean(&mut variables, window_system);
        variables
    }

    fn get<'a>(variables: &'a Variables, key: &str) -> Option<&'a str> {
        variables
            .iter()
            .find(|(existing, _)| existing == OsStr::new(key))
            .and_then(|(_, value)| value.to_str())
    }

    #[test]
    fn bundled_library_paths_are_dropped() {
        let variables = cleaned(
            &[
                ("LD_LIBRARY_PATH", "/opt/Ardour-9/lib"),
                ("LD_PRELOAD", "libfoo.so"),
                ("HOME", "/home/user"),
            ],
            HelperWindowSystem::X11,
        );
        assert_eq!(get(&variables, "LD_LIBRARY_PATH"), None);
        assert_eq!(get(&variables, "LD_PRELOAD"), None);
        assert_eq!(get(&variables, "HOME"), Some("/home/user"));
    }

    #[test]
    fn host_toolkit_module_paths_are_dropped() {
        let pairs: Vec<(&str, &str)> = HOST_TOOLKIT_MODULES
            .iter()
            .map(|name| (*name, "/opt/host/lib"))
            .chain([("DISPLAY", ":0")])
            .collect();
        let variables = cleaned(&pairs, HelperWindowSystem::X11);
        for name in HOST_TOOLKIT_MODULES {
            assert_eq!(get(&variables, name), None, "{name}");
        }
        assert_eq!(get(&variables, "DISPLAY"), Some(":0"));
    }

    #[test]
    fn the_window_system_is_the_editors() {
        let embedded = cleaned(&[("GDK_BACKEND", "wayland")], HelperWindowSystem::X11);
        assert_eq!(get(&embedded, "GDK_BACKEND"), Some("x11"));
        let floating = cleaned(&[("GDK_BACKEND", "x11")], HelperWindowSystem::Wayland);
        assert_eq!(get(&floating, "GDK_BACKEND"), Some("wayland"));
    }

    #[test]
    fn the_dmabuf_renderer_is_off_unless_the_user_chose() {
        let default = cleaned(&[], HelperWindowSystem::X11);
        assert_eq!(get(&default, "WEBKIT_DISABLE_DMABUF_RENDERER"), Some("1"));
        let chosen = cleaned(
            &[("WEBKIT_DISABLE_DMABUF_RENDERER", "0")],
            HelperWindowSystem::X11,
        );
        assert_eq!(get(&chosen, "WEBKIT_DISABLE_DMABUF_RENDERER"), Some("0"));
    }

    #[test]
    fn windows_are_sized_in_pixels() {
        let variables = cleaned(&[("GDK_SCALE", "2")], HelperWindowSystem::X11);
        assert_eq!(get(&variables, "GDK_SCALE"), Some("1"));
    }
}
