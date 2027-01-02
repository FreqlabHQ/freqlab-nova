//! An LV2 plugin called through its C interface directly, for what Nova's LV2 host
//! doesn't read: Ardour's MIDNAM interface.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::Mutex;

use nova_lv2_sys::ffi::{
    Descriptor, DescriptorFunction, Feature, MIDNAM_INTERFACE, MidnamInterface, UridMap,
};

/// Every URI mapped so far; a URI's number is its place, from 1.
static URIS: Mutex<Vec<String>> = Mutex::new(Vec::new());

unsafe extern "C" fn map(_handle: *mut c_void, uri: *const c_char) -> u32 {
    // SAFETY: the plugin's NUL-terminated URI.
    let uri = unsafe { CStr::from_ptr(uri) }
        .to_string_lossy()
        .into_owned();
    let mut uris = URIS.lock().unwrap();
    let index = uris
        .iter()
        .position(|known| *known == uri)
        .unwrap_or_else(|| {
            uris.push(uri);
            uris.len() - 1
        });
    index as u32 + 1
}

/// The MIDNAM document and model of plugin `uri` in `bundle`, from a fresh instance;
/// `None` when it offers no MIDNAM interface.
pub(crate) fn midnam(bundle: &Path, uri: &str) -> Option<(String, String)> {
    let binary = std::fs::read_dir(bundle)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension().is_some_and(|extension| {
                ["so", "dylib", "dll"].contains(&&*extension.to_string_lossy())
            })
        })
        .unwrap();
    // SAFETY: a plugin library this test built.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    // SAFETY: the LV2 entry point's signature.
    let entry: libloading::Symbol<DescriptorFunction> =
        unsafe { library.get(b"lv2_descriptor\0") }.unwrap();
    let descriptor: &Descriptor = (0..)
        // SAFETY: the plugin's entry point, null past its last plugin.
        .map_while(|index| unsafe { entry(index).as_ref() })
        // SAFETY: each descriptor's URI is a NUL-terminated string.
        .find(|descriptor| unsafe { CStr::from_ptr(descriptor.uri) }.to_bytes() == uri.as_bytes())
        .unwrap_or_else(|| panic!("no {uri}"));
    let mut urid_map = UridMap {
        handle: std::ptr::null_mut(),
        map,
    };
    let feature = Feature {
        uri: c"http://lv2plug.in/ns/ext/urid#map".as_ptr(),
        data: (&raw mut urid_map).cast(),
    };
    let features = [&raw const feature, std::ptr::null()];
    let bundle_path = CString::new(bundle.to_string_lossy().as_bytes()).unwrap();
    // SAFETY: the plugin's functions with live arguments; the instance is freed below.
    unsafe {
        let handle = descriptor.instantiate.unwrap()(
            descriptor,
            48_000.0,
            bundle_path.as_ptr(),
            features.as_ptr(),
        );
        assert!(!handle.is_null(), "{uri} instantiated");
        let interface = descriptor.extension_data.unwrap()(MIDNAM_INTERFACE.as_ptr().cast())
            .cast::<MidnamInterface>()
            .as_ref();
        let found = interface.map(|interface| {
            let take = |text: *mut c_char| {
                assert!(!text.is_null());
                let owned = CStr::from_ptr(text).to_string_lossy().into_owned();
                interface.free.unwrap()(text);
                owned
            };
            (
                take(interface.midnam.unwrap()(handle)),
                take(interface.model.unwrap()(handle)),
            )
        });
        descriptor.cleanup.unwrap()(handle);
        found
    }
}
