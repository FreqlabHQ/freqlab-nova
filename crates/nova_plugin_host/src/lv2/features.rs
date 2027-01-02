//! What the host gives a plugin when it makes an instance (LV2 "features"): URIs mapped
//! to numbers and back, and the options a plugin reads its sample rate and block sizes
//! from.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Mutex;

use std::sync::Arc;

use super::ffi::{Feature, OptionsOption, UridMap, UridUnmap};
use super::logging::Log;
use super::paths::Paths;

pub(crate) const URID_MAP: &str = "http://lv2plug.in/ns/ext/urid#map";
pub(crate) const URID_UNMAP: &str = "http://lv2plug.in/ns/ext/urid#unmap";
pub(crate) const OPTIONS: &str = "http://lv2plug.in/ns/ext/options#options";
pub(crate) const BOUNDED_BLOCK_LENGTH: &str =
    "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength";
/// The host runs plugins live (in time with audio hardware).
const IS_LIVE: &str = "http://lv2plug.in/ns/lv2core#isLive";
/// A plugin that can't take the same buffer in and out: this host never gives it one.
const IN_PLACE_BROKEN: &str = "http://lv2plug.in/ns/lv2core#inPlaceBroken";

const SAMPLE_RATE: &str = "http://lv2plug.in/ns/ext/parameters#sampleRate";
const MIN_BLOCK: &str = "http://lv2plug.in/ns/ext/buf-size#minBlockLength";
const MAX_BLOCK: &str = "http://lv2plug.in/ns/ext/buf-size#maxBlockLength";
const NOMINAL_BLOCK: &str = "http://lv2plug.in/ns/ext/buf-size#nominalBlockLength";
const SEQUENCE_SIZE: &str = "http://lv2plug.in/ns/ext/buf-size#sequenceSize";
const ATOM_FLOAT: &str = "http://lv2plug.in/ns/ext/atom#Float";
const ATOM_INT: &str = "http://lv2plug.in/ns/ext/atom#Int";

/// The bytes of an atom sequence buffer the host gives a plugin (events in or out), unless
/// a port asks for more.
pub(crate) const SEQUENCE_BYTES: usize = 64 * 1024;

/// Whether the host can give a plugin that requires `feature` what it needs.
pub(crate) fn supported(feature: &str) -> bool {
    [
        URID_MAP,
        URID_UNMAP,
        OPTIONS,
        BOUNDED_BLOCK_LENGTH,
        IS_LIVE,
        IN_PLACE_BROKEN,
        super::worker::SCHEDULE,
        super::paths::MAP_PATH,
        super::paths::MAKE_PATH,
        super::paths::FREE_PATH,
        super::logging::LOG,
    ]
    .contains(&feature)
}

/// URIs as numbers, the same for every instance in the process, never forgotten: a plugin
/// may keep a number for its life.
struct Urids {
    numbers: HashMap<String, u32>,
    /// Each number's URI (number `n` at `n - 1`), boxed so the text a plugin is handed
    /// stays where it is.
    uris: Vec<Box<CStr>>,
}

static URIDS: Mutex<Option<Urids>> = Mutex::new(None);

/// `uri`'s number (from 1), made on first use; 0 for one that isn't UTF-8.
pub(crate) fn map(uri: &str) -> u32 {
    let mut urids = URIDS.lock().unwrap_or_else(|poison| poison.into_inner());
    let urids = urids.get_or_insert_with(|| Urids {
        numbers: HashMap::new(),
        uris: Vec::new(),
    });
    if let Some(number) = urids.numbers.get(uri) {
        return *number;
    }
    let Ok(text) = CString::new(uri) else {
        return 0;
    };
    urids.uris.push(text.into_boxed_c_str());
    let number = urids.uris.len() as u32;
    urids.numbers.insert(uri.to_owned(), number);
    number
}

/// The URI of `number`, if one was mapped to it.
pub(crate) fn unmap(number: u32) -> Option<String> {
    let urids = URIDS.lock().unwrap_or_else(|poison| poison.into_inner());
    let text = urids.as_ref()?.uris.get(number.checked_sub(1)? as usize)?;
    Some(text.to_string_lossy().into_owned())
}

pub(crate) unsafe extern "C" fn map_callback(_handle: *mut c_void, uri: *const c_char) -> u32 {
    if uri.is_null() {
        return 0;
    }
    // SAFETY: a NUL-terminated string the plugin keeps valid for the call.
    let Ok(uri) = unsafe { CStr::from_ptr(uri) }.to_str() else {
        return 0;
    };
    map(uri)
}

pub(crate) unsafe extern "C" fn unmap_callback(_handle: *mut c_void, number: u32) -> *const c_char {
    let urids = URIDS.lock().unwrap_or_else(|poison| poison.into_inner());
    urids
        .as_ref()
        .and_then(|urids| urids.uris.get(number.checked_sub(1)? as usize))
        // The boxed text outlives the lock: it is never freed.
        .map_or(std::ptr::null(), |text| text.as_ptr())
}

/// The option values, at addresses that stay put for the instance's life.
#[repr(C)]
struct Values {
    sample_rate: f32,
    min_block: i32,
    max_block: i32,
    nominal_block: i32,
    sequence_size: i32,
}

/// Everything an instance is given, kept alive as long as it is.
pub(crate) struct Features {
    _map: Box<UridMap>,
    _unmap: Box<UridUnmap>,
    _values: Box<Values>,
    _options: Box<[OptionsOption]>,
    _uris: Vec<CString>,
    _list: Vec<Feature>,
    _paths: Arc<Paths>,
    _log: Arc<Log>,
    /// The null-terminated list `instantiate` takes.
    pointers: Vec<*const Feature>,
}

impl Features {
    /// The features for an instance running at `sample_rate` in blocks of at most
    /// `max_block` frames, scheduling work through `schedule` (a worker's, which outlives
    /// the instance), naming its state's files through `paths` and logging to `log`.
    pub(crate) fn new(
        sample_rate: f64,
        max_block: u32,
        sequence_bytes: usize,
        schedule: *mut c_void,
        (paths, log): (Arc<Paths>, Arc<Log>),
    ) -> Self {
        let mut mapper = Box::new(UridMap {
            handle: std::ptr::null_mut(),
            map: map_callback,
        });
        let mut unmapper = Box::new(UridUnmap {
            handle: std::ptr::null_mut(),
            unmap: unmap_callback,
        });
        let max_block = max_block.min(i32::MAX as u32) as i32;
        let values = Box::new(Values {
            sample_rate: sample_rate as f32,
            min_block: 0,
            max_block,
            nominal_block: max_block,
            sequence_size: sequence_bytes.min(i32::MAX as usize) as i32,
        });
        let option = |key: &str, kind: &str, value: *const c_void, size: usize| OptionsOption {
            context: 0,
            subject: 0,
            key: map(key),
            size: size as u32,
            value_type: map(kind),
            value,
        };
        let int = size_of::<i32>();
        let options: Box<[OptionsOption]> = Box::new([
            option(
                SAMPLE_RATE,
                ATOM_FLOAT,
                (&values.sample_rate as *const f32).cast(),
                size_of::<f32>(),
            ),
            option(
                MIN_BLOCK,
                ATOM_INT,
                (&values.min_block as *const i32).cast(),
                int,
            ),
            option(
                MAX_BLOCK,
                ATOM_INT,
                (&values.max_block as *const i32).cast(),
                int,
            ),
            option(
                NOMINAL_BLOCK,
                ATOM_INT,
                (&values.nominal_block as *const i32).cast(),
                int,
            ),
            option(
                SEQUENCE_SIZE,
                ATOM_INT,
                (&values.sequence_size as *const i32).cast(),
                int,
            ),
            OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                value_type: 0,
                value: std::ptr::null(),
            },
        ]);
        let given: [(&str, *mut c_void); 7] = [
            (URID_MAP, (&mut *mapper as *mut UridMap).cast()),
            (URID_UNMAP, (&mut *unmapper as *mut UridUnmap).cast()),
            (OPTIONS, options.as_ptr().cast_mut().cast()),
            (BOUNDED_BLOCK_LENGTH, std::ptr::null_mut()),
            (IS_LIVE, std::ptr::null_mut()),
            (IN_PLACE_BROKEN, std::ptr::null_mut()),
            (super::worker::SCHEDULE, schedule),
        ];
        let uris: Vec<CString> = given
            .iter()
            .filter_map(|(uri, _)| CString::new(*uri).ok())
            .collect();
        let list: Vec<Feature> = uris
            .iter()
            .zip(given)
            .map(|(uri, (_, data))| Feature {
                uri: uri.as_ptr(),
                data,
            })
            .collect();
        let mut pointers: Vec<*const Feature> = list
            .iter()
            .map(|f| f as *const Feature)
            .chain(paths.features())
            .chain(std::iter::once(log.feature()))
            .collect();
        pointers.push(std::ptr::null());
        Self {
            _map: mapper,
            _unmap: unmapper,
            _values: values,
            _options: options,
            _uris: uris,
            _list: list,
            _paths: paths,
            _log: log,
            pointers,
        }
    }

    /// The list for `instantiate`, valid while `self` is.
    pub(crate) fn as_ptr(&self) -> *const *const Feature {
        self.pointers.as_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_keeps_its_number_and_comes_back_from_it() {
        let first = map("urn:nova:test:one");
        assert!(first > 0);
        assert_eq!(map("urn:nova:test:one"), first);
        assert_ne!(map("urn:nova:test:two"), first);
        assert_eq!(unmap(first).as_deref(), Some("urn:nova:test:one"));
        assert_eq!(unmap(0), None);
        assert_eq!(unmap(u32::MAX), None);
    }

    #[test]
    fn the_features_list_ends_with_null_and_names_every_feature() {
        let dir = std::env::temp_dir().join("nova-lv2-features-test");
        let features = Features::new(
            48_000.0,
            512,
            SEQUENCE_BYTES,
            std::ptr::null_mut(),
            (Arc::new(Paths::new(dir)), Arc::new(Log::new())),
        );
        let mut named = Vec::new();
        // SAFETY: the list `Features` built, null-terminated, alive here.
        unsafe {
            let mut at = features.as_ptr();
            while !(*at).is_null() {
                named.push(CStr::from_ptr((**at).uri).to_string_lossy().into_owned());
                at = at.add(1);
            }
        }
        assert!(named.iter().all(|uri| supported(uri)), "{named:?}");
        assert_eq!(named.len(), 11);
    }
}
