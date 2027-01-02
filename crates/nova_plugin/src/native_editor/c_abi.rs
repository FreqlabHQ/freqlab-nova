//! Native editors written in C, C++ or any language with C linkage: the Rust side of
//! `include/nova_editor.h`, whose comments are the contract (versions, threads, ownership).
//!
//! The editor fills in a [`NovaEditor`]; [`CEditor`] wraps it as an [`Editor`]. Each time
//! the host shows the editor, `create` gets the host's parent and a [`NovaEditorHost`]
//! (function pointers over an [`EditorContext`]) and returns a [`NovaEditorWindow`], which
//! [`CEditor`] drives as an [`EditorWindow`] and destroys when the host closes the editor.
//! For its other threads the editor takes a [`NovaEditorHandle`] from the host: an
//! [`EditorHandle`](super::EditorHandle) behind a reference count.
//!
//! The structs here mirror the header field for field; `examples/native-gain-cpp`'s
//! `abi_layout` test compares their layouts with what a C compiler makes of the header,
//! and `tests` below checks the constants against it.
//! Every function Nova gives the editor catches panics, so none crosses into C.
//!
//! A struct the editor hands over is as long as its own header made it, which its leading
//! `struct_size` says. That is read on its own (`host::struct_size_of`) before a reference to
//! the whole Rust struct is formed, so an editor built against a shorter, older struct is
//! refused without Nova reaching past what the editor allocated.

use std::ffi::{c_char, c_void};
use std::mem::size_of;
use std::ptr::NonNull;

use self::host::{HostHandle, struct_size_of};
use super::{Editor, EditorContext, EditorWindow, LogicalSize, ParentWindow};
use crate::raw_window_handle::{HasWindowHandle, RawWindowHandle};

mod handle;
pub(super) mod host;

/// `NOVA_EDITOR_ABI_VERSION`: the header version this Nova implements.
pub const ABI_VERSION: u32 = 1;

/// `NOVA_WINDOW_COCOA`: [`NovaParentWindow::view`] is an `NSView *`.
pub const WINDOW_COCOA: u32 = 1;
/// `NOVA_WINDOW_WIN32`: [`NovaParentWindow::view`] is an `HWND`.
pub const WINDOW_WIN32: u32 = 2;
/// `NOVA_WINDOW_X11`: [`NovaParentWindow::x11_window`] is the X11 `Window`.
pub const WINDOW_X11: u32 = 3;
/// `NOVA_WINDOW_UIKIT`: [`NovaParentWindow::view`] is a `UIView *`.
pub const WINDOW_UIKIT: u32 = 4;

/// `NOVA_PARAM_FLOAT`: a [`NovaParamInfo::kind`].
pub const PARAM_FLOAT: u32 = 0;
/// `NOVA_PARAM_INT`.
pub const PARAM_INT: u32 = 1;
/// `NOVA_PARAM_BOOL`.
pub const PARAM_BOOL: u32 = 2;
/// `NOVA_PARAM_CHOICE`.
pub const PARAM_CHOICE: u32 = 3;

/// `NOVA_PARAM_READONLY`, a [`NovaParamInfo::flags`] bit: an output the DSP writes.
pub const PARAM_READONLY: u32 = 1 << 0;
/// `NOVA_PARAM_AUTOMATABLE`.
pub const PARAM_AUTOMATABLE: u32 = 1 << 1;
/// `NOVA_PARAM_HIDDEN`.
pub const PARAM_HIDDEN: u32 = 1 << 2;
/// `NOVA_PARAM_BYPASS`.
pub const PARAM_BYPASS: u32 = 1 << 3;
/// `NOVA_PARAM_INVERTED`: controls show the range reversed.
pub const PARAM_INVERTED: u32 = 1 << 4;

/// `nova_size`: logical pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NovaSize {
    /// Logical pixels.
    pub width: f64,
    /// Logical pixels.
    pub height: f64,
}

impl From<LogicalSize<f64>> for NovaSize {
    fn from(size: LogicalSize<f64>) -> Self {
        Self {
            width: size.width,
            height: size.height,
        }
    }
}

impl From<NovaSize> for LogicalSize<f64> {
    fn from(size: NovaSize) -> Self {
        LogicalSize::new(size.width, size.height)
    }
}

/// `nova_parent_window`: the host's window.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NovaParentWindow {
    /// A `WINDOW_*` constant: which of the next two fields holds the window.
    pub api: u32,
    /// The `NSView *`, `HWND` or `UIView *`; null for X11.
    pub view: *mut c_void,
    /// The X11 `Window` ID; 0 for the other APIs.
    pub x11_window: u64,
}

/// `nova_param_info`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NovaParamInfo {
    /// Set by the editor to `sizeof(nova_param_info)` before `param_info` fills the rest.
    pub struct_size: u32,
    /// The stable ID hosts save automation against (params.lock).
    pub id: u32,
    /// plugin.toml's `key`. NUL-terminated UTF-8, valid until `destroy` returns, as the
    /// next three are.
    pub key: *const c_char,
    /// The name hosts show.
    pub name: *const c_char,
    /// The unit shown after the value (`"Hz"`); empty for none.
    pub unit: *const c_char,
    /// The group it is listed under; empty for none.
    pub group: *const c_char,
    /// A `PARAM_FLOAT`, `PARAM_INT`, `PARAM_BOOL` or `PARAM_CHOICE`.
    pub kind: u32,
    /// `PARAM_READONLY` and the other flag bits, ORed.
    pub flags: u32,
    /// The lowest plain value (the parameter's own units).
    pub min: f64,
    /// The highest plain value.
    pub max: f64,
    /// The plain value `reset_param` returns it to.
    pub default_value: f64,
    /// Steps between `min` and `max`; 0 when continuous.
    pub step_count: u32,
    /// Decimals shown in its text.
    pub precision: u32,
}

/// `nova_message`: [`Message`](crate::Message) in C.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NovaMessage {
    /// [`message_tag`](crate::message_tag) of the message's name (`nova_message_tag` in C).
    pub tag: u32,
    /// Up to eight numbers, zero past the ones sent.
    pub values: [f32; 8],
}

type HostPtr = *const NovaEditorHost;

/// `nova_editor_host`: what Nova gives an open editor.
#[repr(C)]
#[derive(Debug)]
pub struct NovaEditorHost {
    /// `sizeof(nova_editor_host)` as Nova was built: functions past it are absent.
    pub struct_size: u32,
    /// [`ABI_VERSION`] as Nova was built.
    pub abi_version: u32,
    /// Nova's own pointer behind the functions; the editor leaves it alone.
    pub host_data: *mut c_void,
    /// How many parameters there are; indices below it are valid in every function here.
    pub param_count: unsafe extern "C" fn(HostPtr) -> u32,
    /// Fills the editor's [`NovaParamInfo`] (its `struct_size` set by the caller); false
    /// for a bad index or a struct too small.
    pub param_info: unsafe extern "C" fn(HostPtr, u32, *mut NovaParamInfo) -> bool,
    /// The current plain value; 0 for a bad index.
    pub param_value: unsafe extern "C" fn(HostPtr, u32) -> f64,
    /// The current value as a 0..=1 control position, its taper applied.
    pub param_normalized: unsafe extern "C" fn(HostPtr, u32) -> f64,
    /// A plain value as the parameter's text, with its unit, into the buffer (truncated,
    /// NUL-terminated). Returns the whole text's length in bytes, as `snprintf` does.
    pub format_param: unsafe extern "C" fn(HostPtr, u32, f64, *mut c_char, usize) -> usize,
    /// Typed text as a plain value, clamped and snapped; false when it doesn't read.
    pub parse_param: unsafe extern "C" fn(HostPtr, u32, *const c_char, *mut f64) -> bool,
    /// Starts a gesture (a drag): the host records what follows as one automation pass
    /// and one undo step, until `end_edit`.
    pub begin_edit: unsafe extern "C" fn(HostPtr, u32),
    /// Sets a plain value inside a gesture; returns the value applied (clamped, snapped).
    pub set_param: unsafe extern "C" fn(HostPtr, u32, f64) -> f64,
    /// As `set_param`, from a 0..=1 control position; returns the plain value applied.
    pub set_param_normalized: unsafe extern "C" fn(HostPtr, u32, f64) -> f64,
    /// Ends the gesture `begin_edit` started.
    pub end_edit: unsafe extern "C" fn(HostPtr, u32),
    /// Sets the default as one whole gesture; returns the plain value applied.
    pub reset_param: unsafe extern "C" fn(HostPtr, u32) -> f64,
    /// Calls the callback, with the context pointer given, for each parameter changed
    /// other than by this editor (automation, a preset, a state load) since the last call:
    /// its index and plain value.
    pub drain_param_changes: unsafe extern "C" fn(
        HostPtr,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut c_void, u32, f64)>,
    ),
    /// Queues a message for `Dsp::message`; false when the queue is full.
    pub send_to_dsp: unsafe extern "C" fn(HostPtr, *const NovaMessage) -> bool,
    /// Calls the callback for each message the DSP sent the editor, in order. The message
    /// pointer is valid for that call only.
    pub drain_messages: unsafe extern "C" fn(
        HostPtr,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut c_void, *const NovaMessage)>,
    ),
    /// The plugin data (a JSON object saved with the session) into the buffer, as
    /// `format_param` copies text.
    pub data: unsafe extern "C" fn(HostPtr, *mut c_char, usize) -> usize,
    /// Replaces the plugin data; false unless the text is a JSON object.
    pub set_data: unsafe extern "C" fn(HostPtr, *const c_char) -> bool,
    /// Whether the plugin data changed other than through this editor since the last call.
    pub data_changed: unsafe extern "C" fn(HostPtr) -> bool,
    /// The editor's own state (a JSON object saved with the session), copied as `data`.
    pub editor_state: unsafe extern "C" fn(HostPtr, *mut c_char, usize) -> usize,
    /// Replaces the editor's state; false unless the text is a JSON object.
    pub set_editor_state: unsafe extern "C" fn(HostPtr, *const c_char) -> bool,
    /// Asks the host for a size (kept within plugin.toml's limits). True when the host
    /// agreed, with the size the editor has now in the out pointer (which may be null);
    /// `resized` follows when it changed, possibly before this returns.
    pub request_resize: unsafe extern "C" fn(HostPtr, NovaSize, *mut NovaSize) -> bool,
    /// Opens the host's menu for a parameter (automation, MIDI learn) at x, y from the
    /// editor's top left, in logical pixels; false when the host has none.
    pub show_param_menu: unsafe extern "C" fn(HostPtr, u32, f64, f64) -> bool,
    /// `NOVA_FORMAT_*`: the format the host loaded the plugin as.
    pub plugin_format: unsafe extern "C" fn(HostPtr) -> u32,
    /// Writes a line to the plugin's log at a `NOVA_LOG_*` level (1 error to 4 debug).
    pub log: unsafe extern "C" fn(HostPtr, u32, *const c_char),
    /// A new [`NovaEditorHandle`] over this editor, holding one reference; null when none
    /// could be made.
    pub new_handle: unsafe extern "C" fn(HostPtr) -> HandlePtr,
    /// Whether the processor stopped after an internal error
    /// ([`EditorContext::fault`](super::EditorContext::fault)). Appended within version 1,
    /// with the three after it.
    pub processor_faulted: unsafe extern "C" fn(HostPtr) -> bool,
    /// The panic's text, copied as `format_param` copies text: debug builds only, while
    /// faulted; empty otherwise.
    pub fault_message: unsafe extern "C" fn(HostPtr, *mut c_char, usize) -> usize,
    /// Whether `processor_faulted` changed since the last call.
    pub fault_changed: unsafe extern "C" fn(HostPtr) -> bool,
    /// While faulted, asks the host to restart the plugin
    /// ([`EditorContext::request_reload`](super::EditorContext::request_reload)).
    pub request_reload: unsafe extern "C" fn(HostPtr) -> bool,
    /// Nova's own menu for a parameter, for when `show_param_menu` returns false
    /// ([`EditorContext::param_menu`](super::EditorContext::param_menu)), as JSON copied as
    /// `format_param` copies text. Appended within version 1, with `perform_param_menu`.
    pub param_menu: unsafe extern "C" fn(HostPtr, u32, *mut c_char, usize) -> usize,
    /// Performs an item of `param_menu` by its numeric action
    /// ([`EditorContext::perform_param_menu`](super::EditorContext::perform_param_menu)).
    pub perform_param_menu: unsafe extern "C" fn(HostPtr, u32, u32) -> bool,
    /// The bus set in use and every set's name, `{"index","names"}`, as JSON copied as
    /// `format_param` copies text. Appended within version 1, with `request_bus_config`.
    pub bus_config: unsafe extern "C" fn(HostPtr, *mut c_char, usize) -> usize,
    /// Asks for a bus set
    /// ([`EditorContext::request_bus_config`](super::EditorContext::request_bus_config)).
    pub request_bus_config: unsafe extern "C" fn(HostPtr, u32) -> bool,
}

type HandlePtr = *const NovaEditorHandle;

/// `nova_editor_handle`: the parameter and message calls of [`NovaEditorHost`] for any
/// thread, reference-counted. It holds the plugin weakly, as
/// [`EditorHandle`](super::EditorHandle) does, so it stays safe to call after the editor
/// closes and the plugin goes.
#[repr(C)]
#[derive(Debug)]
pub struct NovaEditorHandle {
    /// `sizeof(nova_editor_handle)` as Nova was built: functions past it are absent.
    pub struct_size: u32,
    /// Adds a reference.
    pub retain: unsafe extern "C" fn(HandlePtr),
    /// Gives up a reference; the last frees the handle.
    pub release: unsafe extern "C" fn(HandlePtr),
    /// As [`NovaEditorHost::param_count`].
    pub param_count: unsafe extern "C" fn(HandlePtr) -> u32,
    /// As [`NovaEditorHost::param_value`]; 0 once the plugin is gone.
    pub param_value: unsafe extern "C" fn(HandlePtr, u32) -> f64,
    /// As [`NovaEditorHost::param_normalized`]; 0 once the plugin is gone.
    pub param_normalized: unsafe extern "C" fn(HandlePtr, u32) -> f64,
    /// As [`NovaEditorHost::format_param`].
    pub format_param: unsafe extern "C" fn(HandlePtr, u32, f64, *mut c_char, usize) -> usize,
    /// As [`NovaEditorHost::parse_param`].
    pub parse_param: unsafe extern "C" fn(HandlePtr, u32, *const c_char, *mut f64) -> bool,
    /// As [`NovaEditorHost::begin_edit`].
    pub begin_edit: unsafe extern "C" fn(HandlePtr, u32),
    /// As [`NovaEditorHost::set_param`].
    pub set_param: unsafe extern "C" fn(HandlePtr, u32, f64) -> f64,
    /// As [`NovaEditorHost::set_param_normalized`].
    pub set_param_normalized: unsafe extern "C" fn(HandlePtr, u32, f64) -> f64,
    /// As [`NovaEditorHost::end_edit`].
    pub end_edit: unsafe extern "C" fn(HandlePtr, u32),
    /// As [`NovaEditorHost::reset_param`].
    pub reset_param: unsafe extern "C" fn(HandlePtr, u32) -> f64,
    /// As [`NovaEditorHost::drain_param_changes`].
    pub drain_param_changes: unsafe extern "C" fn(
        HandlePtr,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut c_void, u32, f64)>,
    ),
    /// As [`NovaEditorHost::send_to_dsp`].
    pub send_to_dsp: unsafe extern "C" fn(HandlePtr, *const NovaMessage) -> bool,
    /// As [`NovaEditorHost::drain_messages`].
    pub drain_messages: unsafe extern "C" fn(
        HandlePtr,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut c_void, *const NovaMessage)>,
    ),
    /// Asks for the host's parameter menu at x, y; the editor's next idle tick on the GUI
    /// thread opens it
    /// ([`EditorHandle::request_param_menu`](super::EditorHandle::request_param_menu)).
    pub request_param_menu: unsafe extern "C" fn(HandlePtr, u32, f64, f64),
    /// As [`NovaEditorHost::plugin_format`].
    pub plugin_format: unsafe extern "C" fn(HandlePtr) -> u32,
}

type WindowPtr = *const NovaEditorWindow;

/// `nova_editor_window`: an open editor, the editor's to free in `destroy`.
#[repr(C)]
#[derive(Debug)]
pub struct NovaEditorWindow {
    /// Set by the editor to `sizeof(nova_editor_window)`; Nova refuses a smaller window.
    pub struct_size: u32,
    /// The editor's own pointer; Nova never reads it.
    pub window_data: *mut c_void,
    /// Called when the host resized the editor or changed its scale, with the new size
    /// and physical pixels per logical pixel; `None` to skip.
    pub resized: Option<unsafe extern "C" fn(WindowPtr, NovaSize, f64)>,
    /// Called about 30 times a second while visible: drain parameter changes and
    /// messages here. `None` to skip.
    pub idle: Option<unsafe extern "C" fn(WindowPtr)>,
    /// Called when the host shows the editor again after hiding it; `None` to skip.
    pub shown: Option<unsafe extern "C" fn(WindowPtr)>,
    /// Called when the host hides the editor without closing it; `None` to skip.
    pub hidden: Option<unsafe extern "C" fn(WindowPtr)>,
    /// Called exactly once to close the editor: removes the view, releases its resources
    /// and frees the window. Required: `create`'s window is refused without it.
    pub destroy: Option<unsafe extern "C" fn(WindowPtr)>,
}

/// `nova_editor`: the editor, valid while the plugin library is loaded.
#[repr(C)]
#[derive(Debug)]
pub struct NovaEditor {
    /// Set by the editor to `sizeof(nova_editor)`; [`CEditor::from_raw`] refuses a smaller one.
    pub struct_size: u32,
    /// The `NOVA_EDITOR_ABI_VERSION` the editor was built against; must equal [`ABI_VERSION`].
    pub abi_version: u32,
    /// The editor's own pointer; Nova never reads it.
    pub editor_data: *mut c_void,
    /// Opens the editor as a child view of the parent (valid for the call only), at the
    /// size and scale given, with a host valid until `destroy` returns. Called each time the
    /// host shows the editor; returns null when it can't open. Required.
    pub create: Option<
        unsafe extern "C" fn(
            *const NovaEditor,
            *const NovaParentWindow,
            NovaSize,
            f64,
            HostPtr,
        ) -> WindowPtr,
    >,
}

/// A [`NovaEditor`] as an [`Editor`]: return it from `Dsp::editor`.
///
/// ```ignore
/// unsafe extern "C" {
///     fn my_editor() -> *const nova_plugin::native_editor::c_abi::NovaEditor;
/// }
///
/// fn editor() -> Option<Box<dyn nova_plugin::Editor>> {
///     // SAFETY: `my_editor` returns a static `nova_editor` that follows nova_editor.h.
///     let editor = unsafe { nova_plugin::CEditor::from_raw(my_editor()) }?;
///     Some(Box::new(editor))
/// }
/// ```
#[derive(Debug)]
pub struct CEditor {
    /// The C side's struct, valid while the library is loaded ([`CEditor::from_raw`]).
    editor: NonNull<NovaEditor>,
    create: unsafe extern "C" fn(
        *const NovaEditor,
        *const NovaParentWindow,
        NovaSize,
        f64,
        HostPtr,
    ) -> WindowPtr,
}

// SAFETY: the editor's functions are only called on the GUI thread (nova_editor.h's thread
// contract, which `Editor` shares); `CEditor` itself holds no thread-bound state.
unsafe impl Send for CEditor {}
// SAFETY: as above.
unsafe impl Sync for CEditor {}

impl CEditor {
    /// The editor `editor` points at, or `None` (logged) when it is null, built for another
    /// ABI version, too small or has no `create`.
    ///
    /// # Safety
    ///
    /// `editor` is null or points at a `nova_editor` that stays valid while the library is
    /// loaded, and whose functions follow `nova_editor.h`.
    pub unsafe fn from_raw(editor: *const NovaEditor) -> Option<Self> {
        // SAFETY: the caller's promise.
        let Some(struct_size) = (unsafe { struct_size_of(editor) }) else {
            log::error!("native editor: the C editor is null");
            return None;
        };
        // The version follows the size in every version of the struct.
        if struct_size >= 2 * size_of::<u32>() {
            // SAFETY: the struct is at least two `uint32_t` long, as it has just said.
            let abi_version = unsafe { editor.cast::<u32>().add(1).read() };
            if abi_version != ABI_VERSION {
                log::error!(
                    "native editor: the C editor was built for nova_editor.h version {abi_version}, this Nova implements {ABI_VERSION}"
                );
                return None;
            }
        }
        if struct_size < size_of::<NovaEditor>() {
            log::error!(
                "native editor: the C editor's struct_size ({struct_size}) is smaller than nova_editor ({})",
                size_of::<NovaEditor>()
            );
            return None;
        }
        let editor = NonNull::new(editor.cast_mut())?;
        // SAFETY: the caller's promise, for a struct as long as Nova's.
        let Some(create) = (unsafe { editor.as_ref() }).create else {
            log::error!("native editor: the C editor has no create function");
            return None;
        };
        Some(Self { editor, create })
    }
}

impl Editor for CEditor {
    fn open(
        &self,
        parent: ParentWindow,
        size: LogicalSize<f64>,
        scale: f64,
        context: EditorContext,
    ) -> Result<Box<dyn EditorWindow>, Box<dyn std::error::Error>> {
        let parent = parent_window(&parent)?;
        let host = HostHandle::new(context);
        // SAFETY: the editor's `create`, with a parent for the call and a host that lives
        // until the window is destroyed (`CWindow` owns both).
        let window = unsafe {
            (self.create)(
                self.editor.as_ptr(),
                &parent,
                size.into(),
                scale,
                host.as_ptr(),
            )
        };
        // SAFETY: null, or a window the editor keeps valid until `destroy`.
        let (Some(window), Some(struct_size)) = (NonNull::new(window.cast_mut()), unsafe {
            struct_size_of(window)
        }) else {
            return Err("the C editor's create returned NULL (the log may say why)".into());
        };
        // A window Nova can't read whole, or can't destroy, stays as the editor made it:
        // its view may sit in the parent and call the host, so the host is leaked with it.
        let refuse = |host: HostHandle, why: String| {
            host.leak();
            Err(why.into())
        };
        if struct_size < size_of::<NovaEditorWindow>() {
            return refuse(
                host,
                format!(
                    "the C editor's window has struct_size {struct_size}, smaller than nova_editor_window ({})",
                    size_of::<NovaEditorWindow>()
                ),
            );
        }
        // SAFETY: as above, for a window as long as Nova's.
        if unsafe { window.as_ptr().read() }.destroy.is_none() {
            return refuse(host, "the C editor's window has no destroy function".into());
        }
        Ok(Box::new(CWindow {
            window,
            _host: host,
        }))
    }
}

fn parent_window(parent: &ParentWindow) -> Result<NovaParentWindow, Box<dyn std::error::Error>> {
    let raw = parent
        .window_handle()
        .map_err(|error| error.to_string())?
        .as_raw();
    let (api, view, x11_window) = match raw {
        RawWindowHandle::AppKit(handle) => (WINDOW_COCOA, handle.ns_view.as_ptr(), 0),
        RawWindowHandle::UiKit(handle) => (WINDOW_UIKIT, handle.ui_view.as_ptr(), 0),
        RawWindowHandle::Win32(handle) => (WINDOW_WIN32, handle.hwnd.get() as *mut c_void, 0),
        #[allow(
            clippy::useless_conversion,
            reason = "an Xlib window is a `c_ulong`: 64 bits on Linux, 32 on Windows"
        )]
        RawWindowHandle::Xlib(handle) => {
            (WINDOW_X11, std::ptr::null_mut(), u64::from(handle.window))
        }
        RawWindowHandle::Xcb(handle) => (
            WINDOW_X11,
            std::ptr::null_mut(),
            u64::from(handle.window.get()),
        ),
        other => return Err(format!("no C editor window type for {other:?}").into()),
    };
    Ok(NovaParentWindow {
        api,
        view,
        x11_window,
    })
}

/// An open C editor: its window, and the host it was given.
struct CWindow {
    /// The editor's struct, at least as long as Nova's. The editor owns it, may change
    /// it, and frees it in `destroy`, so it is read afresh for each call.
    window: NonNull<NovaEditorWindow>,
    /// The host `window` was given, freed after `Drop` has destroyed the window (fields
    /// drop after it).
    _host: HostHandle,
}

impl CWindow {
    /// The window's function table as it is now.
    fn table(&self) -> NovaEditorWindow {
        // SAFETY: the editor keeps its window valid until `destroy`, which only `Drop`
        // calls, and `open` checked it is as long as Nova's struct.
        unsafe { self.window.as_ptr().read() }
    }
}

impl EditorWindow for CWindow {
    fn resized(&mut self, size: LogicalSize<f64>, scale: f64) {
        if let Some(resized) = self.table().resized {
            // SAFETY: the editor's callback on its own window, on the GUI thread.
            unsafe { resized(self.window.as_ptr(), size.into(), scale) };
        }
    }

    fn idle(&mut self) {
        if let Some(idle) = self.table().idle {
            // SAFETY: as in `resized`.
            unsafe { idle(self.window.as_ptr()) };
        }
    }

    fn shown(&mut self) {
        if let Some(shown) = self.table().shown {
            // SAFETY: as in `resized`.
            unsafe { shown(self.window.as_ptr()) };
        }
    }

    fn hidden(&mut self) {
        if let Some(hidden) = self.table().hidden {
            // SAFETY: as in `resized`.
            unsafe { hidden(self.window.as_ptr()) };
        }
    }
}

impl Drop for CWindow {
    fn drop(&mut self) {
        if let Some(destroy) = self.table().destroy {
            // SAFETY: called once; the editor frees the window and Nova never touches it
            // again. The host it was given is still alive here.
            unsafe { destroy(self.window.as_ptr()) };
        }
    }
}

#[cfg(test)]
mod tests;
