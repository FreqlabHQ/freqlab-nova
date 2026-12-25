//! macOS: an AppKit app built in code (no xib, so no `ibtool` in the build), with the
//! plugin's editor in the main window's content view, the standard menus, and a 10 ms
//! timer driving [`App::tick`] in every run loop mode (it keeps running while a menu is
//! open or the window is being resized).

use std::cell::{Cell, RefCell};
use std::process::ExitCode;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSControlStateValueOff, NSControlStateValueOn,
    NSEventModifierFlags, NSMenu, NSMenuItem, NSModalResponseOK, NSOpenPanel, NSSavePanel,
    NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes,
    NSSize, NSString, NSTimer,
};

use nova_plugin_api::{GuiSize, HostWindow};

use crate::app::{App, EMPTY_SIZE, TICK};
use crate::settings::WindowFrame;
#[cfg(not(feature = "webview-settings"))]
use crate::settings_menu::SettingsMenu;
#[cfg(not(feature = "webview-settings"))]
use objc2_app_kit::NSMenuDelegate;

use super::STATE_EXTENSION;

thread_local! {
    /// The app, on the main thread. Callbacks borrow it with `try_borrow_mut` and skip when
    /// it's busy: a plugin call can run a nested event loop (a file dialog) whose timers
    /// and menus call back in.
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    static MUTE_ITEM: RefCell<Option<Retained<NSMenuItem>>> = const { RefCell::new(None) };
    /// A quit asked for while the app was busy, retried each tick.
    static QUIT_PENDING: Cell<bool> = const { Cell::new(false) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|app| {
        let mut app = app.try_borrow_mut().ok()?;
        app.as_mut().map(f)
    })
}

/// The settings page's way to the app (`settings_page::AppCall`).
#[cfg(feature = "webview-settings")]
pub(crate) fn app_call(
    f: &mut dyn FnMut(&mut App) -> serde_json::Value,
) -> Option<serde_json::Value> {
    with_app(|app| f(app))
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the methods below match the
    // selectors' signatures.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NovaStandaloneAppDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _app: &NSApplication) -> bool {
            true
        }

        /// A quit while the app is busy (a plugin call running a nested event loop)
        /// waits for it: terminating now would skip the shutdown, and the saves in it.
        ///
        /// Cancelled and asked again from the tick, not put off with `NSTerminateLater`:
        /// AppKit would wait for the reply in a run loop inside this very call, on top of
        /// the plugin call it is waiting for, which then could never return. The cost is
        /// that a logout or shutdown arriving at that moment is cancelled too.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            let busy = APP.with(|app| app.try_borrow_mut().is_err());
            QUIT_PENDING.with(|pending| pending.set(busy));
            if busy {
                NSApplicationTerminateReply::TerminateCancel
            } else {
                NSApplicationTerminateReply::TerminateNow
            }
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            save_window_frame();
            // Free to borrow: `applicationShouldTerminate:` just checked, on this thread.
            let app = APP.with(|app| app.try_borrow_mut().map(|mut app| app.take()));
            match app {
                Ok(Some(mut app)) => app.shutdown(),
                Ok(None) => {}
                Err(_) => log::error!("quitting while the app is busy: nothing is saved"),
            }
        }
    }

    #[cfg(not(feature = "webview-settings"))]
    unsafe impl NSMenuDelegate for Delegate {
        /// A settings menu is about to open: list what is there now.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let Some(kind) = super::settings_menus::kind(menu) else {
                return;
            };
            if let Some(view) = with_app(App::settings_view) {
                super::settings_menus::fill(self.mtm(), kind, menu, self.as_ref(), &view);
            }
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        /// The main window closing quits, even with the settings window still open.
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            let Some(window) = WINDOW.with(|window| window.borrow().clone()) else {
                return;
            };
            let Some(content) = window.contentView() else {
                return;
            };
            let frame = content.frame();
            let size = GuiSize {
                width: frame.size.width.round() as u32,
                height: frame.size.height.round() as u32,
            };
            let taken = with_app(|app| app.editor_resized(size)).flatten();
            if let Some(taken) = taken
                && taken != size
            {
                window.setContentSize(NSSize::new(f64::from(taken.width), f64::from(taken.height)));
            }
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            if super::quit_requested() || QUIT_PENDING.with(Cell::get) {
                NSApplication::sharedApplication(self.mtm()).terminate(None);
                return;
            }
            let outcome = with_app(App::tick).unwrap_or_default();
            #[cfg(feature = "webview-settings")]
            super::settings_window::poll();
            if let Some(size) = outcome.resize {
                WINDOW.with(|window| {
                    if let Some(window) = window.borrow().as_ref() {
                        window.setContentSize(NSSize::new(f64::from(size.width), f64::from(size.height)));
                    }
                });
                with_app(|app| app.editor_resized(size));
            }
        }

        #[cfg(feature = "webview-settings")]
        #[unsafe(method(showSettings:))]
        fn show_settings(&self, _sender: Option<&AnyObject>) {
            super::settings_window::show(self.mtm());
        }

        #[cfg(not(feature = "webview-settings"))]
        #[unsafe(method(chooseSetting:))]
        fn choose_setting(&self, sender: &NSMenuItem) {
            if let Some(action) = super::settings_menus::chosen(sender) {
                with_app(|app| app.apply_settings_action(action));
            }
        }

        #[unsafe(method(loadState:))]
        fn load_state(&self, _sender: Option<&AnyObject>) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setCanChooseDirectories(false);
            panel.setAllowsMultipleSelection(false);
            let types = NSArray::from_retained_slice(&[NSString::from_str(STATE_EXTENSION)]);
            #[expect(
                deprecated,
                reason = "UTType needs another framework; the file type still works"
            )]
            panel.setAllowedFileTypes(Some(&types));
            if panel.runModal() != NSModalResponseOK {
                return;
            }
            let Some(path) = panel.URL().and_then(|url| url.path()) else {
                return;
            };
            let loaded = super::load_state_file(path.to_string().as_ref(), |bytes| {
                with_app(|app| app.load_plugin_state(bytes))
            });
            if let Err(notice) = loaded {
                alert(self.mtm(), notice.title(), notice.text());
            }
        }

        #[unsafe(method(saveState:))]
        fn save_state(&self, _sender: Option<&AnyObject>) {
            let Some((name, state)) = with_app(|app| (app.descriptor.name.to_string(), app.plugin_state())) else {
                return;
            };
            let state = match super::state_to_save(state) {
                Ok(state) => state,
                Err(notice) => {
                    alert(self.mtm(), notice.title(), notice.text());
                    return;
                }
            };
            let panel = NSSavePanel::savePanel(self.mtm());
            panel.setNameFieldStringValue(&NSString::from_str(&format!("{name}.{STATE_EXTENSION}")));
            if panel.runModal() != NSModalResponseOK {
                return;
            }
            let Some(path) = panel.URL().and_then(|url| url.path()) else {
                return;
            };
            if let Err(notice) = super::save_state_file(path.to_string().as_ref(), &state) {
                alert(self.mtm(), notice.title(), notice.text());
            }
        }

        #[unsafe(method(resetState:))]
        fn reset_state(&self, _sender: Option<&AnyObject>) {
            if let Some(Err(error)) = with_app(|app| app.reset_plugin_state()) {
                alert(self.mtm(), "The state wasn't reset", &error);
            }
        }

        #[unsafe(method(togglePlay:))]
        fn toggle_play(&self, _sender: Option<&AnyObject>) {
            with_app(|app| app.transport.set_playing(!app.transport.is_playing()));
        }

        #[unsafe(method(rewind:))]
        fn rewind(&self, _sender: Option<&AnyObject>) {
            with_app(|app| app.transport.rewind());
        }

        #[unsafe(method(toggleMuteInput:))]
        fn toggle_mute_input(&self, _sender: Option<&AnyObject>) {
            let muted = with_app(|app| {
                let mute = !app.settings.mute_input;
                app.set_mute_input(mute);
                mute
            });
            if let Some(muted) = muted {
                update_mute_item(muted);
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }
}

fn update_mute_item(muted: bool) {
    MUTE_ITEM.with(|item| {
        if let Some(item) = item.borrow().as_ref() {
            item.setState(if muted {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
    });
}

fn alert(mtm: MainThreadMarker, title: &str, text: &str) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    alert.runModal();
}

fn save_window_frame() {
    let Some(frame) = WINDOW.with(|window| window.borrow().as_ref().map(|window| window.frame()))
    else {
        return;
    };
    with_app(|app| {
        app.settings.window = Some(WindowFrame {
            x: frame.origin.x,
            y: frame.origin.y,
            width: frame.size.width,
            height: frame.size.height,
        });
    });
}

/// A menu item for `action`, sent to `target` (or up the responder chain when `None`).
pub(super) fn item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
    modifiers: NSEventModifierFlags,
    target: Option<&AnyObject>,
) -> Retained<NSMenuItem> {
    // SAFETY: a title, an action selector the target (or the responder chain) answers,
    // and a key equivalent.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(modifiers);
    // SAFETY: the delegate lives as long as the app.
    unsafe { item.setTarget(target) };
    item
}

fn submenu(
    mtm: MainThreadMarker,
    bar: &NSMenu,
    title: &str,
    items: Vec<Retained<NSMenuItem>>,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for entry in &items {
        menu.addItem(entry);
    }
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&menu));
    bar.addItem(&holder);
    menu
}

fn build_menus(
    mtm: MainThreadMarker,
    delegate: &Delegate,
    name: &str,
    muted: bool,
    takes_input: bool,
) -> Retained<NSMenu> {
    let command = NSEventModifierFlags::Command;
    let none = NSEventModifierFlags::empty();
    let target: &AnyObject = delegate.as_ref();
    let separator = || NSMenuItem::separatorItem(mtm);
    let bar = NSMenu::new(mtm);
    submenu(
        mtm,
        &bar,
        name,
        vec![
            item(
                mtm,
                &format!("About {name}"),
                Some(sel!(orderFrontStandardAboutPanel:)),
                "",
                none,
                None,
            ),
            separator(),
            #[cfg(feature = "webview-settings")]
            item(
                mtm,
                "Settings…",
                Some(sel!(showSettings:)),
                ",",
                command,
                Some(target),
            ),
            #[cfg(feature = "webview-settings")]
            separator(),
            item(
                mtm,
                &format!("Hide {name}"),
                Some(sel!(hide:)),
                "h",
                command,
                None,
            ),
            item(
                mtm,
                "Hide Others",
                Some(sel!(hideOtherApplications:)),
                "h",
                command | NSEventModifierFlags::Option,
                None,
            ),
            item(
                mtm,
                "Show All",
                Some(sel!(unhideAllApplications:)),
                "",
                none,
                None,
            ),
            separator(),
            item(
                mtm,
                &format!("Quit {name}"),
                Some(sel!(terminate:)),
                "q",
                command,
                None,
            ),
        ],
    );
    submenu(
        mtm,
        &bar,
        "File",
        vec![
            item(
                mtm,
                "Load State…",
                Some(sel!(loadState:)),
                "o",
                command,
                Some(target),
            ),
            item(
                mtm,
                "Save State As…",
                Some(sel!(saveState:)),
                "s",
                command | NSEventModifierFlags::Shift,
                Some(target),
            ),
            item(
                mtm,
                "Reset State",
                Some(sel!(resetState:)),
                "",
                none,
                Some(target),
            ),
            separator(),
            item(
                mtm,
                "Close Window",
                Some(sel!(performClose:)),
                "w",
                command,
                None,
            ),
        ],
    );
    // The WebView's text fields take these through the responder chain.
    submenu(
        mtm,
        &bar,
        "Edit",
        vec![
            item(mtm, "Undo", Some(sel!(undo:)), "z", command, None),
            item(
                mtm,
                "Redo",
                Some(sel!(redo:)),
                "z",
                command | NSEventModifierFlags::Shift,
                None,
            ),
            separator(),
            item(mtm, "Cut", Some(sel!(cut:)), "x", command, None),
            item(mtm, "Copy", Some(sel!(copy:)), "c", command, None),
            item(mtm, "Paste", Some(sel!(paste:)), "v", command, None),
            item(
                mtm,
                "Select All",
                Some(sel!(selectAll:)),
                "a",
                command,
                None,
            ),
        ],
    );
    let mute = item(
        mtm,
        "Mute Input",
        Some(sel!(toggleMuteInput:)),
        "",
        none,
        Some(target),
    );
    mute.setState(if muted {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    #[cfg(feature = "webview-settings")]
    let mut audio = vec![item(
        mtm,
        "Audio/MIDI Settings…",
        Some(sel!(showSettings:)),
        "",
        none,
        Some(target),
    )];
    #[cfg(not(feature = "webview-settings"))]
    let mut audio = super::settings_menus::holders(
        mtm,
        &SettingsMenu::DEVICE_MENUS,
        ProtocolObject::from_ref(delegate),
    );
    if takes_input {
        audio.push(mute.clone());
    }
    audio.extend([
        separator(),
        item(
            mtm,
            "Play/Stop",
            Some(sel!(togglePlay:)),
            "",
            none,
            Some(target),
        ),
        item(
            mtm,
            "Rewind to Start",
            Some(sel!(rewind:)),
            "",
            none,
            Some(target),
        ),
    ]);
    #[cfg(not(feature = "webview-settings"))]
    audio.extend(super::settings_menus::holders(
        mtm,
        &SettingsMenu::TRANSPORT_MENUS,
        ProtocolObject::from_ref(delegate),
    ));
    submenu(mtm, &bar, "Audio", audio);
    MUTE_ITEM.with(|slot| *slot.borrow_mut() = Some(mute));
    let window_menu = submenu(
        mtm,
        &bar,
        "Window",
        vec![
            item(
                mtm,
                "Minimize",
                Some(sel!(performMiniaturize:)),
                "m",
                command,
                None,
            ),
            item(mtm, "Zoom", Some(sel!(performZoom:)), "", none, None),
        ],
    );
    NSApplication::sharedApplication(mtm).setWindowsMenu(Some(&window_menu));
    bar
}

pub(crate) fn run(mut app: App) -> ExitCode {
    let Some(mtm) = MainThreadMarker::new() else {
        crate::console::error("the standalone must run on the main thread");
        return ExitCode::FAILURE;
    };
    super::install_quit_signals();
    let ns_app = NSApplication::sharedApplication(mtm);
    ns_app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = Delegate::new(mtm);
    ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let name = app.descriptor.name.to_string();
    ns_app.setMainMenu(Some(&build_menus(
        mtm,
        &delegate,
        &name,
        app.settings.mute_input,
        app.takes_audio_input(),
    )));

    app.start();

    let style =
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
    let initial = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(f64::from(EMPTY_SIZE.width), f64::from(EMPTY_SIZE.height)),
    );
    // SAFETY: a fresh window with a valid frame and style; it isn't released on close, as
    // the thread-local holds it.
    let window = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            initial,
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window
    };
    window.setTitle(&NSString::from_str(&name));
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let parent = window
        .contentView()
        .and_then(|view| HostWindow::cocoa(Retained::as_ptr(&view) as *mut _));
    let size = parent.and_then(|parent| app.open_editor(parent));
    if app.editor_can_resize() {
        window.setStyleMask(style | NSWindowStyleMask::Resizable);
    }
    if let Some(size) = size {
        window.setContentSize(NSSize::new(f64::from(size.width), f64::from(size.height)));
    }
    match app.settings.window {
        Some(frame) => window.setFrameOrigin(NSPoint::new(frame.x, frame.y)),
        None => window.center(),
    }

    APP.with(|slot| *slot.borrow_mut() = Some(app));
    WINDOW.with(|slot| *slot.borrow_mut() = Some(window.clone()));
    window.makeKeyAndOrderFront(None);
    #[expect(
        deprecated,
        reason = "`activate` (macOS 14) needs the app to be frontmost already"
    )]
    ns_app.activateIgnoringOtherApps(true);

    // SAFETY: the delegate answers `tick:`; the run loop keeps the timer.
    unsafe {
        let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            TICK.as_secs_f64(),
            &delegate,
            sel!(tick:),
            None,
            true,
        );
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
    ns_app.run();
    // `terminate:` exits the process after `applicationWillTerminate:`; this is reached
    // only when the run loop is stopped some other way.
    APP.with(|slot| {
        if let Some(mut app) = slot.borrow_mut().take() {
            app.shutdown();
        }
    });
    ExitCode::SUCCESS
}

/// AVFoundation's microphone authorisation, which macOS asks the user for the first time
/// an app opens an input (or when asked here).
mod microphone {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, Bool};
    use objc2_foundation::NSString;

    use crate::settings_view::Microphone;

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeAudio: &'static NSString;
    }

    fn capture_device() -> Option<&'static AnyClass> {
        AnyClass::get(c"AVCaptureDevice")
    }

    /// `AVAuthorizationStatus`.
    pub(crate) fn status() -> Microphone {
        let Some(class) = capture_device() else {
            return Microphone::Granted;
        };
        // SAFETY: a class method taking a media type constant, returning an NSInteger.
        let status: isize =
            unsafe { msg_send![class, authorizationStatusForMediaType: AVMediaTypeAudio] };
        match status {
            0 => Microphone::Undetermined,
            3 => Microphone::Granted,
            _ => Microphone::Denied,
        }
    }

    /// Shows the system's prompt (once; afterwards System Settings decides).
    pub(crate) fn request() {
        let Some(class) = capture_device() else {
            return;
        };
        let done = RcBlock::new(|granted: Bool| {
            log::info!(
                "microphone access {}",
                if granted.as_bool() {
                    "granted"
                } else {
                    "denied"
                }
            );
        });
        // SAFETY: the media type constant and a completion block AVFoundation copies.
        let _: () = unsafe {
            msg_send![class, requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*done]
        };
    }
}

pub(crate) use microphone::{request as request_microphone, status as microphone_status};
