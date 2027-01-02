//! The backend driven through its C entry points as an LV2 host drives it, against the
//! fault-test plugin (`nova_format_runtime::testing`): rendering and faults, unconnected
//! ports, the port shadows around state restores in either order, block splitting, the
//! state chunk, the event output, the restart emulation, and the panic guard on every
//! entry point. `probe` adds the main-thread emulation.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use nova_format_runtime::testing::{FaultEntry, Faults, MARK};
use nova_lv2_sys::atom::{SequenceWriter, events, prepare_output, push_property, start_object};
use nova_lv2_sys::ffi::{
    Descriptor, Feature, Handle, OptionsOption, STATE_INTERFACE, STATE_POD_PORTABLE, STATE_SUCCESS,
    StateInterface, UridMap,
};
use nova_lv2_sys::ports::{CONTROL, ENABLED, FIRST_PARAM, FREE_WHEELING, LATENCY, NOTIFY};
use nova_lv2_sys::uris;
use nova_plugin_api::HostState;

use crate::Lv2Entry;
use crate::instance::{Instance, RENDER_OFFLINE};

mod probe;
mod ui;

/// The host's URID table, shared by every test in the process.
static URIDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn urid(uri: &str) -> u32 {
    let mut urids = URIDS.lock().unwrap();
    if let Some(index) = urids.iter().position(|known| known == uri) {
        return index as u32 + 1;
    }
    urids.push(uri.to_owned());
    urids.len() as u32
}

unsafe extern "C" fn map(_handle: *mut c_void, uri: *const c_char) -> u32 {
    urid(unsafe { CStr::from_ptr(uri) }.to_str().unwrap())
}

const FRAMES: usize = 256;
const MAX_BLOCK: i32 = 64;

/// What a host keeps for one instance: its features, and the buffers its ports are
/// connected to.
pub(super) struct Host {
    pub(super) descriptor: &'static Descriptor,
    pub(super) handle: Handle,
    pub(super) inputs: [Vec<f32>; 2],
    pub(super) outputs: [Vec<f32>; 2],
    pub(super) controls: HashMap<u32, Box<f32>>,
    pub(super) control_atoms: Vec<u64>,
    pub(super) notify: Vec<u64>,
    _features: Box<Features>,
}

struct Features {
    _map: Box<UridMap>,
    _options: Box<[OptionsOption; 2]>,
    _max_block: Box<i32>,
    _uris: [CString; 2],
    _list: [Feature; 2],
    pointers: [*const Feature; 3],
}

/// The entry's descriptor, as `lv2_descriptor(0)` gives it.
pub(super) fn descriptor(entry: &'static Lv2Entry) -> &'static Descriptor {
    let descriptor = crate::entry::descriptor(entry, 0);
    assert!(crate::entry::descriptor(entry, 1).is_null());
    unsafe { &*descriptor }
}

fn fault_plugin() -> (&'static Lv2Entry, Arc<Faults>) {
    let (entry, faults) = FaultEntry::leak();
    (Box::leak(Box::new(Lv2Entry::new(entry))), faults)
}

impl Host {
    /// An instance of `descriptor` at 48 kHz, its maximum block [`MAX_BLOCK`], every port
    /// left unconnected.
    pub(super) fn instantiate(descriptor: &'static Descriptor) -> Self {
        let max_block = Box::new(MAX_BLOCK);
        let options = Box::new([
            OptionsOption {
                context: 0,
                subject: 0,
                key: urid(uris::buf_size::MAX_BLOCK_LENGTH),
                size: 4,
                value_type: urid(uris::atom::INT),
                value: (&*max_block as *const i32).cast(),
            },
            OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                value_type: 0,
                value: std::ptr::null(),
            },
        ]);
        let mut map = Box::new(UridMap {
            handle: std::ptr::null_mut(),
            map,
        });
        let feature_uris = [
            CString::new(uris::urid::MAP).unwrap(),
            CString::new(uris::options::OPTIONS).unwrap(),
        ];
        let list = [
            Feature {
                uri: feature_uris[0].as_ptr(),
                data: (&mut *map as *mut UridMap).cast(),
            },
            Feature {
                uri: feature_uris[1].as_ptr(),
                data: options.as_ptr().cast_mut().cast(),
            },
        ];
        let mut features = Box::new(Features {
            _map: map,
            _options: options,
            _max_block: max_block,
            _uris: feature_uris,
            _list: list,
            pointers: [std::ptr::null(); 3],
        });
        features.pointers = [&features._list[0], &features._list[1], std::ptr::null()];
        let handle = unsafe {
            descriptor.instantiate.unwrap()(
                descriptor,
                48_000.0,
                c"/tmp/test.lv2/".as_ptr(),
                features.pointers.as_ptr(),
            )
        };
        assert!(!handle.is_null());
        Self {
            descriptor,
            handle,
            inputs: [vec![1.0; FRAMES], vec![1.0; FRAMES]],
            outputs: [vec![0.0; FRAMES], vec![0.0; FRAMES]],
            controls: HashMap::new(),
            control_atoms: vec![0; 1024],
            notify: vec![0; 1024],
            _features: features,
        }
    }

    pub(super) fn instance(&self) -> &Instance {
        unsafe { &*self.handle.cast::<Instance>() }
    }

    pub(super) fn connect(&mut self, port: u32, data: *mut c_void) {
        unsafe { self.descriptor.connect_port.unwrap()(self.handle, port, data) };
    }

    /// Connects the fault plugin's stereo audio, its event ports and the fixed controls.
    fn connect_all(&mut self, params: u32) {
        let audio = FIRST_PARAM + params;
        for channel in 0..2 {
            let input = self.inputs[channel].as_mut_ptr().cast();
            let output = self.outputs[channel].as_mut_ptr().cast();
            self.connect(audio + channel as u32, input);
            self.connect(audio + 2 + channel as u32, output);
        }
        let control = self.control_atoms.as_mut_ptr().cast();
        self.connect(CONTROL, control);
        let notify = self.notify.as_mut_ptr().cast();
        self.connect(NOTIFY, notify);
        for port in [LATENCY, ENABLED, FREE_WHEELING]
            .into_iter()
            .chain(FIRST_PARAM..audio)
        {
            self.set_control(port, if port == ENABLED { 1.0 } else { 0.0 });
        }
    }

    /// Sets a control port, connecting it first.
    pub(super) fn set_control(&mut self, port: u32, value: f32) {
        let slot = self.controls.entry(port).or_insert_with(|| Box::new(0.0));
        **slot = value;
        let pointer = (&mut **slot as *mut f32).cast();
        self.connect(port, pointer);
    }

    pub(super) fn control(&self, port: u32) -> f32 {
        *self.controls[&port]
    }

    pub(super) fn activate(&self) {
        unsafe { self.descriptor.activate.unwrap()(self.handle) };
    }

    pub(super) fn deactivate(&self) {
        unsafe { self.descriptor.deactivate.unwrap()(self.handle) };
    }

    /// One `run` of `frames`, with an empty event input (unless `control_atoms` was
    /// filled) and the event output readied.
    pub(super) fn run(&mut self, frames: u32) {
        prepare_output(bytes_of(&mut self.notify), urid(uris::atom::CHUNK));
        for output in &mut self.outputs {
            output.fill(0.0);
        }
        unsafe { self.descriptor.run.unwrap()(self.handle, frames) };
    }

    /// The events the plugin wrote to `notify`.
    pub(super) fn notified(&mut self) -> Vec<(i64, u32, Vec<u8>)> {
        events(bytes_of(&mut self.notify), urid(uris::atom::SEQUENCE))
            .map(|(time, kind, body)| (time, kind, body.to_vec()))
            .collect()
    }

    /// Writes an event input sequence.
    fn send(&mut self, events: &[(i64, u32, Vec<u8>)]) {
        let mut writer = SequenceWriter::new(
            bytes_of(&mut self.control_atoms),
            urid(uris::atom::SEQUENCE),
        )
        .unwrap();
        for (time, kind, body) in events {
            assert!(writer.push(*time, *kind, body));
        }
    }

    fn state(&self) -> &'static StateInterface {
        let data =
            unsafe { self.descriptor.extension_data.unwrap()(STATE_INTERFACE.as_ptr().cast()) };
        assert!(!data.is_null());
        unsafe { &*data.cast::<StateInterface>() }
    }

    /// The plugin's saved properties: key, type, flags and bytes.
    fn save(&self) -> Vec<(u32, u32, u32, Vec<u8>)> {
        unsafe extern "C" fn store(
            handle: *mut c_void,
            key: u32,
            value: *const c_void,
            size: usize,
            kind: u32,
            flags: u32,
        ) -> u32 {
            let stored = unsafe { &mut *handle.cast::<Vec<(u32, u32, u32, Vec<u8>)>>() };
            let bytes = unsafe { std::slice::from_raw_parts(value.cast::<u8>(), size) };
            stored.push((key, kind, flags, bytes.to_vec()));
            STATE_SUCCESS
        }
        let mut stored: Vec<(u32, u32, u32, Vec<u8>)> = Vec::new();
        let status = unsafe {
            self.state().save.unwrap()(
                self.handle,
                store,
                (&mut stored as *mut Vec<(u32, u32, u32, Vec<u8>)>).cast(),
                STATE_POD_PORTABLE,
                std::ptr::null(),
            )
        };
        assert_eq!(status, STATE_SUCCESS);
        stored
    }

    /// Restores `properties` (key, type, bytes), as a host's retrieve function offers them.
    fn restore(&self, properties: &[(u32, u32, Vec<u8>)]) -> u32 {
        unsafe extern "C" fn retrieve(
            handle: *mut c_void,
            key: u32,
            size: *mut usize,
            kind: *mut u32,
            flags: *mut u32,
        ) -> *const c_void {
            let properties = unsafe { &*handle.cast::<Vec<(u32, u32, Vec<u8>)>>() };
            match properties.iter().find(|(known, _, _)| *known == key) {
                Some((_, property_kind, bytes)) => unsafe {
                    *size = bytes.len();
                    *kind = *property_kind;
                    *flags = STATE_POD_PORTABLE;
                    bytes.as_ptr().cast()
                },
                None => std::ptr::null(),
            }
        }
        let properties = properties.to_vec();
        unsafe {
            self.state().restore.unwrap()(
                self.handle,
                retrieve,
                (&properties as *const Vec<(u32, u32, Vec<u8>)>)
                    .cast_mut()
                    .cast(),
                0,
                std::ptr::null(),
            )
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        unsafe { self.descriptor.cleanup.unwrap()(self.handle) };
    }
}

fn bytes_of(words: &mut [u64]) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), words.len() * 8) }
}

/// The fault plugin with `params` parameters, active, every port connected.
fn running(params: u32) -> (Host, Arc<Faults>) {
    let (entry, faults) = fault_plugin();
    faults.param_count.store(params, Ordering::Relaxed);
    let mut host = Host::instantiate(descriptor(entry));
    host.connect_all(params);
    host.activate();
    (host, faults)
}

fn all(samples: &[f32], value: f32) -> bool {
    samples.iter().all(|sample| *sample == value)
}

#[test]
fn a_block_is_rendered_and_a_panic_leaves_it_silent_until_the_next_activation() {
    let (mut host, faults) = running(0);
    host.run(FRAMES as u32);
    assert!(all(&host.outputs[0], MARK) && all(&host.outputs[1], MARK));
    faults.panic_in_process.store(true, Ordering::Relaxed);
    host.run(FRAMES as u32);
    assert!(all(&host.outputs[0], 0.0) && all(&host.outputs[1], 0.0));
    faults.panic_in_process.store(false, Ordering::Relaxed);
    host.run(FRAMES as u32);
    assert!(all(&host.outputs[0], 0.0), "latched until reactivated");
    host.deactivate();
    host.activate();
    host.run(FRAMES as u32);
    assert!(all(&host.outputs[0], MARK));
    assert_eq!(host.control(LATENCY), 0.0);
}

#[test]
fn any_port_may_be_unconnected() {
    let (entry, faults) = fault_plugin();
    faults.param_count.store(2, Ordering::Relaxed);
    let mut host = Host::instantiate(descriptor(entry));
    host.activate();
    // Nothing connected at all, as a latency run may leave it.
    host.run(FRAMES as u32);
    assert_eq!(
        faults.process_calls(),
        4,
        "rendered into scratch, in pieces"
    );
    // One output channel: it gets the block; the inputs read silence.
    let output = host.outputs[1].as_mut_ptr().cast();
    host.connect(FIRST_PARAM + 2 + 3, output);
    host.run(FRAMES as u32);
    assert!(all(&host.outputs[1], MARK));
    // Disconnected again between runs.
    host.connect(FIRST_PARAM + 2 + 3, std::ptr::null_mut());
    host.run(FRAMES as u32);
    assert!(
        all(&host.outputs[1], 0.0),
        "the host's buffer is left alone"
    );
    assert_eq!(faults.values_received(), 0);
}

#[test]
fn blocks_longer_than_the_maximum_and_positions_inside_one_split_it() {
    let (mut host, faults) = running(0);
    host.run(200);
    assert_eq!(faults.process_calls(), 4, "64, 64, 64 and 8 frames");
    // A transport position 10 frames in splits the first piece there.
    let mut body = Vec::new();
    start_object(&mut body, urid(uris::time::POSITION));
    push_property(
        &mut body,
        urid(uris::time::SPEED),
        urid(uris::atom::FLOAT),
        &1.0f32.to_ne_bytes(),
    );
    host.send(&[(10, urid(uris::atom::BLANK), body)]);
    host.run(64);
    assert_eq!(faults.process_calls(), 6);
    // A run of no frames is a parameter flush.
    host.send(&[]);
    host.run(0);
    assert_eq!(faults.flush_calls(), 1);
}

#[test]
fn a_port_the_host_moves_is_one_change_and_an_unmoved_one_none() {
    let (mut host, faults) = running(2);
    host.run(64);
    assert_eq!(
        faults.values_received(),
        0,
        "the ports start at the plugin's values"
    );
    host.set_control(FIRST_PARAM + 1, 0.5);
    host.run(64);
    host.run(64);
    assert_eq!(faults.values_received(), 1);
    // The enabled port is the bypass (the fault plugin has none: nothing to send).
    host.set_control(ENABLED, 0.0);
    host.run(64);
    assert_eq!(faults.values_received(), 1);
    // Free-wheeling asks the main thread for offline rendering.
    host.set_control(FREE_WHEELING, 1.0);
    host.run(64);
    let requests = &host.instance().requests;
    assert_eq!(requests.render_mode.load(Ordering::Acquire), RENDER_OFFLINE);
}

fn state_property(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    (
        urid(&format!(
            "{}#state",
            nova_lv2_sys::names::derived_uri(nova_format_runtime::testing::PLUGIN_ID)
        )),
        urid(uris::atom::CHUNK),
        bytes.to_vec(),
    )
}

#[test]
fn the_state_is_one_chunk_that_another_instance_restores() {
    let (host, faults) = running(0);
    *faults.state.lock() = vec![1, 2, 3, 4];
    let saved = host.save();
    assert_eq!(saved.len(), 1);
    let (key, kind, flags, bytes) = &saved[0];
    assert_eq!(
        (*key, *kind),
        (state_property(&[]).0, urid(uris::atom::CHUNK))
    );
    assert_eq!(*flags, STATE_POD_PORTABLE);
    assert_eq!(bytes, &[1, 2, 3, 4]);

    *faults.state.lock() = Vec::new();
    assert_eq!(host.restore(&[state_property(bytes)]), STATE_SUCCESS);
    assert_eq!(*faults.state.lock(), [1, 2, 3, 4]);
    // Another type under the key is refused; no property at all is no state of Nova's.
    let wrong = (key_only(), urid(uris::atom::INT), vec![0; 4]);
    assert_ne!(host.restore(&[wrong]), STATE_SUCCESS);
    assert_eq!(host.restore(&[]), STATE_SUCCESS);
    assert_eq!(faults.restores(), 1);
    faults.panic_in_restore.store(true, Ordering::Relaxed);
    assert_ne!(
        host.restore(&[state_property(&[9])]),
        STATE_SUCCESS,
        "guarded"
    );
}

fn key_only() -> u32 {
    state_property(&[]).0
}

/// A state of the fault plugin that sets its two parameters.
fn values(first: f32, second: f32) -> Vec<u8> {
    [first.to_ne_bytes(), second.to_ne_bytes()].concat()
}

#[test]
fn after_a_restore_the_states_values_stand_whichever_order_the_host_applies_them() {
    let (mut host, faults) = running(2);
    faults.state_sets_params.store(true, Ordering::Relaxed);
    host.run(64);
    // lilv: the state first, then the ports it saved, stale for a value the plugin
    // changed itself.
    host.restore(&[state_property(&values(0.25, 0.0))]);
    host.set_control(FIRST_PARAM, 0.9);
    host.run(64);
    assert_eq!(
        faults.values_received(),
        0,
        "the stale port isn't passed on"
    );
    // Ardour: the ports first, then the state.
    host.set_control(FIRST_PARAM + 1, 0.75);
    host.restore(&[state_property(&values(0.25, 0.75))]);
    host.run(64);
    assert_eq!(faults.values_received(), 0);
    // A parameter the state left as it was counts the host's moves, straight after it.
    host.restore(&[state_property(&values(0.25, 0.75))]);
    host.set_control(FIRST_PARAM, 0.5);
    host.run(64);
    assert_eq!(faults.values_received(), 1);
    // A preset of port values only: the ports are the host's changes.
    host.restore(&[]);
    host.set_control(FIRST_PARAM + 1, 0.1);
    host.run(64);
    assert_eq!(faults.values_received(), 2);
}

#[test]
fn ports_the_host_moves_while_inactive_reach_the_plugin_at_its_next_run() {
    let (entry, faults) = fault_plugin();
    faults.param_count.store(1, Ordering::Relaxed);
    let mut host = Host::instantiate(descriptor(entry));
    host.connect_all(1);
    host.set_control(FIRST_PARAM, 0.5);
    // Port buffers are only read in `run`: saving or activating passes nothing on.
    host.save();
    host.activate();
    assert_eq!(faults.inactive_flush_calls(), 0);
    assert_eq!(faults.values_received(), 0);
    host.run(64);
    assert_eq!(faults.values_received(), 1);
}

#[test]
fn midi_out_and_state_changes_reach_the_notify_port() {
    let (entry, faults) = fault_plugin();
    faults.sysex_out.store(true, Ordering::Relaxed);
    let mut host = Host::instantiate(descriptor(entry));
    host.connect_all(0);
    host.activate();
    host.instance().host.mark_dirty();
    host.run(64);
    let sent = host.notified();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let (time, kind, body) = &sent[0];
    assert_eq!((*time, *kind), (0, urid(uris::atom::OBJECT)));
    assert_eq!(body[4..8], urid(uris::state::STATE_CHANGED).to_ne_bytes());
    assert_eq!(sent[1].1, urid(uris::midi::MIDI_EVENT));
    assert_eq!(sent[1].2, [0xf0, 1, 0xf7]);
    host.run(64);
    assert_eq!(host.notified().len(), 1, "the state change is sent once");
    // An output too small for even the headers is left as the host prepared it.
    host.notify.truncate(2);
    host.notify.shrink_to_fit();
    let notify = host.notify.as_mut_ptr().cast();
    host.connect(NOTIFY, notify);
    host.run(64);
}

#[test]
fn a_restart_the_plugin_asks_for_reactivates_it_from_the_main_thread() {
    let (mut host, faults) = running(0);
    faults.panic_in_process.store(true, Ordering::Relaxed);
    host.run(64);
    faults.panic_in_process.store(false, Ordering::Relaxed);
    let activations = faults.activations.load(Ordering::Relaxed);
    faults.request_restart();
    // Counted as `activate` starts; active once the new processor is in place.
    probe::wait_for_main_thread(|| {
        faults.activations.load(Ordering::Relaxed) > activations && host.instance().is_active()
    });
    host.run(FRAMES as u32);
    assert!(all(&host.outputs[0], MARK), "the new processor plays");
}

#[test]
fn every_entry_point_is_guarded() {
    let mut functions = 0;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for file in std::fs::read_dir(dir).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "rs") || path.ends_with("tests.rs")
        {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let text = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let mut at = 0;
        while at < lines.len() {
            if lines[at].contains("extern \"C\" fn ") && !lines[at].trim_start().starts_with("//") {
                while !lines[at].trim_end().ends_with('{') {
                    at += 1;
                }
                functions += 1;
                let body = lines[at + 1].trim_start();
                assert!(
                    body.starts_with("guard(") || body.starts_with("$crate::__private::"),
                    "{}: an entry point's body doesn't start with the guard: {body}",
                    path.display()
                );
            }
            at += 1;
        }
    }
    assert!(
        functions >= 10,
        "the scan found only {functions} entry points"
    );
}
