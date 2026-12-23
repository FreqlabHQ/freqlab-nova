//! Editor embedding on Linux, under an X server (`xvfb-run`).
//!
//! Nova Gain's WebView editor goes through the CLAP gui extension, embedded in an Xlib
//! window of this test's: the WebView runs in `nova-webview-helper`, its window a child of
//! the parent. A killed helper is replaced and the host lives on, a helper that keeps dying
//! leaves the native notice, and fifty open/close cycles leave no helper process and no
//! descriptors behind. Then come the VST3 build's IPlugView (clap-wrapper, and the native
//! backend when built) through a test `IRunLoop`, and Nova Native Gain's own X11 editor.
//!
//! With `NOVA_EDITOR_SCREENSHOTS=<folder>` it saves the parent window's pixels as PPM
//! files there.

use std::os::raw::{c_int, c_uint};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nova_plugin_host::{ClapInstance, GuiApi, HostInfo};
use raw_window_handle::{RawWindowHandle, XlibWindowHandle};
use x11::xlib;

use super::common;

/// What the helper is started with, to tell it from the test's other children.
const PROTOCOL_ARG: &str = "--nova-editor-protocol";

pub(super) fn main() {
    if std::env::var_os("DISPLAY").is_none() {
        println!("editor embedding needs an X server: run under xvfb-run");
        return;
    }
    let helper = common::built_binary("nova_webview_helper", "nova-webview-helper");
    // SAFETY: set before any thread that reads the environment starts.
    unsafe { std::env::set_var("NOVA_WEBVIEW_HELPER", &helper) };
    let screen = Screen::open();
    let window = host_window::create_window("Nova editor test", 900.0, 700.0);
    window.show();
    let parent = window.as_raw();
    let pump = |seconds: f64, plugin: &mut ClapInstance| {
        let until = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < until {
            plugin.poll();
            window.poll_events();
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let dir = common::scratch("editor-linux");
    let path =
        common::wrapped_bundle("gain", "Nova Gain", "clap").unwrap_or_else(|| common::gain(&dir));
    println!("Nova Gain: {}", path.display());
    let mut gain =
        ClapInstance::load(&path, "com.freqlab.nova-gain", &HostInfo::default()).unwrap();
    assert!(gain.has_gui());
    assert!(
        gain.is_gui_api_supported(GuiApi::X11, false),
        "embedded X11"
    );
    let handle = RawWindowHandle::Xlib(XlibWindowHandle::new(parent));

    let children_before = screen.children(parent).len();
    gain.create_gui(GuiApi::X11, false).expect("gui.create");
    gain.set_gui_scale(1.0);
    gain.set_gui_parent(handle).expect("gui.set_parent");
    gain.show_gui().expect("gui.show");
    let (width, height) = gain.gui_size().expect("gui.get_size");
    window.set_size(width, height);
    wait_for(
        &mut gain,
        &pump,
        "the editor's window inside the parent",
        |_| screen.children(parent).len() > children_before,
    );
    let helpers = helper_processes();
    assert_eq!(helpers.len(), 1, "one helper for one editor: {helpers:?}");
    // The page loads and draws (WebKit's first paint takes a moment under Xvfb).
    pump(4.0, &mut gain);
    screen.save(parent, "gain-clap-embedded");
    assert!(
        screen.is_painted(parent),
        "the editor drew something other than one flat colour"
    );

    // A killed helper is replaced; the host goes on.
    kill(helpers[0]);
    wait_for(&mut gain, &pump, "a new helper", |_| {
        helper_processes().iter().any(|pid| *pid != helpers[0])
    });
    pump(2.0, &mut gain);
    screen.save(parent, "gain-clap-after-helper-killed");

    // A helper that keeps dying: past three a minute, the native notice.
    for _ in 0..3 {
        if let Some(pid) = helper_processes().first().copied() {
            kill(pid);
        }
        pump(1.5, &mut gain);
    }
    wait_for(&mut gain, &pump, "no helper left", |_| {
        helper_processes().is_empty()
    });
    pump(0.5, &mut gain);
    screen.save(parent, "gain-clap-notice");
    gain.destroy_gui();
    pump(0.3, &mut gain);

    // Fifty open/close cycles leak no helper and no descriptor.
    let fds_before = open_fds();
    for _ in 0..50 {
        gain.create_gui(GuiApi::X11, false).expect("gui.create");
        gain.set_gui_parent(handle).expect("gui.set_parent");
        gain.show_gui().expect("gui.show");
        pump(0.05, &mut gain);
        gain.destroy_gui();
        pump(0.02, &mut gain);
    }
    // The last helpers exit within their grace period.
    wait_for(&mut gain, &pump, "every helper gone", |_| {
        helper_processes().is_empty()
    });
    let fds_after = open_fds();
    assert!(
        fds_after <= fds_before + 2,
        "descriptors leaked: {fds_before} before, {fds_after} after"
    );
    println!("test a_clap_editor_runs_in_its_helper ... ok");

    floating_editor(&screen, &mut gain, parent, &pump);
    drop(gain);

    #[cfg(feature = "vst3")]
    for native in [false, true] {
        vst3_editor(&screen, &window, native);
    }
    native_editor(&screen, &window, "native-gain", common::native_gain);
    native_editor(&screen, &window, "native-gain-cpp", common::native_gain_cpp);
}

/// The same editor in a window of its own (CLAP's floating editors, the fallback for hosts
/// that don't embed), kept above the test's window.
fn floating_editor(
    screen: &Screen,
    gain: &mut ClapInstance,
    parent: xlib::Window,
    pump: &dyn Fn(f64, &mut ClapInstance),
) {
    assert!(gain.is_gui_api_supported(GuiApi::X11, true), "floating X11");
    assert!(
        !gain.is_gui_api_supported(GuiApi::Win32, true),
        "not a window system Linux has"
    );
    let root = screen.root();
    let toplevels_before = screen.children(root).len();
    gain.create_gui(GuiApi::X11, true)
        .expect("gui.create (floating)");
    gain.set_gui_transient(RawWindowHandle::Xlib(XlibWindowHandle::new(parent)))
        .expect("gui.set_transient");
    assert!(
        gain.set_gui_parent(RawWindowHandle::Xlib(XlibWindowHandle::new(parent)))
            .is_err(),
        "a floating editor takes no parent"
    );
    gain.show_gui().expect("gui.show");
    wait_for(gain, pump, "the floating editor's own window", |_| {
        screen.children(root).len() > toplevels_before && helper_processes().len() == 1
    });
    pump(4.0, gain);
    let window = *screen
        .children(root)
        .iter()
        .rev()
        .find(|window| screen.is_viewable(**window))
        .expect("a viewable top-level window");
    screen.save(window, "gain-clap-floating");
    assert!(screen.is_painted(window), "the floating editor drew");
    gain.destroy_gui();
    wait_for(gain, pump, "the floating editor's helper closed", |_| {
        helper_processes().is_empty()
    });
    println!("test a_floating_clap_editor_opens_its_own_window ... ok");
}

/// A native X11 editor (`[ui] option = "native"`): Nova Native Gain's in Rust, or the same
/// in C++ through nova_editor.h. In the plugin's process, a child window of the parent,
/// with no helper.
fn native_editor(
    screen: &Screen,
    window: &host_window::HostWindowHandle,
    project: &str,
    clap: fn(&std::path::Path) -> std::path::PathBuf,
) {
    let dir = common::scratch(&format!("{project}-linux"));
    let path = clap(&dir);
    let id = format!("com.freqlab.nova-{project}");
    let mut gain = ClapInstance::load(&path, &id, &HostInfo::default()).unwrap();
    assert!(gain.is_gui_api_supported(GuiApi::X11, false));
    let parent = window.as_raw();
    let children_before = screen.children(parent).len();
    gain.create_gui(GuiApi::X11, false).expect("gui.create");
    gain.set_gui_parent(RawWindowHandle::Xlib(XlibWindowHandle::new(parent)))
        .expect("gui.set_parent");
    gain.show_gui().expect("gui.show");
    let (width, height) = gain.gui_size().expect("gui.get_size");
    window.set_size(width, height);
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        gain.poll();
        window.poll_events();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        screen.children(parent).len() > children_before,
        "the native editor's window is inside the parent"
    );
    assert!(
        helper_processes().is_empty(),
        "a native editor needs no helper"
    );
    screen.save(parent, &format!("{project}-clap-embedded"));
    assert!(screen.is_painted(parent), "the native editor drew");
    gain.destroy_gui();
    gain.poll();
    assert_eq!(screen.children(parent).len(), children_before, "closed");
    println!("test a_native_x11_editor_embeds ({project}) ... ok");
}

/// Nova Gain's VST3 build (clap-wrapper's, or the native backend's), its IPlugView
/// attached to the same window: the editor's run loop comes from the frame's `IRunLoop`.
#[cfg(feature = "vst3")]
fn vst3_editor(screen: &Screen, window: &host_window::HostWindowHandle, native: bool) {
    use nova_plugin_host::vst3::Vst3Instance;

    let Some(path) = common::bundle_of("gain", "Nova Gain", "vst3", native) else {
        return;
    };
    let backend = if native { "native" } else { "wrapper" };
    let parent = window.as_raw();
    let mut gain = Vst3Instance::load(&path, None).unwrap();
    assert!(gain.has_gui());
    let children_before = screen.children(parent).len();
    let (width, height) = gain
        .create_gui(RawWindowHandle::Xlib(XlibWindowHandle::new(parent)))
        .expect("IPlugView::attached");
    assert!(width > 0 && height > 0, "{width} x {height}");
    window.set_size(width, height);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut pumped = 0.0;
    while pumped < 4.0 || screen.children(parent).len() <= children_before {
        assert!(
            Instant::now() < deadline,
            "the {backend} VST3 editor's window inside the parent"
        );
        gain.poll();
        window.poll_events();
        std::thread::sleep(Duration::from_millis(5));
        pumped += 0.005;
    }
    assert_eq!(
        helper_processes().len(),
        1,
        "one helper for the VST3 editor"
    );
    screen.save(parent, &format!("gain-vst3-{backend}-embedded"));
    assert!(screen.is_painted(parent), "the {backend} VST3 editor drew");
    gain.destroy_gui();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !helper_processes().is_empty() {
        assert!(Instant::now() < deadline, "the VST3 editor's helper closed");
        gain.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("test a_{backend}_vst3_editor_runs_in_its_helper ... ok");
}

/// Pumps until `done` or 20 seconds.
fn wait_for(
    plugin: &mut ClapInstance,
    pump: &dyn Fn(f64, &mut ClapInstance),
    what: &str,
    mut done: impl FnMut(&mut ClapInstance) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(plugin) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(0.05, plugin);
    }
}

/// This process's children that are editor helpers.
fn helper_processes() -> Vec<i32> {
    let me = std::process::id().to_string();
    let mut helpers = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        // The parent pid is the 4th field, after the command name in parentheses.
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1));
        if parent != Some(me.as_str()) || stat.contains(") Z ") {
            continue;
        }
        let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        if cmdline
            .split(|byte| *byte == 0)
            .any(|arg| arg == PROTOCOL_ARG.as_bytes())
        {
            helpers.push(pid);
        }
    }
    helpers
}

fn kill(pid: i32) {
    // SAFETY: a plain signal to our own child.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").map_or(0, Iterator::count)
}

/// The test's own X connection, for looking at windows.
struct Screen {
    display: *mut xlib::Display,
    folder: Option<PathBuf>,
}

impl Screen {
    fn open() -> Self {
        // SAFETY: opens the default display; checked below.
        let display = unsafe { xlib::XOpenDisplay(std::ptr::null()) };
        assert!(!display.is_null(), "an X display");
        let folder = std::env::var_os("NOVA_EDITOR_SCREENSHOTS").map(PathBuf::from);
        if let Some(folder) = &folder {
            std::fs::create_dir_all(folder).unwrap();
        }
        Self { display, folder }
    }

    fn children(&self, window: xlib::Window) -> Vec<xlib::Window> {
        let (mut root, mut parent) = (0, 0);
        let mut children: *mut xlib::Window = std::ptr::null_mut();
        let mut count: c_uint = 0;
        // SAFETY: out-pointers for the server's answer; the list is freed below.
        unsafe {
            xlib::XSync(self.display, 0);
            xlib::XQueryTree(
                self.display,
                window,
                &mut root,
                &mut parent,
                &mut children,
                &mut count,
            );
            let list = if children.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(children, count as usize).to_vec()
            };
            if !children.is_null() {
                xlib::XFree(children.cast());
            }
            list
        }
    }

    fn root(&self) -> xlib::Window {
        // SAFETY: an open display.
        unsafe { xlib::XDefaultRootWindow(self.display) }
    }

    /// Whether `window` is mapped and all its ancestors are.
    fn is_viewable(&self, window: xlib::Window) -> bool {
        // SAFETY: zeroed attributes for the server to fill.
        unsafe {
            let mut attributes: xlib::XWindowAttributes = std::mem::zeroed();
            xlib::XGetWindowAttributes(self.display, window, &mut attributes) != 0
                && attributes.map_state == xlib::IsViewable
        }
    }

    /// The window's pixels as they are on screen (children included), as 0xRRGGBB.
    fn pixels(&self, window: xlib::Window) -> (u32, u32, Vec<u32>) {
        // SAFETY: zeroed attributes for the server to fill; the image is destroyed below.
        unsafe {
            xlib::XSync(self.display, 0);
            let mut attributes: xlib::XWindowAttributes = std::mem::zeroed();
            xlib::XGetWindowAttributes(self.display, window, &mut attributes);
            let (width, height) = (attributes.width as c_uint, attributes.height as c_uint);
            let root = xlib::XDefaultRootWindow(self.display);
            let (mut x, mut y, mut child) = (0, 0, 0);
            xlib::XTranslateCoordinates(
                self.display,
                window,
                root,
                0,
                0,
                &mut x,
                &mut y,
                &mut child,
            );
            let image = xlib::XGetImage(self.display, root, x, y, width, height, !0, xlib::ZPixmap);
            assert!(!image.is_null(), "the window's image");
            let mut pixels = Vec::with_capacity((width * height) as usize);
            for y in 0..height as c_int {
                for x in 0..width as c_int {
                    let get = (*image).funcs.get_pixel.expect("XGetPixel");
                    pixels.push((get(image, x, y) & 0xff_ffff) as u32);
                }
            }
            xlib::XDestroyImage(image);
            (width, height, pixels)
        }
    }

    /// Whether a sample of the window's pixels holds more than two colours (something
    /// drew in it).
    fn is_painted(&self, window: xlib::Window) -> bool {
        let (_, _, pixels) = self.pixels(window);
        let mut colours: Vec<u32> = pixels.iter().step_by(97).copied().collect();
        colours.sort_unstable();
        colours.dedup();
        colours.len() > 2
    }

    /// Saves the window as `<folder>/<name>.ppm` when screenshots were asked for.
    fn save(&self, window: xlib::Window, name: &str) {
        let Some(folder) = &self.folder else {
            return;
        };
        let (width, height, pixels) = self.pixels(window);
        let mut file = format!("P6\n{width} {height}\n255\n").into_bytes();
        for pixel in pixels {
            file.extend_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8]);
        }
        let path: &Path = &folder.join(format!("{name}.ppm"));
        std::fs::write(path, file).unwrap();
        println!("saved {}", path.display());
    }
}
