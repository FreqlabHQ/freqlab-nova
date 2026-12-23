//! The test host's main-thread loop: CLAP timer-support, posix-fd-support and
//! `request_callback`, driven by `run_main_loop_once`.
//!
//! The fixture is the smallest CLAP plugin that uses them: it registers two sockets and a
//! 5 ms timer in `init`, unregisters the second socket when the first reads a 2, asks for
//! `on_main_thread` from its first timer callback, and unregisters the timer from there.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests); what they use depends on the target"
)]
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]
#![cfg(unix)]

mod common;

use std::ffi::{CStr, c_char, c_void};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering::SeqCst};
use std::time::Duration;

use clap_sys::ext::posix_fd_support::{
    CLAP_EXT_POSIX_FD_SUPPORT, CLAP_POSIX_FD_READ, clap_host_posix_fd_support,
    clap_plugin_posix_fd_support,
};
use clap_sys::ext::timer_support::{
    CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support, clap_plugin_timer_support,
};
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use common::Static;
use nova_clap_host::MainLoopCalls;

static HOST: AtomicPtr<clap_host> = AtomicPtr::new(ptr::null_mut());
/// The plugin's end of the socket pair.
static SOCKET: Mutex<Option<UnixStream>> = Mutex::new(None);
/// The plugin's end of a second pair, unregistered when `SOCKET` reads a 2.
static SECOND_SOCKET: Mutex<Option<UnixStream>> = Mutex::new(None);
static TIMER_ID: AtomicU32 = AtomicU32::new(u32::MAX);
static BYTES_READ: AtomicU32 = AtomicU32::new(0);
static TIMER_CALLS: AtomicU32 = AtomicU32::new(0);
static MAIN_THREAD_CALLS: AtomicU32 = AtomicU32::new(0);

static DESCRIPTOR: Static<clap_plugin_descriptor> = Static(common::descriptor(
    c"com.freqlab.test.main-loop",
    c"Main Loop",
));

static PLUGIN: Static<clap_plugin> = Static(clap_plugin {
    desc: &DESCRIPTOR.0,
    init: Some(init),
    get_extension: Some(get_extension),
    on_main_thread: Some(on_main_thread),
    ..common::ACCEPTING
});

static TIMER_SUPPORT: clap_plugin_timer_support = clap_plugin_timer_support {
    on_timer: Some(on_timer),
};

static POSIX_FD_SUPPORT: clap_plugin_posix_fd_support =
    clap_plugin_posix_fd_support { on_fd: Some(on_fd) };

fn host_extension<T>(id: &CStr) -> &'static T {
    let host = HOST.load(SeqCst);
    // SAFETY: the test host outlives the plugin and returns 'static extension structs.
    unsafe {
        let pointer = ((*host).get_extension.unwrap())(host, id.as_ptr());
        &*(pointer as *const T)
    }
}

unsafe extern "C" fn init(_plugin: *const clap_plugin) -> bool {
    let host = HOST.load(SeqCst);
    let fds = host_extension::<clap_host_posix_fd_support>(CLAP_EXT_POSIX_FD_SUPPORT);
    let timers = host_extension::<clap_host_timer_support>(CLAP_EXT_TIMER_SUPPORT);
    let fd = SOCKET.lock().unwrap().as_ref().unwrap().as_raw_fd();
    let second_fd = SECOND_SOCKET.lock().unwrap().as_ref().unwrap().as_raw_fd();
    let mut timer_id = 0;
    // SAFETY: main thread, the plugin's own fds and an out pointer.
    unsafe {
        (fds.register_fd.unwrap())(host, fd, CLAP_POSIX_FD_READ)
            && (fds.register_fd.unwrap())(host, second_fd, CLAP_POSIX_FD_READ)
            && (timers.register_timer.unwrap())(host, 5, &mut timer_id)
    }
    .then(|| TIMER_ID.store(timer_id, SeqCst))
    .is_some()
}

unsafe extern "C" fn on_fd(_plugin: *const clap_plugin, fd: i32, flags: u32) {
    let mut socket = SOCKET.lock().unwrap();
    let socket = socket.as_mut().unwrap();
    assert_eq!(
        fd,
        socket.as_raw_fd(),
        "the second socket is never called back"
    );
    assert_eq!(flags, CLAP_POSIX_FD_READ);
    let mut byte = [0];
    socket.read_exact(&mut byte).unwrap();
    BYTES_READ.fetch_add(1, SeqCst);
    if byte[0] == 2 {
        let host = HOST.load(SeqCst);
        let fds = host_extension::<clap_host_posix_fd_support>(CLAP_EXT_POSIX_FD_SUPPORT);
        let second_fd = SECOND_SOCKET.lock().unwrap().as_ref().unwrap().as_raw_fd();
        // SAFETY: main thread, an fd this plugin registered.
        assert!(unsafe { (fds.unregister_fd.unwrap())(host, second_fd) });
    }
}

unsafe extern "C" fn on_timer(_plugin: *const clap_plugin, timer_id: u32) {
    assert_eq!(timer_id, TIMER_ID.load(SeqCst));
    if TIMER_CALLS.fetch_add(1, SeqCst) == 0 {
        let host = HOST.load(SeqCst);
        // SAFETY: request_callback may be called from any thread.
        unsafe { ((*host).request_callback.unwrap())(host) };
    }
}

unsafe extern "C" fn on_main_thread(_plugin: *const clap_plugin) {
    MAIN_THREAD_CALLS.fetch_add(1, SeqCst);
    let host = HOST.load(SeqCst);
    let timers = host_extension::<clap_host_timer_support>(CLAP_EXT_TIMER_SUPPORT);
    // SAFETY: main thread, the timer this plugin registered.
    assert!(unsafe { (timers.unregister_timer.unwrap())(host, TIMER_ID.load(SeqCst)) });
}

unsafe extern "C" fn get_extension(
    _plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_TIMER_SUPPORT {
        &TIMER_SUPPORT as *const _ as *const c_void
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT {
        &POSIX_FD_SUPPORT as *const _ as *const c_void
    } else {
        ptr::null()
    }
}

#[test]
fn the_main_loop_calls_back_for_ready_fds_due_timers_and_requested_callbacks() {
    let (mut ours, plugins) = UnixStream::pair().unwrap();
    *SOCKET.lock().unwrap() = Some(plugins);
    let (mut second_ours, second_plugins) = UnixStream::pair().unwrap();
    *SECOND_SOCKET.lock().unwrap() = Some(second_plugins);
    let mut host = common::host(&PLUGIN.0, |host| HOST.store(host.cast_mut(), SeqCst));

    assert_eq!(host.registered_fds().len(), 2);
    assert_eq!(host.registered_timers(), [Duration::from_millis(5)]);
    // Nothing is ready yet.
    assert_eq!(host.run_main_loop_once(), MainLoopCalls::default());

    ours.write_all(&[1]).unwrap();
    let calls = host.run_main_loop_once();
    assert_eq!(calls.fds.len(), 1);
    assert_eq!(BYTES_READ.load(SeqCst), 1);
    // Read: not ready any more.
    assert!(host.run_main_loop_once().fds.is_empty());

    // Both ready; the first's callback unregisters the second, which then isn't called.
    second_ours.write_all(&[1]).unwrap();
    ours.write_all(&[2]).unwrap();
    let first_fd = SOCKET.lock().unwrap().as_ref().unwrap().as_raw_fd();
    let calls = host.run_main_loop_once();
    assert_eq!(calls.fds, [(first_fd, CLAP_POSIX_FD_READ)]);
    assert_eq!(host.registered_fds().len(), 1);

    std::thread::sleep(Duration::from_millis(6));
    let calls = host.run_main_loop_once();
    assert_eq!(calls.timers, [TIMER_ID.load(SeqCst)]);
    // The timer asked for on_main_thread, which runs in the same turn after it.
    assert!(calls.main_thread);
    assert_eq!(host.host_calls().callback_requested, 1);
    assert_eq!(MAIN_THREAD_CALLS.load(SeqCst), 1);
    // on_main_thread unregistered the timer.
    assert!(host.registered_timers().is_empty());
    std::thread::sleep(Duration::from_millis(6));
    assert!(host.run_main_loop_once().timers.is_empty());
}
