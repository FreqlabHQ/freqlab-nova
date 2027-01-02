//! The C ABI against its header, and a C editor (written in Rust) driven through it.

use std::cell::RefCell;
use std::ffi::CStr;
use std::num::NonZeroU64;

use nova_plugin_api::{HostWindow, OutputEvent, OutputEventList, OutputEvents};

use super::*;
use crate::Message;

const HEADER: &str = include_str!("../../../include/nova_editor.h");

/// The value the header gives `name` (`NAME = 3,`, `NAME = 1u << 2,` or `#define NAME 1u`).
fn header_value(name: &str) -> u32 {
    let value = HEADER
        .lines()
        .map(|line| line.split("/*").next().unwrap_or_default().trim())
        .find_map(|line| {
            line.strip_prefix(&format!("{name} ="))
                .or_else(|| line.strip_prefix(&format!("#define {name} ")))
        })
        .unwrap_or_else(|| panic!("{name} isn't in nova_editor.h"))
        .trim()
        .trim_end_matches(',');
    let number = |text: &str| -> u32 {
        text.trim()
            .trim_end_matches('u')
            .parse()
            .unwrap_or_else(|_| panic!("{name}: {value}"))
    };
    match value.split_once("<<") {
        Some((base, shift)) => number(base) << number(shift),
        None => number(value),
    }
}

#[test]
fn the_constants_match_the_header() {
    assert_eq!(header_value("NOVA_EDITOR_ABI_VERSION"), ABI_VERSION);
    for (name, value) in [
        ("NOVA_WINDOW_COCOA", WINDOW_COCOA),
        ("NOVA_WINDOW_WIN32", WINDOW_WIN32),
        ("NOVA_WINDOW_X11", WINDOW_X11),
        ("NOVA_WINDOW_UIKIT", WINDOW_UIKIT),
        ("NOVA_PARAM_FLOAT", PARAM_FLOAT),
        ("NOVA_PARAM_INT", PARAM_INT),
        ("NOVA_PARAM_BOOL", PARAM_BOOL),
        ("NOVA_PARAM_CHOICE", PARAM_CHOICE),
        ("NOVA_LOG_ERROR", 1),
        ("NOVA_LOG_WARN", 2),
        ("NOVA_LOG_INFO", 3),
        ("NOVA_LOG_DEBUG", 4),
        ("NOVA_PARAM_READONLY", PARAM_READONLY),
        ("NOVA_PARAM_AUTOMATABLE", PARAM_AUTOMATABLE),
        ("NOVA_PARAM_HIDDEN", PARAM_HIDDEN),
        ("NOVA_PARAM_BYPASS", PARAM_BYPASS),
        ("NOVA_PARAM_INVERTED", PARAM_INVERTED),
    ] {
        assert_eq!(header_value(name), value, "{name}");
    }
    for format in [
        crate::PluginFormat::Clap,
        crate::PluginFormat::Vst3,
        crate::PluginFormat::Au,
        crate::PluginFormat::Aax,
        crate::PluginFormat::Standalone,
        crate::PluginFormat::Web,
        crate::PluginFormat::Offline,
    ] {
        let name = format!("NOVA_FORMAT_{}", format.as_str().to_uppercase());
        assert_eq!(header_value(&name), u32::from(format.to_u8()), "{name}");
    }
}

#[test]
fn the_header_hashes_message_names_as_rust_does() {
    // The header's loop, in Rust: the same constants as `nova_params::fnv1a_32`.
    assert!(HEADER.contains("0x811c9dc5u") && HEADER.contains("0x01000193u"));
    assert_eq!(crate::message_tag("level"), nova_params::fnv1a_32("level"));
}

/// A C editor written in Rust: records what Nova calls, and drives the host from
/// `create` as a real editor would.
struct Fake {
    calls: RefCell<Vec<String>>,
}

#[repr(C)]
struct FakeWindow {
    table: NovaEditorWindow,
    host: HostPtr,
    fake: &'static Fake,
}

fn fake(editor: *const NovaEditor) -> &'static Fake {
    // SAFETY: the tests' editors point `editor_data` at a leaked `Fake`.
    unsafe { &*(*editor).editor_data.cast::<Fake>() }
}

unsafe extern "C" fn create(
    editor: *const NovaEditor,
    parent: *const NovaParentWindow,
    size: NovaSize,
    scale: f64,
    host: HostPtr,
) -> WindowPtr {
    let fake = fake(editor);
    // SAFETY: Nova's parent and host, valid for the call.
    let (parent, table) = unsafe { (&*parent, &*host) };
    fake.calls.borrow_mut().push(format!(
        "create api={} window={} size={}x{} scale={scale}",
        parent.api, parent.x11_window, size.width, size.height
    ));
    // SAFETY: the host's own functions with the host.
    unsafe {
        (table.begin_edit)(host, 0);
        let applied = (table.set_param_normalized)(host, 0, 0.75);
        (table.end_edit)(host, 0);
        fake.calls.borrow_mut().push(format!(
            "applied {applied} now {}",
            (table.param_value)(host, 0)
        ));
    }
    Box::into_raw(Box::new(FakeWindow {
        table: NovaEditorWindow {
            struct_size: size_of::<NovaEditorWindow>() as u32,
            window_data: std::ptr::null_mut(),
            resized: Some(resized),
            idle: Some(idle),
            shown: None,
            hidden: None,
            destroy: Some(destroy),
        },
        host,
        fake,
    }))
    .cast_const()
    .cast()
}

fn window<'a>(window: WindowPtr) -> &'a FakeWindow {
    // SAFETY: the tests' windows are `FakeWindow`s, table first.
    unsafe { &*window.cast::<FakeWindow>() }
}

unsafe extern "C" fn resized(this: WindowPtr, size: NovaSize, scale: f64) {
    let this = window(this);
    this.fake.calls.borrow_mut().push(format!(
        "resized {}x{} scale={scale}",
        size.width, size.height
    ));
}

unsafe extern "C" fn idle(this: WindowPtr) {
    let this = window(this);
    // The host still answers while the window is open.
    // SAFETY: the host Nova gave `create`, valid until `destroy`.
    let count = unsafe { ((*this.host).param_count)(this.host) };
    this.fake.calls.borrow_mut().push(format!("idle {count}"));
}

unsafe extern "C" fn destroy(this: WindowPtr) {
    // SAFETY: made by `create` with Box::into_raw; destroyed once.
    let this = unsafe { Box::from_raw(this.cast::<FakeWindow>().cast_mut()) };
    this.fake.calls.borrow_mut().push("destroy".into());
}

fn editor(abi_version: u32, struct_size: usize) -> (&'static NovaEditor, &'static Fake) {
    let fake: &'static Fake = Box::leak(Box::new(Fake {
        calls: RefCell::new(Vec::new()),
    }));
    let editor = Box::leak(Box::new(NovaEditor {
        struct_size: struct_size as u32,
        abi_version,
        editor_data: (fake as *const Fake).cast_mut().cast(),
        create: Some(create),
    }));
    (editor, fake)
}

struct Gestures(Vec<char>);
impl OutputEventList for Gestures {
    fn try_push(&mut self, event: OutputEvent<'_>) -> bool {
        self.0.push(match event {
            OutputEvent::ParamGestureBegin(_) => 'b',
            OutputEvent::ParamValue(_) => 'v',
            OutputEvent::ParamGestureEnd(_) => 'e',
            other => panic!("unexpected {other:?}"),
        });
        true
    }
}

#[test]
fn an_editor_built_for_another_version_or_incomplete_is_refused() {
    // SAFETY: null, or the tests' leaked editors.
    unsafe {
        assert!(CEditor::from_raw(std::ptr::null()).is_none());
        assert!(CEditor::from_raw(editor(2, size_of::<NovaEditor>()).0).is_none());
        assert!(CEditor::from_raw(editor(ABI_VERSION, 8).0).is_none());
        let (incomplete, _) = editor(ABI_VERSION, size_of::<NovaEditor>());
        let incomplete = Box::leak(Box::new(NovaEditor {
            create: None,
            ..std::ptr::read(incomplete)
        }));
        assert!(CEditor::from_raw(incomplete).is_none());
        assert!(CEditor::from_raw(editor(ABI_VERSION, size_of::<NovaEditor>()).0).is_some());
    }
}

#[test]
fn a_c_editor_opens_edits_through_the_host_and_is_destroyed_once() {
    let (shared, context) = super::super::tests::context();
    let (raw, fake) = editor(ABI_VERSION, size_of::<NovaEditor>());
    // SAFETY: the tests' editor follows the header.
    let editor = unsafe { CEditor::from_raw(raw) }.unwrap();
    let parent = ParentWindow::try_from(HostWindow::X11 {
        window: NonZeroU64::new(42).unwrap(),
    })
    .unwrap();
    let mut window = editor
        .open(parent, LogicalSize::new(320.0, 220.0), 1.5, context)
        .unwrap();
    window.resized(LogicalSize::new(400.0, 300.0), 2.0);
    window.idle();
    window.shown();
    drop(window);

    let expected_value = shared.info.params[0].denormalize(0.75);
    assert_eq!(
        *fake.calls.borrow(),
        [
            "create api=3 window=42 size=320x220 scale=1.5".to_string(),
            format!("applied {expected_value} now {expected_value}"),
            "resized 400x300 scale=2".into(),
            format!("idle {}", shared.info.params.len()),
            "destroy".into(),
        ]
    );
    let mut gestures = Gestures(Vec::new());
    shared
        .gestures
        .drain(&mut OutputEvents::from_list(&mut gestures));
    assert_eq!(gestures.0, ['b', 'v', 'e'], "one host gesture");
}

#[test]
fn the_host_answers_reads_text_and_json_and_ignores_bad_indices() {
    let (shared, context) = super::super::tests::context();
    let block = HostHandle::new(context.clone());
    let host = block.as_ptr();
    // SAFETY: the handle's own table, alive while `block` is.
    let table = unsafe { &*host };
    // SAFETY: the host's functions with its own host, and buffers of the sizes given.
    unsafe {
        assert_eq!((table.param_count)(host), 1);
        let mut info = NovaParamInfo {
            struct_size: size_of::<NovaParamInfo>() as u32,
            ..std::mem::zeroed()
        };
        assert!((table.param_info)(host, 0, &mut info));
        assert_eq!(CStr::from_ptr(info.name).to_str(), Ok("Gain"));
        assert_eq!(CStr::from_ptr(info.key).to_str(), Ok("gain"));
        assert_eq!(
            (info.id, info.kind, info.min, info.max),
            (shared.info.params[0].id, 0, 0.0, 2.0)
        );
        assert_eq!(info.flags & PARAM_AUTOMATABLE, PARAM_AUTOMATABLE);
        info.struct_size = 8;
        assert!(
            !(table.param_info)(host, 0, &mut info),
            "too small for version 1"
        );

        // Text, truncated as snprintf does, with the full length returned.
        let text = context.format_param(0, 0.5);
        let mut buffer = [0 as c_char; 64];
        assert_eq!(
            (table.format_param)(host, 0, 0.5, buffer.as_mut_ptr(), 64),
            text.len()
        );
        assert_eq!(CStr::from_ptr(buffer.as_ptr()).to_str(), Ok(text.as_str()));
        let mut short = [0x7f as c_char; 3];
        assert_eq!(
            (table.format_param)(host, 0, 0.5, short.as_mut_ptr(), 3),
            text.len()
        );
        assert_eq!(
            CStr::from_ptr(short.as_ptr()).to_bytes(),
            &text.as_bytes()[..2]
        );
        let mut plain = 0.0;
        assert!((table.parse_param)(host, 0, c"1.25".as_ptr(), &mut plain));
        assert_eq!(plain, 1.25);
        assert!(!(table.parse_param)(host, 0, c"loud".as_ptr(), &mut plain));

        // JSON in and out; anything but an object is refused.
        assert!((table.set_data)(host, c"{\"pattern\":[1,2]}".as_ptr()));
        assert!(!(table.set_data)(host, c"[1,2]".as_ptr()));
        let length = (table.data)(host, std::ptr::null_mut(), 0);
        let mut json = vec![0 as c_char; length + 1];
        (table.data)(host, json.as_mut_ptr(), json.len());
        assert_eq!(
            CStr::from_ptr(json.as_ptr()).to_str(),
            Ok("{\"pattern\":[1,2]}")
        );
        assert!((table.set_editor_state)(host, c"{\"tab\":2}".as_ptr()));
        assert_eq!(context.editor_state(), serde_json::json!({ "tab": 2 }));

        // Messages both ways.
        let message = NovaMessage {
            tag: crate::message_tag("note"),
            values: [60.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        };
        assert!((table.send_to_dsp)(host, &message));
        assert!(shared.editor.to_editor.push(Message::new(7, &[1.0])));
        let mut tags = Vec::<u32>::new();
        unsafe extern "C" fn received(context: *mut c_void, message: *const NovaMessage) {
            // SAFETY: the test's vector and Nova's message, for the call.
            unsafe { (*context.cast::<Vec<u32>>()).push((*message).tag) };
        }
        (table.drain_messages)(host, (&raw mut tags).cast(), Some(received));
        assert_eq!(tags, [7]);

        // Past the last parameter: nothing happens, nothing panics.
        assert_eq!((table.param_value)(host, 9), 0.0);
        assert_eq!((table.set_param)(host, 9, 1.0), 0.0);
        assert!(!(table.param_info)(host, 9, &mut info));
        assert!(!(table.show_param_menu)(host, 9, 0.0, 0.0));
        assert_eq!(
            (table.format_param)(host, 9, 0.0, buffer.as_mut_ptr(), 64),
            0
        );
        assert_eq!((table.plugin_format)(host), 0, "the test host is CLAP");
        assert!(!(table.request_resize)(
            host,
            NovaSize {
                width: 1.0,
                height: 1.0
            },
            std::ptr::null_mut()
        ));
    }
}

/// What an editor built against a shorter struct hands over: only the leading fields.
#[repr(C)]
struct Short {
    struct_size: u32,
    abi_version: u32,
}

#[test]
fn a_struct_shorter_than_novas_is_refused_by_its_size_alone() {
    let (_shared, context) = super::super::tests::context();
    let block = HostHandle::new(context);
    let short = Short {
        struct_size: size_of::<Short>() as u32,
        abi_version: ABI_VERSION,
    };
    let older = Short {
        struct_size: size_of::<Short>() as u32,
        abi_version: ABI_VERSION + 1,
    };
    let mut info = Short {
        struct_size: size_of::<Short>() as u32,
        abi_version: 0xABCD,
    };
    // SAFETY: each pointer names a live struct that begins with its `struct_size`, which
    // is all the callee may read of one this short.
    unsafe {
        assert!(CEditor::from_raw((&raw const short).cast()).is_none());
        assert!(CEditor::from_raw((&raw const older).cast()).is_none());
        assert!(!((*block.as_ptr()).param_info)(
            block.as_ptr(),
            0,
            (&raw mut info).cast()
        ));
    }
    assert_eq!(info.abi_version, 0xABCD, "nothing was written to it");
}

thread_local! {
    /// The host the last `create_without_destroy` was given.
    static KEPT_HOST: std::cell::Cell<HostPtr> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// An editor whose window can't be destroyed: it keeps the host, as a view left in the
/// parent would.
unsafe extern "C" fn create_without_destroy(
    _: *const NovaEditor,
    _: *const NovaParentWindow,
    _: NovaSize,
    _: f64,
    host: HostPtr,
) -> WindowPtr {
    KEPT_HOST.set(host);
    Box::into_raw(Box::new(NovaEditorWindow {
        struct_size: size_of::<NovaEditorWindow>() as u32,
        window_data: std::ptr::null_mut(),
        resized: None,
        idle: None,
        shown: None,
        hidden: None,
        destroy: None,
    }))
}

#[test]
fn a_window_nova_refuses_keeps_the_host_it_was_given() {
    let (shared, context) = super::super::tests::context();
    let raw = Box::leak(Box::new(NovaEditor {
        struct_size: size_of::<NovaEditor>() as u32,
        abi_version: ABI_VERSION,
        editor_data: std::ptr::null_mut(),
        create: Some(create_without_destroy),
    }));
    // SAFETY: the tests' editor follows the header, but for its window's `destroy`.
    let editor = unsafe { CEditor::from_raw(raw) }.unwrap();
    let parent = ParentWindow::try_from(HostWindow::X11 {
        window: NonZeroU64::new(42).unwrap(),
    })
    .unwrap();
    let error = editor
        .open(parent, LogicalSize::new(320.0, 220.0), 1.0, context)
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "the C editor's window has no destroy function"
    );
    // The window was never destroyed, so its editor may still call the host.
    let host = KEPT_HOST.get();
    // SAFETY: the host given to `create`, kept alive with the window Nova left.
    let count = unsafe { ((*host).param_count)(host) };
    assert_eq!(count as usize, shared.info.params.len());
}

#[test]
fn a_handle_edits_from_another_thread_as_one_host_gesture_and_asks_for_the_menu() {
    let (shared, context) = super::super::tests::context();
    let block = HostHandle::new(context.clone());
    let host = block.as_ptr();
    // SAFETY: the host's own function with its own host.
    let handle = unsafe { ((*host).new_handle)(host) };
    assert!(!handle.is_null());
    // A thread of the editor's own, given the handle's address as a C editor would hand
    // it over; the thread releases the reference it was given.
    let address = handle as usize;
    let (applied, sent) = std::thread::spawn(move || {
        let handle = address as HandlePtr;
        // SAFETY: a live handle, used from another thread as nova_editor.h allows.
        unsafe {
            let table = &*handle;
            (table.begin_edit)(handle, 0);
            let applied = (table.set_param_normalized)(handle, 0, 0.25);
            (table.end_edit)(handle, 0);
            let message = NovaMessage {
                tag: 4,
                values: [0.0; 8],
            };
            let sent = (table.send_to_dsp)(handle, &message);
            (table.request_param_menu)(handle, 0, 10.0, 20.0);
            (table.release)(handle);
            (applied, sent)
        }
    })
    .join()
    .unwrap();

    assert_eq!(context.param(0), applied, "the GUI thread reads the edit");
    assert!(sent);
    assert_eq!(
        shared.editor.to_dsp.pop().map(|message| message.tag),
        Some(4)
    );
    let mut gestures = Gestures(Vec::new());
    shared
        .gestures
        .drain(&mut OutputEvents::from_list(&mut gestures));
    assert_eq!(gestures.0, ['b', 'v', 'e'], "one host gesture");
    let menu = context.inner.gui_requests.take_param_menu();
    assert_eq!(
        menu.map(|menu| (menu.index, menu.x, menu.y)),
        Some((0, 10.0, 20.0)),
        "waiting for the GUI thread's idle tick"
    );
}

#[test]
fn a_handle_outlives_its_editor_and_plugin_until_its_last_release() {
    let (shared, context) = super::super::tests::context();
    let block = HostHandle::new(context.clone());
    let host = block.as_ptr();
    // SAFETY: the host's own functions with its own host; the handle is used, retained
    // and released as nova_editor.h says, and not after its last release.
    unsafe {
        let handle = ((*host).new_handle)(host);
        let table = &*handle;
        (table.retain)(handle);
        assert_eq!(
            (table.param_value)(handle, 9),
            0.0,
            "past the last parameter"
        );
        assert_eq!((table.plugin_format)(handle), 0, "the test host is CLAP");

        // The editor closes: the handle still reads and edits the plugin.
        drop((block, context));
        let count = (table.param_count)(handle);
        assert_eq!(count as usize, shared.info.params.len());
        assert_ne!((table.set_param_normalized)(handle, 0, 1.0), 0.0);
        (table.request_param_menu)(handle, 0, 0.0, 0.0);

        // The plugin goes: reads give 0 and edits go nowhere.
        drop(shared);
        assert_eq!((table.param_value)(handle, 0), 0.0);
        assert_eq!((table.set_param)(handle, 0, 1.0), 0.0);
        assert!(!(table.send_to_dsp)(
            handle,
            &NovaMessage {
                tag: 1,
                values: [0.0; 8]
            }
        ));
        (table.release)(handle);
        (table.release)(handle);
    }
}

#[test]
fn a_null_handle_answers_nothing() {
    let handle: HandlePtr = std::ptr::null();
    let (_shared, context) = super::super::tests::context();
    let block = HostHandle::new(context);
    // SAFETY: a handle from Nova gives the table; every function takes null.
    unsafe {
        let made = ((*block.as_ptr()).new_handle)(block.as_ptr());
        let table = &*made;
        (table.retain)(handle);
        (table.release)(handle);
        assert_eq!((table.param_count)(handle), 0);
        assert_eq!((table.set_param)(handle, 0, 1.0), 0.0);
        (table.request_param_menu)(handle, 0, 0.0, 0.0);
        (table.release)(made);
    }
}

#[test]
fn the_host_reports_a_processor_fault_and_asks_for_the_restart() {
    let (shared, restarts, context) = super::super::tests::context_with_restarts();
    let block = HostHandle::new(context);
    let host = block.as_ptr();
    // SAFETY: the handle's own table, alive while `block` is.
    let table = unsafe { &*host };
    // SAFETY: the host's functions with its own host, and buffers of the sizes given.
    unsafe {
        assert!((table.struct_size as usize) >= size_of::<NovaEditorHost>());
        assert!(!(table.processor_faulted)(host));
        assert_eq!((table.fault_message)(host, std::ptr::null_mut(), 0), 0);
        assert!(!(table.fault_changed)(host));
        assert!(!(table.request_reload)(host));

        shared
            .host
            .fault
            .trip(Some(std::borrow::Cow::Borrowed("index out of bounds")));
        assert!((table.fault_changed)(host));
        assert!(!(table.fault_changed)(host), "one change");
        assert!((table.processor_faulted)(host));
        let text = if cfg!(debug_assertions) {
            "index out of bounds"
        } else {
            ""
        };
        let mut buffer = [0x7f as c_char; 64];
        assert_eq!(
            (table.fault_message)(host, buffer.as_mut_ptr(), buffer.len()),
            text.len()
        );
        assert_eq!(CStr::from_ptr(buffer.as_ptr()).to_str(), Ok(text));
        assert!((table.request_reload)(host));
        assert_eq!(restarts.0.load(std::sync::atomic::Ordering::Relaxed), 1);

        shared.host.fault.clear();
        assert!((table.fault_changed)(host));
        assert!(!(table.processor_faulted)(host));
    }
}

#[test]
fn the_host_gives_novas_own_parameter_menu_as_json() {
    let (_shared, _restarts, context) = super::super::tests::context_with_restarts();
    let block = HostHandle::new(context);
    let host = block.as_ptr();
    // SAFETY: the handle's own table, alive while `block` is.
    let table = unsafe { &*host };
    let menu = |index: u32| {
        let mut buffer = [0 as c_char; 512];
        // SAFETY: the host's function with its own host and a buffer of the size given.
        let length = unsafe { (table.param_menu)(host, index, buffer.as_mut_ptr(), buffer.len()) };
        assert!(length < buffer.len());
        // SAFETY: NUL-terminated by `param_menu`.
        let text = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str().unwrap();
        serde_json::from_str::<serde_json::Value>(text).unwrap()
    };
    assert_eq!(
        menu(0),
        serde_json::json!([
            { "type": "entry", "label": "Enter Value…", "action": "enterValue", "enabled": true, "checked": false },
            { "type": "entry", "label": "Reset to Default", "action": "reset", "enabled": false, "checked": false },
        ])
    );
    assert_eq!(menu(999), serde_json::json!([]), "no such parameter");
    // SAFETY: as above.
    unsafe {
        assert!(!(table.perform_param_menu)(host, 0, 7), "no such item");
        assert!(!(table.perform_param_menu)(host, 999, 7));
    }
}

#[test]
fn the_host_gives_and_asks_for_bus_sets() {
    let (shared, context) = super::super::tests::context_for(&super::super::tests::BUS_SETS);
    let block = HostHandle::new(context);
    let host = block.as_ptr();
    // SAFETY: the handle's own table, alive while `block` is.
    let table = unsafe { &*host };
    let mut buffer = [0 as c_char; 128];
    // SAFETY: the host's function with its own host and a buffer of the size given.
    let length = unsafe { (table.bus_config)(host, buffer.as_mut_ptr(), buffer.len()) };
    assert!(length < buffer.len());
    // SAFETY: NUL-terminated by `bus_config`.
    let text = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str().unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(text).unwrap(),
        serde_json::json!({ "index": 0, "names": ["Stereo", "With side-chain"] })
    );
    // SAFETY: as above.
    unsafe {
        assert!(!(table.request_bus_config)(host, 2));
        assert!((table.request_bus_config)(host, 1));
    }
    assert_eq!(
        shared
            .ports
            .bus_config_request
            .load(std::sync::atomic::Ordering::Acquire),
        2
    );
}
