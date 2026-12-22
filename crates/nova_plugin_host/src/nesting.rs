//! Plugins that host plugins: the hosting chain and its recursion guard.
//!
//! A plugin that hosts plugins (a rack, a chain, a wrapper) can be asked to load itself,
//! directly or through a preset that leads back to it, and then every instance loads
//! another until the process runs out of memory or stack. [`HostingChain`] is the list of
//! plugin IDs from the outermost hosted plugin down to the one asking, with
//! [`NestingLimits`]; [`HostingChain::child`] refuses a load that would go deeper than
//! `max_depth` or have one plugin ID more than `max_same_plugin` times, with a
//! [`RecursionError`] naming the whole chain. [`load_nested`] is [`ClapInstance::load`]
//! behind that check.
//!
//! # Why the chain travels the way it does
//!
//! Every plugin binary links its own copy of this crate, so a `static` or thread-local
//! here is per binary: a rack in a host can't see the host's chain through one. The chain
//! therefore travels two ways:
//!
//! - **Through the host** (across binaries): a host offers the
//!   [`HOSTING_CHAIN_EXTENSION`] CLAP host extension, which lists the chain down to the
//!   plugin it hosts and the limits; a hosting plugin reads its own host's chain with
//!   [`HostingChain::from_clap_host`] and checks its children against it. This is exact
//!   per instance and works between different builds. A process-wide registry keyed by
//!   thread or by an environment variable isn't: two racks loading on two threads, or a
//!   host loading on one thread and calling on another, would see each other's chains.
//!   The cost is that the hosting plugin needs its `clap_host`, which Nova's runtime
//!   doesn't hand a plain `Dsp` plugin.
//! - **Within one binary** (a rack hosting a rack built from the same library, which the
//!   OS loads once): [`load_nested`] publishes the child's chain in a thread-local for the
//!   duration of the child's creation, and the child reads it with
//!   [`HostingChain::inherited`] while it is created. CLAP creates and initialises a
//!   plugin on the calling thread, so this is exact too. A plugin loading itself is the
//!   same binary, so the endless self-load is always caught here, even when the outer host
//!   offers no extension.
//!
//! Two other ways don't work. `dlsym(RTLD_DEFAULT, ...)` for a symbol the first copy owns:
//! plugin binaries are loaded `RTLD_LOCAL`, so their symbols aren't in the default scope,
//! and each copy would need to find "the first" one anyway. An environment variable set
//! around the load: process-wide and racy, since `setenv` while another thread reads the
//! environment is undefined behaviour on most C libraries.

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};

use clap_sys::host::clap_host;

use crate::error::HostError;
use crate::host::HostInfo;
use crate::instance::ClapInstance;

/// The CLAP host extension carrying the hosting chain: a
/// [`clap_host_nova_hosting_chain`].
pub const HOSTING_CHAIN_EXTENSION: &CStr = c"com.freqlab.nova.hosting-chain/1";

/// How deep plugins may host plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NestingLimits {
    /// Most plugins in one chain, the outermost hosted plugin counting as 1.
    pub max_depth: usize,
    /// Most times one plugin ID may appear in a chain. 2 lets a rack hold another rack
    /// (a sub-chain) and stops a preset that leads back to itself at the third level.
    pub max_same_plugin: usize,
}

impl Default for NestingLimits {
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_same_plugin: 2,
        }
    }
}

/// Which limit a load would have broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecursionLimit {
    /// [`NestingLimits::max_depth`].
    Depth(usize),
    /// [`NestingLimits::max_same_plugin`].
    SamePlugin(usize),
}

/// A load refused by the recursion guard ([`HostError::Recursion`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecursionError {
    /// The chain the load would have made: outermost first, the refused plugin last.
    pub chain: Vec<String>,
    /// The limit the load would have broken.
    pub limit: RecursionLimit,
}

impl fmt::Display for RecursionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let refused = self.chain.last().map_or("", String::as_str);
        let chain = self.chain.join(" > ");
        match self.limit {
            RecursionLimit::Depth(limit) => write!(
                f,
                "recursion guard: refused to load {refused}: the hosting chain {chain} would \
                 be {} plugins deep (limit {limit})",
                self.chain.len()
            ),
            RecursionLimit::SamePlugin(limit) => write!(
                f,
                "recursion guard: refused to load {refused}: it would appear {} times in the \
                 hosting chain {chain} (limit {limit})",
                self.chain.iter().filter(|id| *id == refused).count()
            ),
        }
    }
}

impl std::error::Error for RecursionError {}

/// The plugin IDs from the outermost hosted plugin down to the current one, and the
/// limits every load below it is checked against. [`HostingChain::default`] is the chain
/// of a host that isn't a plugin: empty, with the default limits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostingChain {
    ids: Vec<String>,
    limits: NestingLimits,
}

thread_local! {
    /// The chains of plugins this thread is creating through [`load_nested`], innermost
    /// last (a plugin created inside another's creation pushes a second one).
    static CREATING: RefCell<Vec<Arc<HostingChain>>> = const { RefCell::new(Vec::new()) };
}

/// Pops what [`load_nested`] pushed, also when the load unwinds.
struct Creating;

impl Drop for Creating {
    fn drop(&mut self) {
        CREATING.with(|stack| stack.borrow_mut().pop());
    }
}

impl HostingChain {
    /// An empty chain (the outermost host) with `limits`.
    pub fn new(limits: NestingLimits) -> Self {
        Self {
            ids: Vec::new(),
            limits,
        }
    }

    /// The same chain under other limits.
    pub fn with_limits(mut self, limits: NestingLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Outermost first; the plugin this chain belongs to is last.
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    /// How many plugins deep this is (0 for the outermost host).
    pub fn depth(&self) -> usize {
        self.ids.len()
    }

    /// The limits loads below this chain are checked against.
    pub fn limits(&self) -> NestingLimits {
        self.limits
    }

    /// The chain of a child with `plugin_id`, or why loading it would recurse too far.
    ///
    /// # Errors
    ///
    /// [`RecursionError`] if the child's chain would be deeper than
    /// [`NestingLimits::max_depth`] or hold `plugin_id` more than
    /// [`NestingLimits::max_same_plugin`] times.
    pub fn child(&self, plugin_id: &str) -> Result<Self, RecursionError> {
        let mut ids = self.ids.clone();
        ids.push(plugin_id.to_owned());
        if ids.len() > self.limits.max_depth {
            return Err(RecursionError {
                chain: ids,
                limit: RecursionLimit::Depth(self.limits.max_depth),
            });
        }
        let same = ids.iter().filter(|id| *id == plugin_id).count();
        if same > self.limits.max_same_plugin {
            return Err(RecursionError {
                chain: ids,
                limit: RecursionLimit::SamePlugin(self.limits.max_same_plugin),
            });
        }
        Ok(Self {
            ids,
            limits: self.limits,
        })
    }

    /// The chain a parent in this binary gave the plugin being created on this thread
    /// ([`load_nested`]), ending with the plugin's own ID. Read it while the plugin is
    /// created (its factory's `create_plugin` or `init`); `None` outside a nested load.
    pub fn inherited() -> Option<Self> {
        CREATING.with(|stack| stack.borrow().last().map(|chain| (**chain).clone()))
    }

    /// [`inherited`](Self::inherited), else the chain a host put in this process's
    /// environment ([`HOSTING_CHAIN_ENV`]) when it started it to run one plugin out of
    /// process: the chain then continues across the process boundary.
    pub fn inherited_or_env() -> Option<Self> {
        Self::inherited().or_else(|| Self::from_env_text(&std::env::var(HOSTING_CHAIN_ENV).ok()?))
    }

    /// The chain as [`HOSTING_CHAIN_ENV`] carries it: `max_depth max_same_plugin`, then
    /// one ID per line.
    pub fn to_env_text(&self) -> String {
        let mut text = format!("{} {}", self.limits.max_depth, self.limits.max_same_plugin);
        for id in &self.ids {
            text.push('\n');
            text.push_str(id);
        }
        text
    }

    /// Reads [`to_env_text`](Self::to_env_text); `None` for anything else (or past the
    /// limits [`from_clap_host`](Self::from_clap_host) applies).
    pub fn from_env_text(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let mut limits = lines.next()?.split(' ').map(str::parse::<usize>);
        let (max_depth, max_same_plugin) = (limits.next()?.ok()?, limits.next()?.ok()?);
        let ids: Vec<String> = lines.map(str::to_owned).collect();
        if ids.len() > MAX_CHAIN
            || ids
                .iter()
                .any(|id| id.is_empty() || id.len() >= MAX_ID_BYTES)
        {
            return None;
        }
        Some(Self {
            ids,
            limits: NestingLimits {
                max_depth,
                max_same_plugin,
            },
        })
    }

    /// The chain the host of a plugin offers through [`HOSTING_CHAIN_EXTENSION`], ending
    /// with that plugin's ID; `None` when the host doesn't offer it or answers nonsense.
    ///
    /// # Safety
    ///
    /// `host` must be null or the `clap_host` the plugin was created with, used on a
    /// thread CLAP allows `get_extension` on.
    pub unsafe fn from_clap_host(host: *const clap_host) -> Option<Self> {
        // SAFETY: the caller passes its own clap_host (or null).
        let host_ref = unsafe { host.as_ref() }?;
        let get_extension = host_ref.get_extension?;
        // SAFETY: a NUL-terminated ID; the host returns its extension or null.
        let ext = unsafe { get_extension(host, HOSTING_CHAIN_EXTENSION.as_ptr()) }
            as *const clap_host_nova_hosting_chain;
        // SAFETY: a non-null answer to this ID is a clap_host_nova_hosting_chain.
        let ext = unsafe { ext.as_ref() }?;
        let (count, get, limits) = (ext.count?, ext.get?, ext.limits?);
        // SAFETY: the host's own functions, called with its own pointer.
        let count = unsafe { count(host) };
        // A host claiming more than any limit would allow is broken; don't allocate for it.
        if count as usize > MAX_CHAIN {
            return None;
        }
        let mut ids = Vec::with_capacity(count as usize);
        let mut buffer = [0 as c_char; MAX_ID_BYTES];
        for index in 0..count {
            buffer.fill(0);
            // SAFETY: a writable buffer of the size passed.
            if !unsafe { get(host, index, buffer.as_mut_ptr(), MAX_ID_BYTES as u32) } {
                return None;
            }
            // The last byte stays NUL whatever the host wrote before it.
            buffer[MAX_ID_BYTES - 1] = 0;
            // SAFETY: NUL-terminated within the buffer (forced above).
            let id = unsafe { CStr::from_ptr(buffer.as_ptr()) };
            ids.push(id.to_str().ok()?.to_owned());
        }
        let (mut max_depth, mut max_same_plugin) = (0_u32, 0_u32);
        // SAFETY: two writable u32s.
        unsafe { limits(host, &mut max_depth, &mut max_same_plugin) };
        Some(Self {
            ids,
            limits: NestingLimits {
                max_depth: max_depth as usize,
                max_same_plugin: max_same_plugin as usize,
            },
        })
    }
}

/// The environment variable that carries a [`HostingChain`] into a helper process
/// started to host one plugin ([`HostingChain::inherited_or_env`]).
pub const HOSTING_CHAIN_ENV: &str = "NOVA_HOSTING_CHAIN";

/// Longest chain [`HostingChain::from_clap_host`] accepts.
const MAX_CHAIN: usize = 1024;
/// Longest plugin ID it reads (CLAP IDs are short reverse-DNS strings).
const MAX_ID_BYTES: usize = 256;

/// A plugin loaded by [`load_nested`], with its chain. Keep the two together: the chain
/// is what [`HOSTING_CHAIN_EXTENSION`] answers for this instance's host while it lives.
#[derive(Debug)]
pub struct NestedInstance {
    /// The loaded plugin.
    pub instance: ClapInstance,
    /// Its hosting chain, ending with its own ID.
    pub chain: Arc<HostingChain>,
}

/// [`ClapInstance::load`] for a plugin that hosts plugins: checks `plugin_id` against
/// `parent` (the hosting plugin's own chain) first, then loads it with the child's chain
/// published for it ([`HostingChain::inherited`] in the same binary,
/// [`HOSTING_CHAIN_EXTENSION`] for a host that answers it).
///
/// # Errors
///
/// [`HostError::Recursion`] if [`HostingChain::child`] refuses the load; otherwise as
/// [`ClapInstance::load`].
pub fn load_nested(
    path: &Path,
    plugin_id: &str,
    info: &HostInfo,
    parent: &HostingChain,
) -> Result<NestedInstance, HostError> {
    let chain = Arc::new(parent.child(plugin_id).map_err(HostError::Recursion)?);
    CREATING.with(|stack| stack.borrow_mut().push(chain.clone()));
    let creating = Creating;
    let instance = ClapInstance::load(path, plugin_id, info);
    drop(creating);
    Ok(NestedInstance {
        instance: instance?,
        chain,
    })
}

/// `clap_host_nova_hosting_chain`, the [`HOSTING_CHAIN_EXTENSION`] struct:
///
/// ```c
/// typedef struct clap_host_nova_hosting_chain {
///    // [thread-safe] How many IDs the chain has: the outermost hosted plugin first, the
///    // plugin asking last.
///    uint32_t(CLAP_ABI *count)(const clap_host_t *host);
///    // [thread-safe] Copies ID `index` NUL-terminated into `buffer` (`capacity` bytes);
///    // false if `index` is out of range or the ID doesn't fit.
///    bool(CLAP_ABI *get)(const clap_host_t *host, uint32_t index, char *buffer,
///                        uint32_t capacity);
///    // [thread-safe] The limits the plugin should check its own children against.
///    void(CLAP_ABI *limits)(const clap_host_t *host, uint32_t *max_depth,
///                           uint32_t *max_same_plugin);
/// } clap_host_nova_hosting_chain_t;
/// ```
#[repr(C)]
#[derive(Debug)]
pub struct clap_host_nova_hosting_chain {
    /// How many IDs the chain has.
    pub count: Option<unsafe extern "C" fn(host: *const clap_host) -> u32>,
    /// Copies ID `index` NUL-terminated into `buffer`; false if out of range or too long.
    pub get: Option<
        unsafe extern "C" fn(
            host: *const clap_host,
            index: u32,
            buffer: *mut c_char,
            capacity: u32,
        ) -> bool,
    >,
    /// Writes the limits the plugin should check its own children against.
    pub limits: Option<
        unsafe extern "C" fn(
            host: *const clap_host,
            max_depth: *mut u32,
            max_same_plugin: *mut u32,
        ),
    >,
}

static HOSTING_CHAIN: clap_host_nova_hosting_chain = clap_host_nova_hosting_chain {
    count: Some(chain_count),
    get: Some(chain_get),
    limits: Some(chain_limits),
};

/// Which chain each `clap_host` answers for. A host is bound to the chain being created
/// on the thread the first time its plugin asks (CLAP plugins ask in `init`, on the
/// creating thread); entries whose instance is gone are dropped as new ones come.
static BOUND: Mutex<Vec<(usize, Weak<HostingChain>)>> = Mutex::new(Vec::new());

fn bound(host: *const clap_host) -> Option<Arc<HostingChain>> {
    let key = host as usize;
    let mut bound = BOUND.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(chain) = bound
        .iter()
        .find(|(entry, _)| *entry == key)
        .and_then(|(_, chain)| chain.upgrade())
    {
        return Some(chain);
    }
    let creating = CREATING.with(|stack| stack.borrow().last().cloned())?;
    // A dead entry for this address belonged to an instance that was freed and whose
    // clap_host memory was reused: replace it with the one being created.
    bound.retain(|(entry, chain)| *entry != key && chain.strong_count() > 0);
    bound.push((key, Arc::downgrade(&creating)));
    Some(creating)
}

/// The [`HOSTING_CHAIN_EXTENSION`] for a host's `get_extension`: the extension struct
/// when `host`'s plugin was loaded through [`load_nested`] (and its instance lives), null
/// otherwise.
pub fn hosting_chain_extension(host: *const clap_host) -> *const c_void {
    if bound(host).is_some() {
        &HOSTING_CHAIN as *const clap_host_nova_hosting_chain as *const c_void
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn chain_count(host: *const clap_host) -> u32 {
    bound(host).map_or(0, |chain| chain.ids.len() as u32)
}

unsafe extern "C" fn chain_get(
    host: *const clap_host,
    index: u32,
    buffer: *mut c_char,
    capacity: u32,
) -> bool {
    let Some(chain) = bound(host) else {
        return false;
    };
    let Some(id) = chain.ids.get(index as usize) else {
        return false;
    };
    let bytes = id.as_bytes();
    if buffer.is_null() || bytes.len() + 1 > capacity as usize || bytes.contains(&0) {
        return false;
    }
    // SAFETY: the plugin gave a buffer of `capacity` bytes, and the ID and its NUL fit.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), buffer, bytes.len());
        *buffer.add(bytes.len()) = 0;
    }
    true
}

unsafe extern "C" fn chain_limits(
    host: *const clap_host,
    max_depth: *mut u32,
    max_same_plugin: *mut u32,
) {
    let limits = bound(host).map(|chain| chain.limits).unwrap_or_default();
    let clamp = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    // SAFETY: the plugin passes writable u32s (or null, skipped).
    unsafe {
        if let Some(depth) = max_depth.as_mut() {
            *depth = clamp(limits.max_depth);
        }
        if let Some(same) = max_same_plugin.as_mut() {
            *same = clamp(limits.max_same_plugin);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(max_depth: usize, max_same_plugin: usize) -> NestingLimits {
        NestingLimits {
            max_depth,
            max_same_plugin,
        }
    }

    #[test]
    fn a_chain_crosses_a_process_boundary_as_text() {
        let chain = HostingChain::new(limits(5, 2))
            .child("rack")
            .unwrap()
            .child("rack")
            .unwrap();
        let back = HostingChain::from_env_text(&chain.to_env_text()).unwrap();
        assert_eq!(back, chain);
        assert!(
            back.child("rack").is_err(),
            "the helper's rack can't host a third"
        );
        for bad in ["", "x y", "5", &format!("5 2\n{}", "a".repeat(300))] {
            assert_eq!(HostingChain::from_env_text(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_chain_deeper_than_the_limit_is_refused_with_the_whole_chain() {
        let root = HostingChain::new(limits(2, 8));
        let a = root.child("a").unwrap();
        let b = a.child("b").unwrap();
        assert_eq!(b.ids(), ["a", "b"]);
        assert_eq!(b.depth(), 2);
        let error = b.child("c").unwrap_err();
        assert_eq!(error.chain, ["a", "b", "c"]);
        assert_eq!(error.limit, RecursionLimit::Depth(2));
        let text = error.to_string();
        assert!(
            text.contains("a > b > c") && text.contains("limit 2"),
            "{text}"
        );
    }

    #[test]
    fn a_plugin_appearing_too_often_is_refused() {
        let root = HostingChain::new(limits(8, 1));
        let rack = root.child("rack").unwrap();
        let error = rack.child("rack").unwrap_err();
        assert_eq!(error.limit, RecursionLimit::SamePlugin(1));
        assert!(error.to_string().contains("2 times"), "{error}");
        // Other plugins are fine, and the default lets a rack hold one rack.
        assert!(rack.child("gain").is_ok());
        let default = HostingChain::default().child("rack").unwrap();
        let inner = default.child("rack").unwrap();
        assert!(inner.child("gain").is_ok());
        assert!(matches!(
            inner.child("rack"),
            Err(RecursionError {
                limit: RecursionLimit::SamePlugin(2),
                ..
            })
        ));
    }

    #[test]
    fn the_inherited_chain_is_the_innermost_one_being_created() {
        assert_eq!(HostingChain::inherited(), None);
        let outer = Arc::new(HostingChain::default().child("outer").unwrap());
        let inner = Arc::new(outer.child("inner").unwrap());
        CREATING.with(|stack| stack.borrow_mut().push(outer.clone()));
        let creating_outer = Creating;
        assert_eq!(HostingChain::inherited().as_ref(), Some(&*outer));
        CREATING.with(|stack| stack.borrow_mut().push(inner.clone()));
        let creating_inner = Creating;
        assert_eq!(HostingChain::inherited().as_ref(), Some(&*inner));
        drop(creating_inner);
        assert_eq!(HostingChain::inherited().as_ref(), Some(&*outer));
        drop(creating_outer);
        assert_eq!(HostingChain::inherited(), None);
    }

    unsafe extern "C" fn fake_get_extension(
        host: *const clap_host,
        id: *const c_char,
    ) -> *const c_void {
        // SAFETY: a NUL-terminated ID.
        if unsafe { CStr::from_ptr(id) } == HOSTING_CHAIN_EXTENSION {
            hosting_chain_extension(host)
        } else {
            std::ptr::null()
        }
    }

    fn fake_host() -> Box<clap_host> {
        Box::new(clap_host {
            clap_version: clap_sys::version::CLAP_VERSION,
            host_data: std::ptr::null_mut(),
            name: c"fake".as_ptr(),
            vendor: c"fake".as_ptr(),
            url: c"".as_ptr(),
            version: c"1".as_ptr(),
            get_extension: Some(fake_get_extension),
            request_restart: None,
            request_process: None,
            request_callback: None,
        })
    }

    #[test]
    fn the_host_extension_hands_the_chain_and_limits_to_the_plugin() {
        let host = fake_host();
        let host_ptr: *const clap_host = &*host;
        // Not created through load_nested: no extension.
        assert!(hosting_chain_extension(host_ptr).is_null());
        // SAFETY: `host_ptr` is the test's `fake_host`, which outlives every call here; a buffer
        // passed with it is as long as the capacity given.
        assert_eq!(unsafe { HostingChain::from_clap_host(host_ptr) }, None);

        let chain = Arc::new(
            HostingChain::new(limits(5, 3))
                .child("com.example.rack")
                .unwrap()
                .child("com.example.inner")
                .unwrap(),
        );
        CREATING.with(|stack| stack.borrow_mut().push(chain.clone()));
        let creating = Creating;
        // The plugin asks during its creation (binding the host)...
        // SAFETY: `host_ptr` is the test's `fake_host`, which outlives every call here; a buffer
        // passed with it is as long as the capacity given.
        let read = unsafe { HostingChain::from_clap_host(host_ptr) }.unwrap();
        drop(creating);
        assert_eq!(read, *chain);
        // ...and gets the same answer later, from any thread.
        let address = host_ptr as usize;
        // SAFETY: `host_ptr` is the test's `fake_host`, which outlives every call here; a buffer
        // passed with it is as long as the capacity given.
        let later = std::thread::spawn(move || unsafe {
            HostingChain::from_clap_host(address as *const clap_host)
        })
        .join()
        .unwrap();
        assert_eq!(later.as_ref(), Some(&*chain));
        // A buffer too small for an ID is refused rather than overrun.
        let mut small = [0 as c_char; 4];
        // SAFETY: `host_ptr` is the test's `fake_host`, which outlives every call here; a buffer
        // passed with it is as long as the capacity given.
        assert!(!unsafe { chain_get(host_ptr, 0, small.as_mut_ptr(), 4) });
        // SAFETY: `host_ptr` is the test's `fake_host`, which outlives every call here; a buffer
        // passed with it is as long as the capacity given.
        assert!(!unsafe { chain_get(host_ptr, 7, small.as_mut_ptr(), 4) });
        // Once the instance (and so its chain) is gone, the host answers nothing.
        drop(chain);
        assert!(hosting_chain_extension(host_ptr).is_null());
        // SAFETY: `host_ptr` is the test's `fake_host`, which outlives every call here; a buffer
        // passed with it is as long as the capacity given.
        assert_eq!(unsafe { HostingChain::from_clap_host(host_ptr) }, None);
    }
}
