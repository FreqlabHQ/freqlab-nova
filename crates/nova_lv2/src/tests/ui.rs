//! The UI driven as an LV2 host drives it, against the fault-test plugin's recording
//! editor and the recording container: opened with the instance and without it (through
//! the event ports), sized both ways, scaled, and the plugin's edits written back to the
//! host's ports with their gestures, the port shadows waiting for them.

use std::ffi::{CString, c_void};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nova_format_runtime::testing::{EDITED, EditorCall, FakeEditor, Faults};
use nova_lv2_sys::ffi::{Feature, OptionsOption, UridMap};
use nova_lv2_sys::ports::{CONTROL, FIRST_PARAM, NOTIFY};
use nova_lv2_sys::ui::{
    IDLE_INTERFACE, IdleInterface, OPTIONS_ERR_BAD_VALUE, OPTIONS_INTERFACE, OPTIONS_SUCCESS,
    OptionsInterface, RESIZE_INTERFACE, Resize, Touch, UiDescriptor, UiHandle,
};
use nova_lv2_sys::uris;
use nova_plugin_api::{GuiSize, OutputEvent, ParamGestureEvent, ParamValueEvent};

use super::{Host, bytes_of, descriptor, fault_plugin, map, urid};
use crate::editor::bridge;
use crate::ui::container::fake;

/// What the host's side of a UI heard.
#[derive(Debug, Default)]
struct Calls {
    /// Port, protocol and bytes of each `write_function`.
    writes: Vec<(u32, u32, Vec<u8>)>,
    resizes: Vec<(i32, i32)>,
    touches: Vec<(u32, bool)>,
}

unsafe extern "C" fn write(
    controller: *mut c_void,
    port: u32,
    size: u32,
    protocol: u32,
    buffer: *const c_void,
) {
    let calls = unsafe { &mut *controller.cast::<Calls>() };
    let bytes = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), size as usize) };
    calls.writes.push((port, protocol, bytes.to_vec()));
}

unsafe extern "C" fn host_resize(controller: *mut c_void, width: i32, height: i32) -> i32 {
    unsafe { &mut *controller.cast::<Calls>() }
        .resizes
        .push((width, height));
    0
}

unsafe extern "C" fn touch(controller: *mut c_void, port: u32, grabbed: bool) {
    unsafe { &mut *controller.cast::<Calls>() }
        .touches
        .push((port, grabbed));
}

/// A UI of the plugin `plugin` runs, as a host makes one.
struct UiHost {
    descriptor: &'static UiDescriptor,
    handle: UiHandle,
    calls: Box<Calls>,
    widget: *mut c_void,
    _features: Box<(UridMap, Resize, Touch, [OptionsOption; 3], f32, CString)>,
    _list: Vec<Feature>,
    _uris: Vec<CString>,
}

impl UiHost {
    /// The UI of `plugin`, given `instance` as its instance (the plugin's own handle, or
    /// none).
    fn open(plugin: &Host, instance: Option<*mut c_void>) -> Self {
        let entry = plugin.instance().entry;
        let descriptor = unsafe { &*crate::ui::descriptor(entry, 0) };
        let mut calls = Box::<Calls>::default();
        let controller = (&mut *calls as *mut Calls).cast::<c_void>();
        let title = CString::new("Fault (Track 1)").unwrap();
        let mut features = Box::new((
            UridMap {
                handle: std::ptr::null_mut(),
                map,
            },
            Resize {
                handle: controller,
                ui_resize: host_resize,
            },
            Touch {
                handle: controller,
                touch,
            },
            [OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                value_type: 0,
                value: std::ptr::null(),
            }; 3],
            2.0f32,
            title,
        ));
        features.3[0] = OptionsOption {
            context: 0,
            subject: 0,
            key: urid(uris::ui::SCALE_FACTOR),
            size: 4,
            value_type: urid(uris::atom::FLOAT),
            value: (&features.4 as *const f32).cast(),
        };
        features.3[1] = OptionsOption {
            context: 0,
            subject: 0,
            key: urid(uris::ui::WINDOW_TITLE),
            size: features.5.as_bytes_with_nul().len() as u32,
            value_type: urid(uris::atom::STRING),
            value: features.5.as_ptr().cast(),
        };
        let mut given: Vec<(&str, *mut c_void)> = vec![
            (uris::urid::MAP, (&mut features.0 as *mut UridMap).cast()),
            (uris::ui::RESIZE, (&mut features.1 as *mut Resize).cast()),
            (uris::ui::TOUCH, (&mut features.2 as *mut Touch).cast()),
            (uris::options::OPTIONS, features.3.as_mut_ptr().cast()),
            (uris::ui::PARENT, std::ptr::dangling_mut::<u64>().cast()),
        ];
        if let Some(instance) = instance {
            given.push((uris::instance_access::INSTANCE_ACCESS, instance));
        }
        let uris: Vec<CString> = given
            .iter()
            .map(|(uri, _)| CString::new(*uri).unwrap())
            .collect();
        let list: Vec<Feature> = uris
            .iter()
            .zip(&given)
            .map(|(uri, (_, data))| Feature {
                uri: uri.as_ptr(),
                data: *data,
            })
            .collect();
        let mut pointers: Vec<*const Feature> = list.iter().map(|f| f as *const Feature).collect();
        pointers.push(std::ptr::null());
        let plugin_uri = c"urn:nova:fault";
        let mut widget = std::ptr::null_mut();
        let handle = unsafe {
            descriptor.instantiate.unwrap()(
                descriptor,
                plugin_uri.as_ptr(),
                c"/tmp/test.lv2/".as_ptr(),
                write,
                controller,
                &mut widget,
                pointers.as_ptr(),
            )
        };
        Self {
            descriptor,
            handle,
            calls,
            widget,
            _features: features,
            _list: list,
            _uris: uris,
        }
    }

    fn extension<T>(&self, uri: &[u8]) -> &'static T {
        let data = unsafe { self.descriptor.extension_data.unwrap()(uri.as_ptr().cast()) };
        assert!(!data.is_null());
        unsafe { &*data.cast::<T>() }
    }

    fn idle(&self) {
        let idle: &IdleInterface = self.extension(IDLE_INTERFACE);
        assert_eq!(unsafe { (idle.idle)(self.handle) }, 0);
    }

    /// The host sizes the UI through the UI's own `ui:resize`.
    fn resize(&self, width: i32, height: i32) {
        let resize: &Resize = self.extension(RESIZE_INTERFACE);
        assert_eq!(unsafe { (resize.ui_resize)(self.handle, width, height) }, 0);
    }

    fn set_scale(&self, scale: f32) -> u32 {
        let options: &OptionsInterface = self.extension(OPTIONS_INTERFACE);
        let list = [
            OptionsOption {
                context: 0,
                subject: 0,
                key: urid(uris::ui::SCALE_FACTOR),
                size: 4,
                value_type: urid(uris::atom::FLOAT),
                value: (&scale as *const f32).cast(),
            },
            OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                value_type: 0,
                value: std::ptr::null(),
            },
        ];
        unsafe { (options.set)(self.handle, list.as_ptr()) }
    }

    /// Sends the UI an atom the plugin wrote to `notify`.
    fn deliver(&self, kind: u32, body: &[u8]) {
        let mut words = vec![0u64; (8 + body.len()).div_ceil(8)];
        let bytes = &mut bytes_of(&mut words)[..8 + body.len()];
        bytes[..4].copy_from_slice(&(body.len() as u32).to_ne_bytes());
        bytes[4..8].copy_from_slice(&kind.to_ne_bytes());
        bytes[8..].copy_from_slice(body);
        unsafe {
            self.descriptor.port_event.unwrap()(
                self.handle,
                NOTIFY,
                bytes.len() as u32,
                urid(uris::atom::EVENT_TRANSFER),
                words.as_ptr().cast(),
            );
        }
    }

    /// The control values the UI wrote, by port.
    fn values(&self) -> Vec<(u32, f32)> {
        self.calls
            .writes
            .iter()
            .filter(|(_, protocol, bytes)| *protocol == 0 && bytes.len() == 4)
            .map(|(port, _, bytes)| (*port, f32::from_ne_bytes(bytes[..4].try_into().unwrap())))
            .collect()
    }

    /// The bridge messages the UI wrote to `control`, taken out.
    fn take_messages(&mut self) -> Vec<(u32, Vec<u8>)> {
        let transfer = urid(uris::atom::EVENT_TRANSFER);
        let mut taken = Vec::new();
        self.calls.writes.retain(|(port, protocol, bytes)| {
            if *port == CONTROL && *protocol == transfer {
                let size = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as usize;
                let kind = u32::from_ne_bytes(bytes[4..8].try_into().unwrap());
                taken.push((kind, bytes[8..8 + size].to_vec()));
                false
            } else {
                true
            }
        });
        taken
    }
}

impl Drop for UiHost {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { self.descriptor.cleanup.unwrap()(self.handle) };
        }
    }
}

/// The fault plugin with two parameters and a resizable editor, active, every port
/// connected.
fn with_editor() -> (Host, Arc<Faults>) {
    let (entry, faults) = fault_plugin();
    faults.param_count.store(2, Ordering::Relaxed);
    faults.has_editor.store(true, Ordering::Relaxed);
    faults.editor.resizable.store(true, Ordering::Relaxed);
    let mut host = Host::instantiate(descriptor(entry));
    host.connect_all(2);
    host.activate();
    (host, faults)
}

/// Runs the instance's main-thread work until `done`, failing after a few seconds.
fn until(host: &Host, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        host.instance().idle();
        std::thread::sleep(Duration::from_millis(2));
    }
}

const SIZE: GuiSize = FakeEditor::SIZE;

#[test]
fn each_plugin_has_a_ui_named_after_it() {
    let (entry, _faults) = fault_plugin();
    let ui = crate::ui::descriptor(entry, 0);
    assert!(!ui.is_null());
    let plugin = unsafe { std::ffi::CStr::from_ptr(descriptor(entry).uri) };
    let uri = unsafe { std::ffi::CStr::from_ptr((*ui).uri) };
    assert_eq!(
        uri.to_str().unwrap(),
        format!("{}#ui", plugin.to_str().unwrap())
    );
    assert!(crate::ui::descriptor(entry, 1).is_null());
}

#[test]
fn with_the_instance_the_editor_opens_in_the_window_the_ui_made_and_sizes_both_ways() {
    let (plugin, faults) = with_editor();
    let ui = UiHost::open(&plugin, Some(plugin.handle));
    assert!(!ui.handle.is_null());
    let window = fake::last().expect("the UI made its window at once");
    assert_eq!(
        ui.widget,
        Arc::as_ptr(&window).cast_mut().cast(),
        "the widget is that window"
    );
    let editor = &faults.editor;
    assert_eq!(
        &editor.calls()[..4],
        [
            EditorCall::Create,
            EditorCall::SetParent,
            EditorCall::SetSize(SIZE),
            EditorCall::Show
        ]
    );
    let size = (SIZE.width as i32, SIZE.height as i32);
    assert_eq!(ui.calls.resizes, [size], "the host heard the editor's size");
    assert_eq!(window.sizes.lock().last(), Some(&SIZE));

    // The host sizes the UI: the editor and the window follow.
    let asked = GuiSize {
        width: 800,
        height: 500,
    };
    ui.resize(800, 500);
    assert_eq!(editor.calls().last(), Some(&EditorCall::SetSize(asked)));
    assert_eq!(window.sizes.lock().last(), Some(&asked));
    // The host resizes the window itself, as the wrappers do.
    let dragged = GuiSize {
        width: 900,
        height: 600,
    };
    *window.host_size.lock() = Some(dragged);
    ui.idle();
    assert_eq!(editor.calls().last(), Some(&EditorCall::SetSize(dragged)));

    // The plugin asks for a size: the host is asked, then the editor takes it.
    let wanted = GuiSize {
        width: 700,
        height: 450,
    };
    plugin.instance().editor.request_resize(wanted).unwrap();
    ui.idle();
    assert_eq!(ui.calls.resizes.last(), Some(&(700, 450)));
    assert_eq!(window.sizes.lock().last(), Some(&wanted));
    assert_eq!(editor.calls().last(), Some(&EditorCall::SetSize(wanted)));

    // A scale the host sets later reaches the editor; macOS sizes are points, so there
    // it is refused.
    let expected = if nova_format_runtime::host_scale_is_refused() {
        OPTIONS_ERR_BAD_VALUE
    } else {
        OPTIONS_SUCCESS
    };
    assert_eq!(ui.set_scale(1.5), expected);

    drop(ui);
    assert_eq!(editor.calls().last(), Some(&EditorCall::Destroy));
    assert!(
        *window.closed.lock(),
        "the window went with the UI, after the editor"
    );
}

#[test]
fn the_plugins_edits_are_written_back_and_the_stale_port_does_not_undo_them() {
    let (mut plugin, faults) = with_editor();
    let ui = UiHost::open(&plugin, Some(plugin.handle));
    plugin.run(64);
    let received = faults.values_received();

    // The editor sets the first parameter: the host is told, and its port, still at the
    // old value until the host writes it back, isn't taken as a change.
    faults.edit_param.store(1, Ordering::Relaxed);
    plugin.run(64);
    ui.idle();
    let edited = EDITED as f32;
    assert_eq!(ui.values(), [(FIRST_PARAM, edited)]);
    plugin.run(64);
    plugin.run(64);
    assert_eq!(
        faults.values_received(),
        received,
        "the stale port was left alone"
    );
    // The host writes it back: that isn't a change either.
    plugin.set_control(FIRST_PARAM, edited);
    plugin.run(64);
    assert_eq!(faults.values_received(), received);
    // Then the host's own moves count again.
    plugin.set_control(FIRST_PARAM, 0.25);
    plugin.run(64);
    assert_eq!(faults.values_received(), received + 1);

    // Edits made while inactive (the inactive flush) arrive with their gesture.
    plugin.deactivate();
    let id = 2;
    *faults.inactive_flush_out.lock() = vec![
        OutputEvent::ParamGestureBegin(ParamGestureEvent {
            time: 0,
            param_id: id,
        }),
        OutputEvent::ParamValue(ParamValueEvent {
            time: 0,
            param_id: id,
            value: 0.5,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        }),
        OutputEvent::ParamGestureEnd(ParamGestureEvent {
            time: 0,
            param_id: id,
        }),
    ];
    plugin.instance().editor.want_flush();
    until(&plugin, "the inactive flush", || {
        faults.inactive_flush_out.lock().is_empty()
    });
    ui.idle();
    let port = FIRST_PARAM + 1;
    assert_eq!(ui.calls.touches, [(port, true), (port, false)]);
    assert_eq!(ui.values().last(), Some(&(port, 0.5)));
}

#[test]
fn without_the_instance_the_editor_opens_through_the_event_ports() {
    let (mut plugin, faults) = with_editor();
    let mut ui = UiHost::open(&plugin, None);
    assert!(!ui.handle.is_null(), "a UI given no instance is still made");
    let window = fake::last().unwrap();
    let urids = bridge::Urids::new(urid);
    let messages = ui.take_messages();
    let [(kind, body)] = &messages[..] else {
        panic!("{messages:?}")
    };
    let Some(bridge::Message::Open(open)) = bridge::Message::decode(&urids, *kind, body) else {
        panic!("not an Open message")
    };
    assert_eq!(open.window, Arc::as_ptr(&window) as usize as u64);
    assert_eq!(open.process, std::process::id());
    assert_eq!(open.scale, 2.0);
    assert_eq!(open.title.as_str(), "Fault (Track 1)");

    // The host passes what the UI wrote to the plugin's control port, and what the plugin
    // sends on notify to the UI, block by block.
    pass_to_plugin(&mut plugin, &ui, messages);
    until(&plugin, "the editor opened", || {
        faults.editor.calls().contains(&EditorCall::Show)
    });
    // Its size comes back on notify, for the host: at a block after the main thread has
    // the editor's size, which with a main thread of the backend's own can be a later one.
    let to_ui = |plugin: &mut Host, ui: &UiHost| {
        for (_, kind, body) in plugin.notified() {
            ui.deliver(kind, &body);
        }
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while ui.calls.resizes.is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the editor's size"
        );
        plugin.instance().idle();
        plugin.run(64);
        to_ui(&mut plugin, &ui);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(ui.calls.resizes, [(SIZE.width as i32, SIZE.height as i32)]);
    assert_eq!(window.sizes.lock().last(), Some(&SIZE));

    // The host sizes the UI: the size goes to the editor.
    ui.resize(720, 480);
    let resized = ui.take_messages();
    pass_to_plugin(&mut plugin, &ui, resized);
    let asked = GuiSize {
        width: 720,
        height: 480,
    };
    until(&plugin, "the editor resized", || {
        faults.editor.calls().last() == Some(&EditorCall::SetSize(asked))
    });

    // The plugin's edits come to the UI as messages, for the host's ports.
    faults.edit_param.store(1, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(5);
    while ui.values().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the plugin's edit"
        );
        plugin.instance().idle();
        plugin.run(64);
        to_ui(&mut plugin, &ui);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(ui.values(), [(FIRST_PARAM, EDITED as f32)]);

    // The UI goes: the editor closes.
    let handle = std::mem::replace(&mut ui.handle, std::ptr::null_mut());
    unsafe { ui.descriptor.cleanup.unwrap()(handle) };
    let closed = ui.take_messages();
    pass_to_plugin(&mut plugin, &ui, closed);
    until(&plugin, "the editor closed", || {
        faults.editor.calls().last() == Some(&EditorCall::Destroy)
    });
}

/// A handle that isn't one of this binary's instances is not used as one: the UI goes
/// through the ports.
#[test]
fn another_binarys_instance_is_not_taken_for_this_ones() {
    let (plugin, faults) = with_editor();
    let (other, _) = with_editor();
    let mut ui = UiHost::open(&plugin, Some(other.handle));
    assert!(!ui.handle.is_null());
    let urids = bridge::Urids::new(urid);
    let messages = ui.take_messages();
    assert!(
        matches!(
            messages
                .first()
                .and_then(|(kind, body)| bridge::Message::decode(&urids, *kind, body)),
            Some(bridge::Message::Open(_))
        ),
        "{messages:?}"
    );
    assert!(
        faults.editor.calls().is_empty(),
        "no editor opened directly"
    );
}

/// Passes what a UI wrote to the plugin's control port in one block, and what the plugin
/// sent on notify in that block to the UI, as a host does: the answer to a message can
/// come in the block that carried it (the main thread can answer while it runs).
fn pass_to_plugin(plugin: &mut Host, ui: &UiHost, messages: Vec<(u32, Vec<u8>)>) {
    let sent: Vec<(i64, u32, Vec<u8>)> = messages
        .into_iter()
        .map(|(kind, body)| (0, kind, body))
        .collect();
    plugin.send(&sent);
    plugin.run(64);
    plugin.send(&[]);
    for (_, kind, body) in plugin.notified() {
        ui.deliver(kind, &body);
    }
}

/// Runs each plugin's main-thread work and a block, and passes what it sent on `notify` to
/// its own UI, until `done`; fails after five seconds.
fn exchange(
    pairs: &mut [(&mut Host, &UiHost)],
    what: &str,
    done: impl Fn(&[(&mut Host, &UiHost)]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(pairs) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        for (plugin, ui) in pairs.iter_mut() {
            plugin.instance().idle();
            plugin.run(64);
            for (_, kind, body) in plugin.notified() {
                ui.deliver(kind, &body);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Two instances' editors, each reached through its own plugin's ports, open at once: each
/// hears only its own plugin, in size and edits.
#[test]
fn two_bridged_editors_each_get_their_own_size_and_edits() {
    let (mut first, first_faults) = with_editor();
    let (mut second, second_faults) = with_editor();
    let mut first_ui = UiHost::open(&first, None);
    let first_window = fake::last().unwrap();
    let mut second_ui = UiHost::open(&second, None);
    let second_window = fake::last().unwrap();
    assert!(!Arc::ptr_eq(&first_window, &second_window));
    let messages = first_ui.take_messages();
    pass_to_plugin(&mut first, &first_ui, messages);
    let messages = second_ui.take_messages();
    pass_to_plugin(&mut second, &second_ui, messages);
    exchange(
        &mut [(&mut first, &first_ui), (&mut second, &second_ui)],
        "both editors' sizes",
        |pairs| pairs.iter().all(|(_, ui)| !ui.calls.resizes.is_empty()),
    );
    let size = (SIZE.width as i32, SIZE.height as i32);
    assert_eq!(first_ui.calls.resizes, [size]);
    assert_eq!(second_ui.calls.resizes, [size]);
    for faults in [&first_faults, &second_faults] {
        let opened = faults.editor.calls();
        assert_eq!(
            opened
                .iter()
                .filter(|call| **call == EditorCall::Show)
                .count(),
            1,
            "each editor opened once: {opened:?}"
        );
    }

    // Each UI's size goes to its own editor.
    first_ui.resize(720, 480);
    second_ui.resize(500, 300);
    let messages = first_ui.take_messages();
    pass_to_plugin(&mut first, &first_ui, messages);
    let messages = second_ui.take_messages();
    pass_to_plugin(&mut second, &second_ui, messages);
    let sized = |faults: &Faults, width, height| {
        faults.editor.calls().last() == Some(&EditorCall::SetSize(GuiSize { width, height }))
    };
    exchange(
        &mut [(&mut first, &first_ui), (&mut second, &second_ui)],
        "each editor at its own UI's size",
        |_| sized(&first_faults, 720, 480) && sized(&second_faults, 500, 300),
    );

    // Each plugin's edit reaches its own UI only.
    first_faults.edit_param.store(1, Ordering::Relaxed);
    second_faults.edit_param.store(2, Ordering::Relaxed);
    exchange(
        &mut [(&mut first, &first_ui), (&mut second, &second_ui)],
        "each plugin's edit",
        |pairs| pairs.iter().all(|(_, ui)| !ui.values().is_empty()),
    );
    let edited = EDITED as f32;
    assert_eq!(first_ui.values(), [(FIRST_PARAM, edited)]);
    assert_eq!(second_ui.values(), [(FIRST_PARAM + 1, edited)]);
}
