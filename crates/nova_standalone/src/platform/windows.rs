//! Windows: a Win32 window built in code (no resource script), with the plugin's editor in
//! its client area, a menu bar with keyboard accelerators, and a 10 ms timer driving
//! [`App::tick`]. Per-monitor DPI aware (v2): sizes are physical pixels, the editor's
//! `GuiSizeUnit::PLATFORM` on Windows.
//!
//! The UI thread is a single-threaded COM apartment (`OleInitialize`), which WebView2 and
//! the file dialogs need. Modal loops (menus, dialogs, a window being dragged) keep
//! dispatching the timer, so the app is borrowed with `try_borrow_mut` and a tick that
//! finds it busy is skipped, as on macOS.

mod app_menus;
#[cfg(not(feature = "webview-settings"))]
mod settings_menus;
#[cfg(feature = "webview-settings")]
mod settings_window;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ::windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use ::windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
    MONITORINFO, MonitorFromRect, MonitorFromWindow,
};
use ::windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use ::windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetConsoleWindow, GetStdHandle, STD_OUTPUT_HANDLE,
};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use ::windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
#[cfg(feature = "webview-settings")]
use ::windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_COMMA;
use ::windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use ::windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    ACCEL, AppendMenuW, CW_USEDEFAULT, CheckMenuItem, CreateAcceleratorTableW, CreateMenu,
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyAcceleratorTable, DestroyWindow,
    DispatchMessageW, FCONTROL, FSHIFT, FVIRTKEY, GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetMenu,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, HACCEL, HMENU, IDC_ARROW, IDI_APPLICATION,
    IsIconic, KillTimer, LoadCursorW, LoadIconW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
    MENU_ITEM_FLAGS, MESSAGEBOX_STYLE, MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, MSG, MessageBoxW, PostQuitMessage, RegisterClassExW, SIZE_MINIMIZED, SW_SHOW,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateAcceleratorW, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED,
    WM_INITMENUPOPUP, WM_KEYDOWN, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_THICKFRAME,
};
use ::windows::core::{HSTRING, PCWSTR, w};

use nova_plugin_api::{GuiSize, HostWindow};

use super::STATE_EXTENSION;
use crate::app::{App, EMPTY_SIZE, TICK};
use crate::menu::{AppMenu, MenuAction, MenuOutcome};
use crate::presets::PRESET_EXTENSION;
use crate::settings::WindowFrame;
#[cfg(not(feature = "webview-settings"))]
use crate::settings_menu::SettingsMenu;

const TIMER_ID: usize = 1;

/// Menu and accelerator command IDs.
const LOAD_STATE: u16 = 1;
const SAVE_STATE: u16 = 2;
const RESET_STATE: u16 = 3;
const EXIT: u16 = 4;
#[cfg(feature = "webview-settings")]
const SETTINGS: u16 = 5;
const MUTE_INPUT: u16 = 6;
const PLAY_STOP: u16 = 7;
const REWIND: u16 = 8;
const ABOUT: u16 = 9;
const LOOP: u16 = 10;
const RECORD: u16 = 11;

/// The main window's style: resizable only when the editor is.
const FIXED_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);
const RESIZABLE_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(FIXED_STYLE.0 | WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0);

thread_local! {
    /// The app, on the UI thread. Callbacks borrow it with `try_borrow_mut` and skip when
    /// it's busy: a plugin call or a dialog can run a nested message loop.
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static MAIN_WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
    static ACCELERATORS: Cell<Option<HACCEL>> = const { Cell::new(None) };
    static AUDIO_MENU: Cell<Option<HMENU>> = const { Cell::new(None) };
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

/// Before the plugin loads (`platform::init_main_thread`).
pub(super) fn init_main_thread() {
    // Per-monitor v2 (Windows 10 1703 and later) without a manifest, before any window
    // exists; older systems keep the system-aware default.
    // SAFETY: the context is one of the system's predefined values; the call changes a
    // process-wide setting and takes no pointers.
    let awareness =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if let Err(error) = awareness {
        log::info!(
            "per-monitor DPI awareness unavailable ({error}); the window is system-DPI aware"
        );
    }
    // SAFETY: the UI thread joins a single-threaded apartment once, undone in `run`.
    if let Err(error) = unsafe { OleInitialize(None) } {
        log::error!("COM didn't start on the UI thread ({error}); the editor and dialogs may fail");
    }
    attach_parent_console();
}

/// A console-subsystem build has its own console. A windows-subsystem build started from a
/// terminal attaches to the terminal's, so `--report-param` and `--list-audio-devices`
/// print there; one started with redirected output (a test harness's pipe) keeps it.
fn attach_parent_console() {
    // SAFETY: queries of this process's console and standard handles.
    let (has_console, has_stdout) = unsafe {
        (
            !GetConsoleWindow().is_invalid(),
            GetStdHandle(STD_OUTPUT_HANDLE)
                .is_ok_and(|handle| !handle.is_invalid() && !handle.0.is_null()),
        )
    };
    if !has_console && !has_stdout {
        // SAFETY: attaches to the parent's console, if it has one; fails harmlessly if not.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

pub(crate) fn run(mut app: App) -> ExitCode {
    super::install_quit_signals();
    let name = app.descriptor.name;
    let menus = app.app_menus();
    let window = match create_main_window(
        name,
        app.settings.mute_input,
        app.takes_audio_input(),
        &menus,
    ) {
        Ok(window) => window,
        Err(error) => {
            crate::console::error(format_args!("the window didn't open: {error}"));
            log::error!("the window didn't open: {error}");
            app.shutdown();
            return ExitCode::FAILURE;
        }
    };

    MAIN_WINDOW.with(|slot| slot.set(Some(window)));
    app.start();
    let size = HostWindow::win32(window.0).and_then(|parent| app.open_editor(parent));
    if app.editor_can_resize() {
        set_style(window, RESIZABLE_STYLE);
    }
    let frame = app.settings.window;
    APP.with(|slot| *slot.borrow_mut() = Some(app));
    set_client_size(window, size.unwrap_or(EMPTY_SIZE));
    place(window, frame);

    let accelerators = accelerators();
    ACCELERATORS.with(|slot| slot.set(accelerators));
    // SAFETY: the window this thread made; its procedure handles WM_TIMER.
    unsafe {
        SetTimer(Some(window), TIMER_ID, TICK.as_millis() as u32, None);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
    }

    let mut message = MSG::default();
    // SAFETY: the standard loop over this thread's queue; the accelerator table lives
    // until after it.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let translated = accelerators
                .is_some_and(|table| TranslateAcceleratorW(window, table, &message) != 0);
            if !translated {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if let Some(table) = accelerators {
            let _ = DestroyAcceleratorTable(table);
        }
    }
    // Normally done as the window closed; this covers a WM_QUIT from elsewhere.
    if let Some(mut app) = APP.with(|slot| slot.borrow_mut().take()) {
        app.shutdown();
    }
    // SAFETY: balances `OleInitialize` in `init_main_thread`, after every COM object of
    // this thread (the editor's and settings' WebViews, the dialogs) is gone.
    unsafe { OleUninitialize() };
    ExitCode::SUCCESS
}

fn create_main_window(
    name: &str,
    muted: bool,
    takes_input: bool,
    menus: &[AppMenu],
) -> Result<HWND, String> {
    let class = w!("NovaStandaloneWindow");
    register_class(class, main_procedure)?;
    let menu = build_menu(name, muted, takes_input, menus)
        .map_err(|error| format!("the menus: {error}"))?;
    // SAFETY: a registered class, a title and a menu the window then owns.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            &HSTRING::from(name),
            FIXED_STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            EMPTY_SIZE.width as i32,
            EMPTY_SIZE.height as i32,
            None,
            Some(menu),
            GetModuleHandleW(None).ok().map(Into::into),
            None,
        )
    }
    .map_err(|error| error.to_string())
}

/// Registers a window class of this module (once per name; again is harmless).
fn register_class(
    name: PCWSTR,
    procedure: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> Result<(), String> {
    // SAFETY: a complete class description with a static name and procedure.
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|error| error.to_string())?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            // The program's own icon, resource 1, which `nova build` writes from
            // plugin.toml's `icon`; else the system's.
            hIcon: LoadIconW(
                Some(instance.into()),
                PCWSTR(std::ptr::without_provenance(1)),
            )
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // The system colour index plus one, as WNDCLASS takes it.
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _),
            lpszClassName: name,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!(
                "registering the window class failed ({:?})",
                GetLastError()
            ));
        }
    }
    Ok(())
}

fn build_menu(
    name: &str,
    muted: bool,
    takes_input: bool,
    menus: &[AppMenu],
) -> ::windows::core::Result<HMENU> {
    let item = |menu: HMENU, flags: MENU_ITEM_FLAGS, id: u16, text: &str| {
        // SAFETY: a menu this function made and a null-terminated title.
        unsafe { AppendMenuW(menu, flags, usize::from(id), &HSTRING::from(text)) }
    };
    let separator = |menu: HMENU| {
        // SAFETY: a menu this function made.
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }
    };
    // SAFETY: fresh menus, each attached to the bar (which the window then owns).
    unsafe {
        let bar = CreateMenu()?;
        let file = CreatePopupMenu()?;
        item(file, MF_STRING, LOAD_STATE, "&Load State…\tCtrl+O")?;
        item(file, MF_STRING, SAVE_STATE, "&Save State As…\tCtrl+Shift+S")?;
        item(file, MF_STRING, RESET_STATE, "&Reset State")?;
        separator(file)?;
        item(file, MF_STRING, EXIT, "E&xit\tAlt+F4")?;
        AppendMenuW(bar, MF_POPUP, file.0 as usize, w!("&File"))?;
        for &kind in AppMenu::BAR.iter().filter(|kind| menus.contains(kind)) {
            app_menus::append(bar, kind)?;
        }

        let audio = CreatePopupMenu()?;
        #[cfg(feature = "webview-settings")]
        item(audio, MF_STRING, SETTINGS, "Audio/MIDI &Settings…\tCtrl+,")?;
        #[cfg(not(feature = "webview-settings"))]
        settings_menus::append(audio, &SettingsMenu::DEVICE_MENUS)?;
        if takes_input {
            let checked = if muted { MF_CHECKED } else { MF_UNCHECKED };
            item(audio, MF_STRING | checked, MUTE_INPUT, "&Mute Input")?;
        }
        let port_menus: Vec<AppMenu> = AppMenu::AUDIO
            .into_iter()
            .filter(|kind| menus.contains(kind))
            .collect();
        if !port_menus.is_empty() {
            separator(audio)?;
            for kind in port_menus {
                app_menus::append(audio, kind)?;
            }
        }
        separator(audio)?;
        item(audio, MF_STRING, PLAY_STOP, "&Play/Stop")?;
        item(audio, MF_STRING, REWIND, "&Rewind to Start")?;
        item(audio, MF_STRING, LOOP, "&Loop")?;
        item(audio, MF_STRING, RECORD, "Re&cord")?;
        #[cfg(not(feature = "webview-settings"))]
        settings_menus::append(audio, &SettingsMenu::TRANSPORT_MENUS)?;
        AppendMenuW(bar, MF_POPUP, audio.0 as usize, w!("&Audio"))?;
        AUDIO_MENU.with(|slot| slot.set(Some(audio)));

        let help = CreatePopupMenu()?;
        item(help, MF_STRING, ABOUT, &format!("&About {name}"))?;
        AppendMenuW(bar, MF_POPUP, help.0 as usize, w!("&Help"))?;
        Ok(bar)
    }
}

/// The menus' shortcuts. Alt+F4 is the system's.
fn accelerators() -> Option<HACCEL> {
    let control = FCONTROL | FVIRTKEY;
    let entries = [
        ACCEL {
            fVirt: control,
            key: u16::from(b'O'),
            cmd: LOAD_STATE,
        },
        ACCEL {
            fVirt: control | FSHIFT,
            key: u16::from(b'S'),
            cmd: SAVE_STATE,
        },
        #[cfg(feature = "webview-settings")]
        ACCEL {
            fVirt: control,
            key: VK_OEM_COMMA.0,
            cmd: SETTINGS,
        },
    ];
    // SAFETY: a complete table, destroyed after the message loop.
    unsafe { CreateAcceleratorTableW(&entries) }
        .map_err(|error| log::warn!("no keyboard shortcuts: {error}"))
        .ok()
}

/// Runs an accelerator for a key a WebView forwarded to one of the app's windows (its
/// keyboard routing sends accelerators to the parent); `true` when it was one.
fn forwarded_accelerator(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    let Some(table) = ACCELERATORS.with(Cell::get) else {
        return false;
    };
    let Some(main) = main_window() else {
        return false;
    };
    let message = MSG {
        hwnd: window,
        message,
        wParam: wparam,
        lParam: lparam,
        ..Default::default()
    };
    // SAFETY: the app's table and a complete key message; commands go to the main window.
    unsafe { TranslateAcceleratorW(main, table, &message) != 0 }
}

fn main_window() -> Option<HWND> {
    MAIN_WINDOW.with(Cell::get)
}

unsafe extern "system" fn main_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMAND => {
            command(window, (wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_ID => {
            tick(window);
            LRESULT(0)
        }
        WM_INITMENUPOPUP => {
            menu_opening(HMENU(wparam.0 as *mut std::ffi::c_void));
            LRESULT(0)
        }
        WM_SIZE => {
            if wparam.0 as u32 != SIZE_MINIMIZED {
                let size = GuiSize {
                    width: (lparam.0 & 0xFFFF) as u32,
                    height: ((lparam.0 >> 16) & 0xFFFF) as u32,
                };
                resized(window, size);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // The new DPI is in wparam's low word (96 is 100%). The editor takes its scale
            // first, so the resize the suggested rectangle brings finds it at that scale.
            let scale = f64::from((wparam.0 & 0xFFFF) as u16) / 96.0;
            with_app(|app| app.editor_scale_changed(scale));
            // SAFETY: WM_DPICHANGED's lparam is the suggested window rectangle.
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            move_to(window, suggested);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN if forwarded_accelerator(window, message, wparam, lparam) => {
            LRESULT(0)
        }
        WM_CLOSE => {
            quit(window);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: the default handling of this window's message.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// A menu is about to open: a settings menu or one that follows the plugin lists what is
/// there now, and the Audio menu ticks the switches the plugin can change too.
fn menu_opening(menu: HMENU) {
    #[cfg(not(feature = "webview-settings"))]
    if let Some(kind) = settings_menus::kind(menu) {
        if let Some(view) = with_app(App::settings_view) {
            settings_menus::fill(kind, menu, &view);
        }
        return;
    }
    if let Some(kind) = app_menus::kind(menu) {
        if let Some(entries) = with_app(|app| app.menu_entries(kind)) {
            app_menus::fill(kind, menu, entries);
        }
        return;
    }
    if AUDIO_MENU.with(Cell::get) == Some(menu)
        && let Some(states) = with_app(|app| {
            [
                (LOOP, app.transport.is_looping()),
                (RECORD, app.transport.is_recording()),
                (MUTE_INPUT, app.settings.mute_input),
            ]
        })
    {
        for (id, on) in states {
            let state = if on { MF_CHECKED } else { MF_UNCHECKED };
            // SAFETY: the Audio menu; an ID it doesn't hold (Mute Input) changes nothing.
            unsafe { CheckMenuItem(menu, u32::from(id), (MF_BYCOMMAND | state).0) };
        }
    }
}

/// Does what an item of a menu that follows the plugin, or of a context menu, says.
fn perform(window: HWND, action: MenuAction) {
    match with_app(|app| app.perform_menu_action(action)) {
        Some(MenuOutcome::Done) => {}
        Some(MenuOutcome::Failed(title, text)) => {
            message_box(window, title, &text, MB_ICONERROR);
        }
        Some(MenuOutcome::ChoosePresetFile(folder)) => save_preset(window, folder.as_deref()),
        None => message_box(window, "Nothing was done", super::APP_BUSY, MB_ICONERROR),
    }
}

/// Presets > Save Preset As: asks for a file, in the plugin's preset folder.
fn save_preset(window: HWND, folder: Option<&Path>) {
    if let Some(folder) = folder {
        // The folder is made for the first preset saved into it.
        let _ = std::fs::create_dir_all(folder);
    }
    let file = FileKind {
        label: "Preset",
        extension: PRESET_EXTENSION,
    };
    let name = format!("Preset.{PRESET_EXTENSION}");
    let path = match choose_file(window, file, Some(&name), folder) {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(error) => {
            message_box(window, "The preset wasn't saved", &error, MB_ICONERROR);
            return;
        }
    };
    let saved = with_app(|app| app.save_user_preset(&path));
    let error = match saved {
        Some(Ok(())) => return,
        Some(Err(error)) => error,
        None => super::APP_BUSY.to_string(),
    };
    message_box(window, "The preset wasn't saved", &error, MB_ICONERROR);
}

fn tick(window: HWND) {
    if super::quit_requested() || QUIT_PENDING.with(Cell::get) {
        quit(window);
        return;
    }
    let outcome = with_app(App::tick).unwrap_or_default();
    #[cfg(feature = "webview-settings")]
    settings_window::poll();
    if let Some(size) = outcome.resize {
        set_client_size(window, size);
        with_app(|app| app.editor_resized(size));
    }
    if let Some(popup) = outcome.popup
        && let Some(action) = app_menus::popup(window, popup.entries, popup.x, popup.y)
    {
        perform(window, action);
    }
}

/// The user resized the window: the editor takes the size, or the window snaps to the
/// one it takes.
fn resized(window: HWND, size: GuiSize) {
    let taken = with_app(|app| app.editor_resized(size)).flatten();
    if let Some(taken) = taken
        && taken != size
    {
        set_client_size(window, taken);
    }
}

fn command(window: HWND, id: u16) {
    match id {
        LOAD_STATE => load_state(window),
        SAVE_STATE => save_state(window),
        RESET_STATE => {
            if let Some(Err(error)) = with_app(|app| app.reset_plugin_state()) {
                message_box(window, "The state wasn't reset", &error, MB_ICONERROR);
            }
        }
        EXIT => quit(window),
        #[cfg(feature = "webview-settings")]
        SETTINGS => settings_window::show(),
        MUTE_INPUT => {
            let muted = with_app(|app| {
                let mute = !app.settings.mute_input;
                app.set_mute_input(mute);
                mute
            });
            if let (Some(muted), Some(menu)) = (muted, AUDIO_MENU.with(Cell::get)) {
                let state = if muted { MF_CHECKED } else { MF_UNCHECKED };
                // SAFETY: the Audio menu, which holds the item.
                unsafe { CheckMenuItem(menu, u32::from(MUTE_INPUT), (MF_BYCOMMAND | state).0) };
            }
        }
        PLAY_STOP => {
            with_app(|app| app.transport.set_playing(!app.transport.is_playing()));
        }
        REWIND => {
            with_app(|app| app.transport.rewind());
        }
        LOOP => {
            with_app(|app| app.transport.set_looping(!app.transport.is_looping()));
        }
        RECORD => {
            with_app(|app| app.transport.set_recording(!app.transport.is_recording()));
        }
        ABOUT => {
            let about = with_app(|app| {
                let descriptor = &app.descriptor;
                (
                    format!("About {}", descriptor.name),
                    format!(
                        "{} {}\n{}\n\nMade with Freqlab Nova.",
                        descriptor.name, descriptor.version, descriptor.vendor
                    ),
                )
            });
            if let Some((title, text)) = about {
                message_box(window, &title, &text, MB_ICONINFORMATION);
            }
        }
        _ => {
            #[cfg(not(feature = "webview-settings"))]
            if let Some(action) = settings_menus::chosen(id) {
                with_app(|app| app.apply_settings_action(action));
                return;
            }
            if let Some(action) = app_menus::chosen(id) {
                perform(window, action);
            }
        }
    }
}

fn load_state(window: HWND) {
    let path = match choose_file(window, STATE_FILE, None, None) {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(error) => {
            message_box(window, "The state didn't load", &error, MB_ICONERROR);
            return;
        }
    };
    let loaded =
        super::load_state_file(&path, |bytes| with_app(|app| app.load_plugin_state(bytes)));
    if let Err(notice) = loaded {
        show_state_notice(window, &notice);
    }
}

fn show_state_notice(window: HWND, notice: &super::StateNotice) {
    let icon = match notice {
        super::StateNotice::NothingToSave => MB_ICONINFORMATION,
        super::StateNotice::NotLoaded(_) | super::StateNotice::NotSaved(_) => MB_ICONERROR,
    };
    message_box(window, notice.title(), notice.text(), icon);
}

fn save_state(window: HWND) {
    let Some((name, state)) = with_app(|app| (app.descriptor.name, app.plugin_state())) else {
        return;
    };
    let state = match super::state_to_save(state) {
        Ok(state) => state,
        Err(notice) => {
            show_state_notice(window, &notice);
            return;
        }
    };
    let path = match choose_file(
        window,
        STATE_FILE,
        Some(&format!("{name}.{STATE_EXTENSION}")),
        None,
    ) {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(error) => {
            message_box(window, "The state wasn't saved", &error, MB_ICONERROR);
            return;
        }
    };
    if let Err(notice) = super::save_state_file(&path, &state) {
        show_state_notice(window, &notice);
    }
}

/// A kind of file the dialogs offer.
#[derive(Clone, Copy)]
struct FileKind {
    label: &'static str,
    extension: &'static str,
}

const STATE_FILE: FileKind = FileKind {
    label: "Plugin state",
    extension: STATE_EXTENSION,
};

/// The common file dialog for `kind` files: an open dialog, or a save dialog suggesting
/// `save_as`, starting in `folder` when given. `None` when cancelled.
fn choose_file(
    owner: HWND,
    kind: FileKind,
    save_as: Option<&str>,
    folder: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let class = if save_as.is_some() {
        &FileSaveDialog
    } else {
        &FileOpenDialog
    };
    let filter_name = HSTRING::from(format!("{} (*.{})", kind.label, kind.extension));
    let filter_spec = HSTRING::from(format!("*.{}", kind.extension));
    let filters = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(filter_name.as_ptr()),
        pszSpec: PCWSTR(filter_spec.as_ptr()),
    }];
    // SAFETY: the shell's dialog in this STA thread; the filter strings outlive the call
    // that copies them, and the result's path is freed once.
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)
            .map_err(|error| error.to_string())?;
        dialog
            .SetFileTypes(&filters)
            .map_err(|error| error.to_string())?;
        dialog
            .SetDefaultExtension(&HSTRING::from(kind.extension))
            .map_err(|error| error.to_string())?;
        if let Some(folder) = folder {
            // A folder the shell can't parse leaves the dialog where it would start.
            let item: ::windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(&HSTRING::from(folder.as_os_str()), None);
            if let Ok(item) = item {
                let _ = dialog.SetFolder(&item);
            }
        }
        if let Some(name) = save_as {
            dialog
                .SetFileName(&HSTRING::from(name))
                .map_err(|error| error.to_string())?;
        }
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(error) => return Err(error.to_string()),
        }
        let path = dialog
            .GetResult()
            .and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH))
            .map_err(|error| error.to_string())?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(|text| Some(PathBuf::from(text)))
            .map_err(|error| error.to_string())
    }
}

fn message_box(owner: HWND, title: &str, text: &str, icon: MESSAGEBOX_STYLE) {
    // SAFETY: an owner window of this thread and null-terminated strings.
    unsafe {
        MessageBoxW(
            Some(owner),
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_OK | icon,
        )
    };
}

/// Saves the window's frame, shuts the app down once and closes the window. Waits for
/// the next tick when the app is busy (a dialog is open).
fn quit(window: HWND) {
    let app = APP.with(|slot| match slot.try_borrow_mut() {
        Ok(mut app) => Ok(app.take()),
        Err(_) => Err(()),
    });
    let Ok(app) = app else {
        QUIT_PENDING.with(|pending| pending.set(true));
        return;
    };
    QUIT_PENDING.with(|pending| pending.set(false));
    #[cfg(feature = "webview-settings")]
    settings_window::close();
    if let Some(mut app) = app {
        if let Some(frame) = window_frame(window) {
            app.settings.window = Some(frame);
        }
        app.shutdown();
    }
    // SAFETY: the main window, destroyed once (its WM_DESTROY ends the loop).
    unsafe {
        let _ = KillTimer(Some(window), TIMER_ID);
        if let Err(error) = DestroyWindow(window) {
            log::error!("closing the window failed: {error}");
        }
    }
}

/// The window's outer frame in screen pixels, unless it's minimised (then the saved one
/// stays).
fn window_frame(window: HWND) -> Option<WindowFrame> {
    let mut rect = RECT::default();
    // SAFETY: a window of this thread and an out rectangle.
    unsafe {
        if IsIconic(window).as_bool() || GetWindowRect(window, &mut rect).is_err() {
            return None;
        }
    }
    Some(WindowFrame {
        x: f64::from(rect.left),
        y: f64::from(rect.top),
        width: f64::from(rect.right - rect.left),
        height: f64::from(rect.bottom - rect.top),
    })
}

/// Puts the window where it was last time, if that's still on a screen; else centres it
/// on the screen it's on.
fn place(window: HWND, frame: Option<WindowFrame>) {
    let mut rect = RECT::default();
    // SAFETY: a window of this thread and an out rectangle.
    if unsafe { GetWindowRect(window, &mut rect) }.is_err() {
        return;
    }
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    let saved = frame.map(|frame| RECT {
        left: frame.x as i32,
        top: frame.y as i32,
        right: frame.x as i32 + width,
        bottom: frame.y as i32 + height,
    });
    // SAFETY: monitor queries with valid rectangles and window.
    let on_screen = saved
        .filter(|saved| unsafe { !MonitorFromRect(saved, MONITOR_DEFAULTTONULL).is_invalid() });
    let (x, y) = match on_screen {
        Some(saved) => (saved.left, saved.top),
        None => {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: the window's monitor and an out structure of the given size.
            if !unsafe {
                GetMonitorInfoW(
                    MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
                    &mut info,
                )
            }
            .as_bool()
            {
                return;
            }
            let work = info.rcWork;
            (
                work.left + (work.right - work.left - width) / 2,
                work.top + (work.bottom - work.top - height) / 2,
            )
        }
    };
    // SAFETY: a window of this thread.
    let _ = unsafe {
        SetWindowPos(
            window,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

fn set_style(window: HWND, style: WINDOW_STYLE) {
    // SAFETY: a window of this thread; SWP_FRAMECHANGED applies the new frame.
    unsafe {
        SetWindowLongPtrW(window, GWL_STYLE, style.0 as isize);
        let _ = SetWindowPos(
            window,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Sizes the window so its client area is `size` pixels, at the window's DPI, its menu
/// bar included.
fn set_client_size(window: HWND, size: GuiSize) {
    // SAFETY: queries and a resize of a window of this thread.
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(window, GWL_STYLE) as u32);
        let ex_style = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        let has_menu = !GetMenu(window).is_invalid();
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: size.width as i32,
            bottom: size.height as i32,
        };
        if AdjustWindowRectExForDpi(
            &mut rect,
            style,
            has_menu,
            ex_style,
            GetDpiForWindow(window),
        )
        .is_err()
        {
            return;
        }
        let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let _ = SetWindowPos(window, None, 0, 0, width, height, flags);
        // A menu bar that wraps onto two lines is taller than AdjustWindowRect assumes:
        // correct by what the client area came out as.
        let mut client = RECT::default();
        if GetClientRect(window, &mut client).is_ok() {
            let short = size.height as i32 - (client.bottom - client.top);
            let narrow = size.width as i32 - (client.right - client.left);
            if short != 0 || narrow != 0 {
                let _ = SetWindowPos(window, None, 0, 0, width + narrow, height + short, flags);
            }
        }
    }
}

/// Moves and sizes the window to `rect` (WM_DPICHANGED's suggestion).
fn move_to(window: HWND, rect: RECT) {
    // SAFETY: a window of this thread.
    let _ = unsafe {
        SetWindowPos(
            window,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}
