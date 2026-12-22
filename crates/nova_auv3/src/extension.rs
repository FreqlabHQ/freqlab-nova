//! The app extension's entry: the classes first, then `NSExtensionMain`, which connects to
//! the host (or to `pluginkit` and the AudioComponent registrar) and runs the main run loop
//! for the life of the process. On iOS the same program is the container app's, which it
//! runs when it isn't inside an `.appex`.

use std::ffi::{CString, c_char, c_int};

use nova_au_common::entry::AuEntry;

/// Runs the extension process for `entry`; never returns.
pub fn run(entry: &'static AuEntry, class_prefix: &'static str) -> ! {
    // `NSExtensionMain` and `UIApplicationMain` read the process's arguments, as C `main`
    // hands them over.
    let arguments: Vec<CString> = std::env::args_os()
        .filter_map(|argument| CString::new(argument.into_encoded_bytes()).ok())
        .collect();
    let mut pointers: Vec<*mut c_char> = arguments
        .iter()
        .map(|argument| argument.as_ptr().cast_mut())
        .collect();
    pointers.push(std::ptr::null_mut());
    #[cfg(target_os = "ios")]
    if !in_app_extension() {
        std::process::exit(crate::container::run(entry, class_prefix, &mut pointers));
    }
    if crate::classes::register(entry, class_prefix).is_none() {
        log::error!("auv3: the classes for {class_prefix} could not be registered");
        std::process::exit(1);
    }
    let count = c_int::try_from(arguments.len()).unwrap_or(c_int::MAX);
    // SAFETY: argc and a null-terminated argv that outlive the call, which doesn't return.
    let status = unsafe { crate::sys::NSExtensionMain(count, pointers.as_mut_ptr()) };
    std::process::exit(status)
}

/// Whether the process is the app extension (its main bundle is an `.appex`), not the app
/// that contains it.
#[cfg(target_os = "ios")]
fn in_app_extension() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;
    let Some(bundle_class) = AnyClass::get(c"NSBundle") else {
        return false;
    };
    // SAFETY: Foundation's main bundle and its path, for the call.
    unsafe {
        let bundle: *mut AnyObject = msg_send![bundle_class, mainBundle];
        let Some(bundle) = bundle.as_ref() else {
            return false;
        };
        let path: *mut NSString = msg_send![bundle, bundlePath];
        path.as_ref()
            .is_some_and(|path| path.to_string().ends_with(".appex"))
    }
}
