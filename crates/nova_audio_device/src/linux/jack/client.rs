//! A JACK client: opened without starting a server, its notifications as flags, and the
//! port and connection calls the backend makes through it.

use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::ffi::*;
use super::unavailable;
use crate::linux::{app_name, c_string};
use crate::quirks::{self, JackEnd};
use crate::{AudioError, AudioResult};

/// The longest client name JACK takes is 64 bytes with its NUL; ours leaves room for the
/// `-01` JACK adds to a name in use.
const MAX_NAME: usize = 48;

/// A regular expression matching the ports of `client` and no other.
fn client_pattern(client: &str) -> String {
    let mut pattern = String::from("^");
    for c in client.chars() {
        if "\\^$.|?*+()[]{}".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push(':');
    pattern
}

/// The client part of a full port name (`system` of `system:capture_1`).
pub(super) fn client_of(port: &str) -> &str {
    port.split_once(':').map_or(port, |(client, _)| client)
}

/// The flags set by a client's notifications, read by its [`Monitor`](crate::linux::Monitor).
#[derive(Default)]
pub(super) struct Notifications {
    pub(super) shut_down: AtomicBool,
    pub(super) graph_changed: AtomicBool,
    pub(super) rate: AtomicU32,
    pub(super) xruns: AtomicU64,
    /// Process callbacks running now, for a client whose server has gone (and so can't
    /// be deactivated) to be waited out.
    pub(super) in_process: AtomicU32,
    /// Set by a stream that could not deactivate its client: a process callback that
    /// still arrives does nothing.
    pub(super) stopped: AtomicBool,
}

unsafe extern "C" fn on_shutdown(_code: c_int, _reason: *const c_char, arg: *mut c_void) {
    // SAFETY: `arg` is the client's `Notifications`, alive while the client is.
    let notifications = unsafe { &*(arg as *const Notifications) };
    notifications.shut_down.store(true, Ordering::Release);
}

unsafe extern "C" fn on_xrun(arg: *mut c_void) -> c_int {
    // SAFETY: as `on_shutdown`.
    let notifications = unsafe { &*(arg as *const Notifications) };
    notifications.xruns.fetch_add(1, Ordering::Relaxed);
    0
}

unsafe extern "C" fn on_sample_rate(rate: u32, arg: *mut c_void) -> c_int {
    // SAFETY: as `on_shutdown`.
    let notifications = unsafe { &*(arg as *const Notifications) };
    notifications.rate.store(rate, Ordering::Release);
    0
}

unsafe extern "C" fn on_port_registration(_port: u32, _registered: c_int, arg: *mut c_void) {
    // SAFETY: as `on_shutdown`.
    let notifications = unsafe { &*(arg as *const Notifications) };
    notifications.graph_changed.store(true, Ordering::Release);
}

unsafe extern "C" fn on_client_registration(
    _name: *const c_char,
    _registered: c_int,
    arg: *mut c_void,
) {
    // SAFETY: as `on_shutdown`.
    let notifications = unsafe { &*(arg as *const Notifications) };
    notifications.graph_changed.store(true, Ordering::Release);
}

/// An open client, closed on drop.
pub(super) struct Client {
    pub(super) jack: &'static Jack,
    pub(super) raw: NonNull<RawClient>,
    /// Set by [`Client::notify`]; kept alive as long as JACK may call into it.
    pub(super) notifications: Option<Arc<Notifications>>,
}

// SAFETY: JACK's client calls are thread-safe; a `Client` is used by one thread at a time.
unsafe impl Send for Client {}

impl Client {
    pub(super) fn open(jack: &'static Jack) -> AudioResult<Client> {
        let mut name = app_name();
        if name.len() > MAX_NAME {
            let cut = (0..=MAX_NAME)
                .rev()
                .find(|&i| name.is_char_boundary(i))
                .unwrap_or(0);
            name.truncate(cut);
        }
        let name = CString::new(name).map_err(|_| unavailable("the app's name has a NUL"))?;
        let mut status: c_int = 0;
        // SAFETY: a NUL-terminated name and an out status; no variadic arguments, as
        // JackNoStartServer without JackServerName takes none.
        let raw = unsafe { (jack.jack_client_open)(name.as_ptr(), NO_START_SERVER, &mut status) };
        NonNull::new(raw)
            .map(|raw| Client {
                jack,
                raw,
                notifications: None,
            })
            .ok_or_else(|| unavailable(format!("no JACK server is running (status {status:#x})")))
    }

    /// Registers the notifications that set `notifications`' flags. Before activation.
    pub(super) fn notify(&mut self, notifications: Arc<Notifications>) {
        let arg = Arc::as_ptr(&notifications) as *mut c_void;
        // SAFETY: an inactive client; `arg` lives as long as the client (kept in `self`,
        // or leaked with a client whose server is gone).
        unsafe {
            notifications.rate.store(
                (self.jack.jack_get_sample_rate)(self.raw.as_ptr()),
                Ordering::Release,
            );
            (self.jack.jack_on_info_shutdown)(self.raw.as_ptr(), on_shutdown, arg);
            (self.jack.jack_set_xrun_callback)(self.raw.as_ptr(), on_xrun, arg);
            (self.jack.jack_set_sample_rate_callback)(self.raw.as_ptr(), on_sample_rate, arg);
            (self.jack.jack_set_port_registration_callback)(
                self.raw.as_ptr(),
                on_port_registration,
                arg,
            );
            (self.jack.jack_set_client_registration_callback)(
                self.raw.as_ptr(),
                on_client_registration,
                arg,
            );
        }
        self.notifications = Some(notifications);
    }

    pub(super) fn activate(&self) -> AudioResult<()> {
        // SAFETY: an open client.
        match unsafe { (self.jack.jack_activate)(self.raw.as_ptr()) } {
            0 => Ok(()),
            code => Err(AudioError::Os {
                context: "activating the JACK client".into(),
                code: code.into(),
            }),
        }
    }

    pub(super) fn own_name(&self) -> String {
        // SAFETY: an open client; the name is NUL-terminated and owned by it.
        unsafe { CStr::from_ptr((self.jack.jack_get_client_name)(self.raw.as_ptr())) }
            .to_string_lossy()
            .into_owned()
    }

    pub(super) fn sample_rate(&self) -> u32 {
        // SAFETY: an open client.
        unsafe { (self.jack.jack_get_sample_rate)(self.raw.as_ptr()) }
    }

    pub(super) fn buffer_size(&self) -> u32 {
        // SAFETY: an open client.
        unsafe { (self.jack.jack_get_buffer_size)(self.raw.as_ptr()) }
    }

    /// The full names of the audio ports matching `pattern` with all of `flags`.
    pub(super) fn ports(&self, pattern: Option<&str>, flags: c_ulong) -> Vec<String> {
        let pattern = pattern.and_then(|p| CString::new(p).ok());
        // SAFETY: an open client, NUL-terminated patterns (or null for any port).
        let list = unsafe {
            (self.jack.jack_get_ports)(
                self.raw.as_ptr(),
                pattern.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
                AUDIO_TYPE.as_ptr(),
                flags,
            )
        };
        let mut names = Vec::new();
        if list.is_null() {
            return names;
        }
        // SAFETY: a null-terminated array of NUL-terminated names, freed with jack_free.
        unsafe {
            let mut entry = list;
            while !(*entry).is_null() {
                names.push(CStr::from_ptr(*entry).to_string_lossy().into_owned());
                entry = entry.add(1);
            }
            (self.jack.jack_free)(list as *mut c_void);
        }
        names
    }

    /// `client`'s ports in one direction, as a stream connects to them: its outputs feed
    /// our inputs, its inputs take our outputs.
    pub(super) fn device_ports(&self, client: &str, input: bool) -> Vec<String> {
        let flags = if input { PORT_IS_OUTPUT } else { PORT_IS_INPUT };
        self.ports(Some(&client_pattern(client)), flags)
    }

    pub(super) fn port(&self, name: &str) -> Option<NonNull<RawPort>> {
        let name = CString::new(name).ok()?;
        // SAFETY: an open client and a NUL-terminated name.
        NonNull::new(unsafe { (self.jack.jack_port_by_name)(self.raw.as_ptr(), name.as_ptr()) })
    }

    pub(super) fn port_short_name(&self, port: NonNull<RawPort>) -> String {
        // SAFETY: a port of this server; the name is owned by it.
        unsafe { CStr::from_ptr((self.jack.jack_port_short_name)(port.as_ptr())) }
            .to_string_lossy()
            .into_owned()
    }

    pub(super) fn port_name(&self, port: NonNull<RawPort>) -> CString {
        // SAFETY: as `port_short_name`.
        unsafe { CStr::from_ptr((self.jack.jack_port_name)(port.as_ptr())) }.to_owned()
    }

    /// The most latency any of `ports` reports in `mode`, in frames.
    pub(super) fn latency(&self, ports: &[String], mode: c_int) -> u32 {
        ports
            .iter()
            .filter_map(|name| self.port(name))
            .map(|port| {
                let mut range = LatencyRange::default();
                // SAFETY: a port of this server and an out range.
                unsafe { (self.jack.jack_port_get_latency_range)(port.as_ptr(), mode, &mut range) };
                range.max
            })
            .max()
            .unwrap_or(0)
    }

    pub(super) fn register(&self, name: &str, flags: c_ulong) -> AudioResult<NonNull<RawPort>> {
        let c_name = c_string(name);
        // SAFETY: an open client, NUL-terminated names; the buffer size is ignored for
        // the built-in audio type.
        let port = unsafe {
            (self.jack.jack_port_register)(
                self.raw.as_ptr(),
                c_name.as_ptr(),
                AUDIO_TYPE.as_ptr(),
                flags,
                0,
            )
        };
        NonNull::new(port).ok_or_else(|| AudioError::Os {
            context: format!("registering the JACK port {name}"),
            code: -1,
        })
    }

    pub(super) fn connect(&self, source: &CStr, destination: &CStr) -> AudioResult<()> {
        // SAFETY: an active client and NUL-terminated port names.
        let result = unsafe {
            (self.jack.jack_connect)(self.raw.as_ptr(), source.as_ptr(), destination.as_ptr())
        };
        if result == 0 || result == libc::EEXIST {
            return Ok(());
        }
        Err(AudioError::Os {
            context: format!(
                "connecting {} to {}",
                source.to_string_lossy(),
                destination.to_string_lossy()
            ),
            code: result.into(),
        })
    }

    pub(super) fn server_gone(&self) -> bool {
        self.notifications
            .as_ref()
            .is_some_and(|n| n.shut_down.load(Ordering::Acquire))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        match quirks::jack_end(self.server_gone()) {
            JackEnd::Leak => std::mem::forget(self.notifications.take()),
            JackEnd::Close => {
                // SAFETY: an open client, not used again; closing deactivates it first.
                unsafe { (self.jack.jack_client_close)(self.raw.as_ptr()) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_patterns_match_only_that_client() {
        assert_eq!(client_pattern("system"), "^system:");
        assert_eq!(
            client_pattern("Built-in Audio (Analog) 1.0"),
            "^Built-in Audio \\(Analog\\) 1\\.0:"
        );
        assert_eq!(client_of("system:capture_1"), "system");
        assert_eq!(client_of("a2j:Midi Through [14] (capture): Port"), "a2j");
        assert_eq!(client_of("loner"), "loner");
    }
}
