//! The connection to the server and what its registry and metadata say: the nodes and
//! ports devices are made of, the defaults and the clock, kept on the loop thread and read
//! under its lock.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use nova_format_runtime::guard;
use parking_lot::Mutex;

use super::ffi::*;
use super::stream::FilterStatus;
use super::{MAX_CHANNELS, SERVER_TIMEOUT, unavailable};
use crate::{AudioApi, AudioError, AudioResult, DeviceEvent, DeviceInfo};

/// Every number in a list such as `[ 44100, 48000 ]`.
fn numbers_in(text: &str) -> Vec<u32> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect()
}

/// The `name` of a metadata value such as `{ "name": "alsa_output.usb-..." }`.
fn name_in(json: &str) -> Option<String> {
    let after_key = &json[json.find("\"name\"")? + 6..];
    let after_colon = &after_key[after_key.find(':')? + 1..];
    let mut chars = after_colon[after_colon.find('"')? + 1..].chars();
    let mut name = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(name),
            '\\' => name.push(chars.next()?),
            c => name.push(c),
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
struct Node {
    name: String,
    description: String,
    media_class: String,
    /// `audio.channels`, for a node whose ports aren't listed yet.
    channels: u32,
}

impl Node {
    fn is_sink(&self) -> bool {
        self.media_class.starts_with("Audio/Sink")
    }

    fn is_source(&self) -> bool {
        self.media_class.starts_with("Audio/Source")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Port {
    pub(super) node: u32,
    output: bool,
    monitor: bool,
    index: u32,
    channel: String,
}

/// The graph clock the server's settings give.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Clock {
    pub(super) rate: u32,
    allowed_rates: Vec<u32>,
    quantum: u32,
    pub(super) min_quantum: u32,
    pub(super) max_quantum: u32,
}

/// A `default` or `settings` metadata object, bound to hear its properties.
struct Metadata {
    pw: &'static PipeWire,
    proxy: NonNull<Proxy>,
    /// Boxed: the proxy's listener points at both until the proxy is destroyed.
    _hook: Box<Hook>,
    _listener: Box<MetadataListener>,
}

/// The data of a metadata proxy's listener.
struct MetadataListener {
    shared: *const Shared,
    /// The `default` metadata, else `settings`.
    defaults: bool,
}

/// Flags the loop thread sets for a [`PipeWireBackend::watch`](super::PipeWireBackend).
#[derive(Default)]
pub(super) struct WatchFlags {
    pub(super) devices_changed: AtomicBool,
    pub(super) default_changed: AtomicBool,
}

/// A running stream as the registry sees it: the globals it needs.
pub(super) struct StreamUse {
    pub(super) globals: Vec<u32>,
    pub(super) device: String,
    pub(super) status: Weak<FilterStatus>,
}

/// What the registry has told us, under [`Shared::state`] (taken only with the thread
/// loop's lock held, after it).
#[derive(Default)]
pub(super) struct State {
    nodes: BTreeMap<u32, Node>,
    pub(super) ports: BTreeMap<u32, Port>,
    metadata: BTreeMap<u32, Metadata>,
    default_sink: String,
    default_source: String,
    settings: HashMap<String, String>,
    core_defaults: HashMap<String, String>,
    sync_done: c_int,
    lost: bool,
    /// Errors the server reported for our proxies: (proxy ID, message).
    pub(super) errors: Vec<(u32, String)>,
    pub(super) watchers: Vec<Weak<WatchFlags>>,
    pub(super) streams: Vec<StreamUse>,
    signature: String,
    defaults_signature: String,
}

impl State {
    pub(super) fn clock(&self) -> Clock {
        let value = |key: &str| -> u32 {
            [&self.settings, &self.core_defaults]
                .iter()
                .filter_map(|map| map.get(key).or_else(|| map.get(&format!("default.{key}"))))
                .filter_map(|v| v.trim().parse().ok())
                .find(|&v| v > 0)
                .unwrap_or(0)
        };
        let allowed = self
            .settings
            .get("clock.allowed-rates")
            .or_else(|| self.core_defaults.get("default.clock.allowed-rates"))
            .map(|text| numbers_in(text))
            .unwrap_or_default();
        let or = |v: u32, fallback: u32| if v > 0 { v } else { fallback };
        Clock {
            rate: or(value("clock.rate"), 48_000),
            allowed_rates: allowed,
            quantum: or(value("clock.quantum"), 1024),
            min_quantum: or(value("clock.min-quantum"), 32),
            max_quantum: or(value("clock.max-quantum"), 2048),
        }
    }

    /// A node's ports one way, by port index. A sink's monitor outputs are left out; a
    /// virtual source's outputs are all monitors, and are its channels.
    pub(super) fn ports_of(&self, node: u32, output: bool) -> Vec<(u32, &Port)> {
        let source = self.nodes.get(&node).is_some_and(Node::is_source);
        let mut ports: Vec<(u32, &Port)> = self
            .ports
            .iter()
            .filter(|(_, port)| {
                port.node == node && port.output == output && (!port.monitor || source)
            })
            .map(|(id, port)| (*id, port))
            .collect();
        ports.sort_by_key(|(_, port)| port.index);
        ports
    }

    pub(super) fn devices(&self) -> Vec<DeviceInfo> {
        let clock = self.clock();
        let mut rates = clock.allowed_rates.clone();
        rates.push(clock.rate);
        rates.sort_unstable();
        rates.dedup();
        self.nodes
            .iter()
            .filter_map(|(&id, node)| {
                // A source's outputs are our inputs; a sink's inputs take our outputs.
                let names = |input: bool| -> Vec<String> {
                    if (input && node.is_sink()) || (!input && node.is_source()) {
                        return Vec::new();
                    }
                    let ports = self.ports_of(id, input);
                    if ports.is_empty() && (node.is_sink() || node.is_source()) {
                        return (1..=node.channels).map(|n| format!("{n}")).collect();
                    }
                    ports.iter().map(|(_, port)| port.channel.clone()).collect()
                };
                let input_channel_names = names(true);
                let output_channel_names = names(false);
                if input_channel_names.is_empty() && output_channel_names.is_empty() {
                    return None;
                }
                Some(DeviceInfo {
                    api: AudioApi::PipeWire,
                    id: node.name.clone(),
                    name: node.description.clone(),
                    input_channels: input_channel_names.len() as u32,
                    output_channels: output_channel_names.len() as u32,
                    is_default_input: !input_channel_names.is_empty()
                        && node.name == self.default_source,
                    is_default_output: !output_channel_names.is_empty()
                        && node.name == self.default_sink,
                    input_channel_names,
                    output_channel_names,
                    sample_rates: rates.clone(),
                    current_sample_rate: clock.rate,
                    min_period: clock.min_quantum,
                    max_period: clock.max_quantum.max(clock.min_quantum),
                })
            })
            .collect()
    }

    /// Tells the watchers when the device list or the defaults differ from the last ones
    /// seen: our own filter's ports, for one, don't count as a change.
    fn devices_may_have_changed(&mut self) {
        let devices = self.devices();
        let signature = format!("{devices:?}");
        let defaults = format!("{}\u{1f}{}", self.default_sink, self.default_source);
        let devices_changed = signature != self.signature;
        let default_changed = defaults != self.defaults_signature;
        self.signature = signature;
        self.defaults_signature = defaults;
        self.watchers.retain(|watcher| watcher.strong_count() > 0);
        for watcher in self.watchers.iter().filter_map(Weak::upgrade) {
            if devices_changed {
                watcher.devices_changed.store(true, Ordering::Release);
            }
            if default_changed {
                watcher.default_changed.store(true, Ordering::Release);
            }
        }
    }

    /// Ends every stream that uses `global` (or every stream, for `None`).
    fn lose(&mut self, global: Option<u32>) {
        self.streams
            .retain(|stream| stream.status.strong_count() > 0);
        for stream in &self.streams {
            if global.is_none_or(|global| stream.globals.contains(&global))
                && let Some(status) = stream.status.upgrade()
            {
                status
                    .end
                    .end(DeviceEvent::DeviceLost(stream.device.clone()));
            }
        }
    }
}

/// What the loop thread's callbacks reach through their data pointer.
pub(super) struct Shared {
    pw: &'static PipeWire,
    registry: AtomicPtr<Registry>,
    state: Mutex<State>,
}

static CORE_EVENTS: CoreEvents = CoreEvents {
    version: 0,
    info: Some(core_info),
    done: Some(core_done),
    ping: None,
    error: Some(core_error),
    remove_id: None,
    bound_id: None,
    add_mem: None,
    remove_mem: None,
};

static REGISTRY_EVENTS: RegistryEvents = RegistryEvents {
    version: 0,
    global: Some(global_added),
    global_remove: Some(global_removed),
};

static METADATA_EVENTS: MetadataEvents = MetadataEvents {
    version: 0,
    property: Some(metadata_property),
};

// The events PipeWire calls on its loop thread. Each runs its handler behind the panic
// guard: the handlers parse the server's strings and keep maps, and a panic must not
// unwind into the loop.

unsafe extern "C" fn core_info(data: *mut c_void, info: *const CoreInfo) {
    // SAFETY: PipeWire's arguments for this event, as `on_core_info` takes them.
    guard("the PipeWire core's info event", (), || unsafe {
        on_core_info(data, info)
    });
}

unsafe extern "C" fn core_done(data: *mut c_void, id: u32, seq: c_int) {
    // SAFETY: as `core_info`.
    guard("the PipeWire core's done event", (), || unsafe {
        on_core_done(data, id, seq)
    });
}

unsafe extern "C" fn core_error(
    data: *mut c_void,
    id: u32,
    seq: c_int,
    res: c_int,
    message: *const c_char,
) {
    // SAFETY: as `core_info`.
    guard("the PipeWire core's error event", (), || unsafe {
        on_core_error(data, id, seq, res, message)
    });
}

unsafe extern "C" fn global_added(
    data: *mut c_void,
    id: u32,
    permissions: u32,
    type_: *const c_char,
    version: u32,
    props: *const Dict,
) {
    // SAFETY: as `core_info`.
    guard("the PipeWire registry's global event", (), || unsafe {
        on_global_added(data, id, permissions, type_, version, props)
    });
}

unsafe extern "C" fn global_removed(data: *mut c_void, id: u32) {
    // SAFETY: as `core_info`.
    guard("the PipeWire registry's removal event", (), || unsafe {
        on_global_removed(data, id)
    });
}

unsafe extern "C" fn metadata_property(
    data: *mut c_void,
    subject: u32,
    key: *const c_char,
    type_: *const c_char,
    value: *const c_char,
) -> c_int {
    // SAFETY: as `core_info`.
    guard("the PipeWire metadata's property event", 0, || unsafe {
        on_metadata_property(data, subject, key, type_, value)
    })
}

/// # Safety
///
/// PipeWire's arguments for the core's `info` event: `data` is the connection's `Shared`.
unsafe fn on_core_info(data: *mut c_void, info: *const CoreInfo) {
    // SAFETY: `data` is the connection's `Shared`, alive while its core is; `info` is
    // valid for the call.
    let (shared, info) = unsafe { (&*(data as *const Shared), info.as_ref()) };
    let Some(info) = info else {
        return;
    };
    let mut state = shared.state.lock();
    for key in [
        "default.clock.rate",
        "default.clock.allowed-rates",
        "default.clock.quantum",
        "default.clock.min-quantum",
        "default.clock.max-quantum",
    ] {
        // SAFETY: the info's props are valid for the call.
        if let Some(value) = unsafe { lookup(info.props, key) } {
            state.core_defaults.insert(key.to_owned(), value);
        }
    }
}

/// # Safety
///
/// As [`on_core_info`], for the core's `done` event.
unsafe fn on_core_done(data: *mut c_void, id: u32, seq: c_int) {
    // SAFETY: as `core_info`.
    let shared = unsafe { &*(data as *const Shared) };
    if id == ID_CORE {
        shared.state.lock().sync_done = seq;
    }
}

/// # Safety
///
/// As [`on_core_info`], for the core's `error` event.
unsafe fn on_core_error(
    data: *mut c_void,
    id: u32,
    _seq: c_int,
    res: c_int,
    message: *const c_char,
) {
    // SAFETY: as `core_info`; the message is NUL-terminated or null.
    let (shared, message) = unsafe { (&*(data as *const Shared), text(message)) };
    let mut state = shared.state.lock();
    if id == ID_CORE && res == -libc::EPIPE {
        log::warn!("the PipeWire server went away");
        state.lost = true;
        state.lose(None);
        for watcher in state.watchers.iter().filter_map(Weak::upgrade) {
            watcher.devices_changed.store(true, Ordering::Release);
        }
        return;
    }
    // A node of the list may answer with an error too (one that is suspended); only the
    // proxies a stream made look at these.
    log::debug!("PipeWire error on {id}: {message} ({res})");
    state.errors.push((id, message));
}

/// # Safety
///
/// As [`on_core_info`], for the registry's `global` event.
unsafe fn on_global_added(
    data: *mut c_void,
    id: u32,
    _permissions: u32,
    type_: *const c_char,
    version: u32,
    props: *const Dict,
) {
    // SAFETY: as `core_info`; the type and props are valid for the call.
    let shared = unsafe { &*(data as *const Shared) };
    if type_.is_null() {
        return;
    }
    // SAFETY: as above.
    let type_ = unsafe { CStr::from_ptr(type_) };
    // SAFETY: as above.
    let get = |key: &str| unsafe { lookup(props, key) }.unwrap_or_default();
    if type_ == TYPE_NODE {
        let media_class = get("media.class");
        let name = get("node.name");
        if name.is_empty()
            || !["Audio/Sink", "Audio/Source", "Audio/Duplex"]
                .iter()
                .any(|class| media_class.starts_with(class))
        {
            return;
        }
        let description = [get("node.description"), get("node.nick")]
            .into_iter()
            .find(|d| !d.is_empty())
            .unwrap_or_else(|| name.clone());
        let mut state = shared.state.lock();
        state.nodes.insert(
            id,
            Node {
                name,
                description,
                media_class,
                channels: get("audio.channels").parse().unwrap_or(0),
            },
        );
        state.devices_may_have_changed();
    } else if type_ == TYPE_PORT {
        let Ok(node) = get("node.id").parse() else {
            return;
        };
        let mut state = shared.state.lock();
        state.ports.insert(
            id,
            Port {
                node,
                output: get("port.direction") == "out",
                monitor: get("port.monitor") == "true",
                index: get("port.id").parse().unwrap_or(0),
                channel: get("audio.channel"),
            },
        );
        if state.nodes.contains_key(&node) {
            state.devices_may_have_changed();
        }
    } else if type_ == TYPE_METADATA {
        let name = get("metadata.name");
        if name != "default" && name != "settings" {
            return;
        }
        let registry = shared.registry.load(Ordering::Acquire);
        if registry.is_null() {
            return;
        }
        // SAFETY: the live registry; binding returns a new metadata proxy (or null).
        let proxy = unsafe {
            let (registry_methods, object) = methods::<RegistryMethods>(registry as *mut c_void);
            (registry_methods.bind)(object, id, type_.as_ptr(), version.min(VERSION_METADATA), 0)
        };
        let Some(proxy) = NonNull::new(proxy) else {
            return;
        };
        let hook = Hook::new();
        let listener = Box::new(MetadataListener {
            shared,
            defaults: name == "default",
        });
        // SAFETY: the new proxy, with a boxed hook and listener kept with it in `Metadata`.
        unsafe {
            let (metadata_methods, object) =
                methods::<MetadataMethods>(proxy.as_ptr() as *mut c_void);
            (metadata_methods.add_listener)(
                object,
                hook_ptr(&hook),
                &METADATA_EVENTS,
                listener.as_ref() as *const MetadataListener as *mut c_void,
            );
        }
        shared.state.lock().metadata.insert(
            id,
            Metadata {
                pw: shared.pw,
                proxy,
                _hook: hook,
                _listener: listener,
            },
        );
    }
}

impl Drop for Metadata {
    fn drop(&mut self) {
        // SAFETY: our proxy, destroyed once, under the loop's lock (on the loop thread, or
        // by `Connection::drop` before it disconnects the core).
        unsafe { (self.pw.pw_proxy_destroy)(self.proxy.as_ptr()) };
    }
}

/// # Safety
///
/// As [`on_core_info`], for the registry's `global_remove` event.
unsafe fn on_global_removed(data: *mut c_void, id: u32) {
    // SAFETY: as `core_info`.
    let shared = unsafe { &*(data as *const Shared) };
    let mut state = shared.state.lock();
    let mut changed = state.nodes.remove(&id).is_some();
    if let Some(port) = state.ports.remove(&id) {
        changed |= state.nodes.contains_key(&port.node);
    }
    state.lose(Some(id));
    let metadata = state.metadata.remove(&id);
    if changed {
        state.devices_may_have_changed();
    }
    // Destroyed without the state's lock: destroying a proxy may call back.
    drop(state);
    drop(metadata);
}

/// # Safety
///
/// PipeWire's arguments for a metadata proxy's `property` event: `data` is the proxy's
/// `MetadataListener`.
unsafe fn on_metadata_property(
    data: *mut c_void,
    subject: u32,
    key: *const c_char,
    _type: *const c_char,
    value: *const c_char,
) -> c_int {
    // SAFETY: `data` is the proxy's `MetadataListener`, alive while the proxy is, and its
    // `Shared` outlives the proxy; the strings are NUL-terminated or null.
    let (listener, key, value) =
        unsafe { (&*(data as *const MetadataListener), text(key), text(value)) };
    // SAFETY: as above.
    let shared = unsafe { &*listener.shared };
    let defaults = listener.defaults;
    if subject != ID_CORE {
        return 0;
    }
    let mut state = shared.state.lock();
    if defaults {
        match key.as_str() {
            // Every key removed.
            "" => {
                state.default_sink.clear();
                state.default_source.clear();
            }
            "default.audio.sink" => state.default_sink = name_in(&value).unwrap_or_default(),
            "default.audio.source" => state.default_source = name_in(&value).unwrap_or_default(),
            _ => return 0,
        }
    } else if key.is_empty() {
        state.settings.clear();
    } else if value.is_empty() {
        state.settings.remove(&key);
    } else {
        state.settings.insert(key, value);
    }
    state.devices_may_have_changed();
    0
}

/// One thread loop, context and core, with the registry's state.
pub(super) struct Connection {
    pub(super) pw: &'static PipeWire,
    thread_loop: NonNull<ThreadLoop>,
    context: NonNull<Context>,
    pub(super) core: NonNull<Core>,
    hooks: [Box<Hook>; 2],
    shared: Box<Shared>,
}

// SAFETY: every use of the loop's objects is under the thread loop's lock (`Locked`).
unsafe impl Send for Connection {}

// SAFETY: as above.
unsafe impl Sync for Connection {}

/// The thread loop's lock, held while alive.
pub(super) struct Locked<'a>(pub(super) &'a Connection);

impl<'a> Locked<'a> {
    pub(super) fn new(connection: &'a Connection) -> Self {
        // SAFETY: a running thread loop; the lock is recursive.
        unsafe { (connection.pw.pw_thread_loop_lock)(connection.thread_loop.as_ptr()) };
        Locked(connection)
    }

    pub(super) fn state(&self) -> parking_lot::MutexGuard<'_, State> {
        self.0.shared.state.lock()
    }

    /// Waits, letting the loop run, until `done` or `timeout`; true when done.
    pub(super) fn wait_for(&self, timeout: Duration, mut done: impl FnMut(&Self) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if done(self) {
                return true;
            }
            if Instant::now() >= deadline || self.state().lost {
                return false;
            }
            // SAFETY: we hold the lock once (recursive users don't wait).
            unsafe { (self.0.pw.pw_thread_loop_unlock)(self.0.thread_loop.as_ptr()) };
            std::thread::sleep(Duration::from_millis(2));
            // SAFETY: as in `new`.
            unsafe { (self.0.pw.pw_thread_loop_lock)(self.0.thread_loop.as_ptr()) };
        }
    }

    /// A round trip: everything the server sent before it has been handled.
    pub(super) fn sync(&self) -> bool {
        // SAFETY: the live core, under the lock.
        let seq = unsafe {
            let (core, object) = methods::<CoreMethods>(self.0.core.as_ptr() as *mut c_void);
            (core.sync)(object, ID_CORE, 0)
        };
        self.wait_for(SERVER_TIMEOUT, |locked| locked.state().sync_done == seq)
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: locked in `new`.
        unsafe { (self.0.pw.pw_thread_loop_unlock)(self.0.thread_loop.as_ptr()) };
    }
}

impl Connection {
    /// Connects, and waits for the registry's objects and the metadata's properties.
    pub(super) fn connect(pw: &'static PipeWire) -> AudioResult<Arc<Connection>> {
        // SAFETY: a name and no properties.
        let thread_loop = NonNull::new(unsafe {
            (pw.pw_thread_loop_new)(c"nova-pipewire".as_ptr(), std::ptr::null())
        })
        .ok_or_else(|| unavailable("PipeWire's thread loop could not be made"))?;
        // SAFETY: the new loop; no properties.
        let context = NonNull::new(unsafe {
            (pw.pw_context_new)(
                (pw.pw_thread_loop_get_loop)(thread_loop.as_ptr()),
                std::ptr::null_mut(),
                0,
            )
        });
        let Some(context) = context else {
            // SAFETY: the new loop, never started.
            unsafe { (pw.pw_thread_loop_destroy)(thread_loop.as_ptr()) };
            return Err(unavailable("PipeWire's context could not be made"));
        };
        // SAFETY: the new context; the connection is made (or refused) before this returns.
        let core = NonNull::new(unsafe {
            (pw.pw_context_connect)(context.as_ptr(), std::ptr::null_mut(), 0)
        });
        let Some(core) = core else {
            // SAFETY: the new context and loop, never started.
            unsafe {
                (pw.pw_context_destroy)(context.as_ptr());
                (pw.pw_thread_loop_destroy)(thread_loop.as_ptr());
            }
            return Err(unavailable("no PipeWire server is running"));
        };
        let connection = Arc::new(Connection {
            pw,
            thread_loop,
            context,
            core,
            hooks: [Hook::new(), Hook::new()],
            shared: Box::new(Shared {
                pw,
                registry: AtomicPtr::new(std::ptr::null_mut()),
                state: Mutex::new(State::default()),
            }),
        });
        // Until the loop runs, nothing calls back; listeners go in first.
        {
            let data = connection.shared.as_ref() as *const Shared as *mut c_void;
            let hooks = &connection.hooks;
            // SAFETY: the live core, a boxed hook that lives as long as the core, and the
            // `Shared`, which does too.
            unsafe {
                let (core_methods, object) = methods::<CoreMethods>(core.as_ptr() as *mut c_void);
                (core_methods.add_listener)(object, hook_ptr(&hooks[0]), &CORE_EVENTS, data);
                let registry = (core_methods.get_registry)(object, VERSION_REGISTRY, 0);
                if !registry.is_null() {
                    connection
                        .shared
                        .registry
                        .store(registry, Ordering::Release);
                    let (registry_methods, object) =
                        methods::<RegistryMethods>(registry as *mut c_void);
                    (registry_methods.add_listener)(
                        object,
                        hook_ptr(&hooks[1]),
                        &REGISTRY_EVENTS,
                        data,
                    );
                }
            }
        }
        // SAFETY: the loop, started once.
        if unsafe { (pw.pw_thread_loop_start)(thread_loop.as_ptr()) } < 0 {
            return Err(unavailable("PipeWire's thread loop did not start"));
        }
        {
            let locked = Locked::new(&connection);
            // The registry's objects arrive by the first round trip, the metadata's
            // properties (bound as they arrive) by the second.
            if !(locked.sync() && locked.sync()) {
                return Err(unavailable("the PipeWire server did not answer"));
            }
        }
        Ok(connection)
    }

    pub(super) fn is_lost(&self) -> bool {
        self.shared.state.lock().lost
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        {
            let locked = Locked::new(self);
            let metadata = std::mem::take(&mut locked.state().metadata);
            drop(metadata);
            // SAFETY: the core, disconnected once: it destroys the registry and any proxy
            // left on it.
            unsafe { (self.pw.pw_core_disconnect)(self.core.as_ptr()) };
        }
        // SAFETY: the loop is stopped before what it runs is destroyed.
        unsafe {
            (self.pw.pw_thread_loop_stop)(self.thread_loop.as_ptr());
            (self.pw.pw_context_destroy)(self.context.as_ptr());
            (self.pw.pw_thread_loop_destroy)(self.thread_loop.as_ptr());
        }
    }
}

/// One side of a stream: the device node and the ports linked to, by global ID.
#[derive(Default)]
pub(super) struct Target {
    pub(super) device: Option<String>,
    pub(super) node: u32,
    pub(super) ports: Vec<u32>,
}

/// The device ports one side links to: `wanted` channels of the node `config_device`
/// names (the default sink or source when `None`, else the first with channels).
pub(super) fn resolve(
    state: &State,
    config_device: &Option<String>,
    wanted: u32,
    input: bool,
) -> AudioResult<Target> {
    if wanted == 0 {
        return Ok(Target::default());
    }
    let devices = state.devices();
    let has = |d: &&DeviceInfo| {
        if input {
            d.input_channels > 0
        } else {
            d.output_channels > 0
        }
    };
    let name = match config_device {
        Some(id) => id.clone(),
        None => match devices
            .iter()
            .filter(has)
            .find(|d| {
                if input {
                    d.is_default_input
                } else {
                    d.is_default_output
                }
            })
            .or_else(|| devices.iter().find(has))
        {
            Some(device) => device.id.clone(),
            None => return Ok(Target::default()),
        },
    };
    let Some((&node, _)) = state.nodes.iter().find(|(_, node)| node.name == name) else {
        return Err(AudioError::NoSuchDevice(name));
    };
    let ports: Vec<u32> = state
        .ports_of(node, input)
        .into_iter()
        .take((wanted as usize).min(MAX_CHANNELS))
        .map(|(id, _)| id)
        .collect();
    if ports.is_empty() {
        return Err(AudioError::NoSuchDevice(name));
    }
    Ok(Target {
        device: Some(name),
        node,
        ports,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventSink;

    #[test]
    fn metadata_names_and_number_lists_parse() {
        assert_eq!(
            name_in(r#"{ "name": "alsa_output.usb-Focusrite_Scarlett_2i2-00.pro-output-0" }"#)
                .as_deref(),
            Some("alsa_output.usb-Focusrite_Scarlett_2i2-00.pro-output-0")
        );
        assert_eq!(
            name_in(r#"{"name":"a \"quoted\" name"}"#).as_deref(),
            Some("a \"quoted\" name")
        );
        assert_eq!(name_in(r#"{ "other": 1 }"#), None);
        assert_eq!(name_in(r#"{ "name": "unterminated"#), None);
        assert_eq!(
            numbers_in("[ 44100, 48000 96000 ]"),
            vec![44_100, 48_000, 96_000]
        );
        assert_eq!(numbers_in(""), Vec::<u32>::new());
    }

    fn state() -> State {
        let mut state = State::default();
        let node = |name: &str, class: &str| Node {
            name: name.into(),
            description: format!("{name} description"),
            media_class: class.into(),
            channels: 2,
        };
        state
            .nodes
            .insert(40, node("alsa_output.pci", "Audio/Sink"));
        state
            .nodes
            .insert(41, node("alsa_input.usb", "Audio/Source"));
        state.nodes.insert(42, node("bluez_output", "Audio/Sink"));
        let port = |node, output, monitor, index, channel: &str| Port {
            node,
            output,
            monitor,
            index,
            channel: channel.into(),
        };
        state.ports.insert(101, port(40, false, false, 1, "FR"));
        state.ports.insert(100, port(40, false, false, 0, "FL"));
        state.ports.insert(102, port(40, true, true, 0, "FL"));
        state.ports.insert(103, port(40, true, true, 1, "FR"));
        state.ports.insert(110, port(41, true, false, 0, "MONO"));
        state.default_sink = "alsa_output.pci".into();
        state.default_source = "alsa_input.usb".into();
        state.settings.insert("clock.rate".into(), "48000".into());
        state
            .settings
            .insert("clock.allowed-rates".into(), "[ 44100, 48000 ]".into());
        state
            .settings
            .insert("clock.min-quantum".into(), "64".into());
        state
            .core_defaults
            .insert("default.clock.max-quantum".into(), "4096".into());
        state
    }

    #[test]
    fn devices_are_sinks_and_sources_without_monitor_ports() {
        let devices = state().devices();
        let ids: Vec<&str> = devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["alsa_output.pci", "alsa_input.usb", "bluez_output"]);
        let sink = &devices[0];
        assert_eq!((sink.input_channels, sink.output_channels), (0, 2));
        assert_eq!(sink.output_channel_names, ["FL", "FR"]);
        assert!(sink.is_default_output && !sink.is_default_input);
        assert_eq!(sink.sample_rates, vec![44_100, 48_000]);
        assert_eq!((sink.min_period, sink.max_period), (64, 4096));
        let source = &devices[1];
        assert_eq!((source.input_channels, source.output_channels), (1, 0));
        assert!(source.is_default_input);
        // A node whose ports aren't listed yet has its `audio.channels`.
        assert_eq!(devices[2].output_channels, 2);
    }

    #[test]
    fn a_stream_side_resolves_to_its_devices_ports_in_order() {
        let state = state();
        let output = resolve(&state, &None, 2, false).unwrap();
        assert_eq!(output.device.as_deref(), Some("alsa_output.pci"));
        assert_eq!((output.node, output.ports), (40, vec![100, 101]));
        let input = resolve(&state, &None, 8, true).unwrap();
        assert_eq!(input.ports, vec![110]);
        assert!(resolve(&state, &None, 0, true).unwrap().device.is_none());
        assert_eq!(
            resolve(&state, &Some("gone".into()), 2, false).err(),
            Some(AudioError::NoSuchDevice("gone".into()))
        );
    }

    #[test]
    fn watchers_hear_of_device_and_default_changes_once() {
        let mut state = state();
        state.devices_may_have_changed();
        let flags = Arc::new(WatchFlags::default());
        state.watchers.push(Arc::downgrade(&flags));
        state.devices_may_have_changed();
        assert!(!flags.devices_changed.load(Ordering::Acquire));
        state.ports.remove(&101);
        state.devices_may_have_changed();
        assert!(flags.devices_changed.swap(false, Ordering::AcqRel));
        assert!(!flags.default_changed.load(Ordering::Acquire));
        state.default_sink = "bluez_output".into();
        state.devices_may_have_changed();
        assert!(flags.default_changed.load(Ordering::Acquire));
    }

    #[test]
    fn a_stream_is_lost_when_a_global_it_uses_goes() {
        let mut state = state();
        let status = Arc::new(FilterStatus::default());
        state.streams.push(StreamUse {
            globals: vec![40, 100, 101],
            device: "alsa_output.pci".into(),
            status: Arc::downgrade(&status),
        });
        state.lose(Some(110));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let events: EventSink = {
            let seen = seen.clone();
            Arc::new(move |event| seen.lock().push(event))
        };
        status.end.report(&events);
        assert!(seen.lock().is_empty());
        state.lose(Some(101));
        status.end.report(&events);
        assert_eq!(
            *seen.lock(),
            vec![DeviceEvent::DeviceLost("alsa_output.pci".into())]
        );
    }
}
