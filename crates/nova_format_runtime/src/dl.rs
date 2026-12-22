//! System libraries opened at run time, so that a build needs none of their development
//! packages and runs on a system that lacks one (what the library offers is then
//! unavailable).

/// Declares a struct of function pointers resolved from `$soname` on first use and kept
/// for the process's lifetime: such libraries start threads of their own that may outlive
/// any one client, so they are never unloaded.
///
/// Each field is named after the C function and has its C type, written by hand from the
/// library's documented ABI; that the type matches is the declaration's responsibility.
/// `Name::get()` answers the loaded library, or why it could not be loaded (logged once).
/// The fields and `get` are `pub(super)`: declare the library in the module that holds
/// its other bindings.
#[macro_export]
macro_rules! system_library {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident = $soname:literal {
            $( $func:ident: $ty:ty, )*
        }
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $( pub(super) $func: $ty, )*
        }

        impl $name {
            /// The library, or why it could not be loaded (logged once).
            pub(super) fn get() -> Result<&'static $name, &'static str> {
                static LIBRARY: std::sync::OnceLock<Result<$name, String>> =
                    std::sync::OnceLock::new();
                LIBRARY
                    .get_or_init(|| {
                        let loaded = Self::load();
                        if let Err(error) = &loaded {
                            $crate::__private::log::info!(
                                "{} is not usable: {error}",
                                $soname
                            );
                        }
                        loaded
                    })
                    .as_ref()
                    .map_err(String::as_str)
            }

            fn load() -> Result<$name, String> {
                // SAFETY: a system library found by its soname, whose initialisers have
                // no preconditions.
                let library = unsafe { $crate::__private::libloading::Library::new($soname) }
                    .map_err(|error| error.to_string())?;
                let loaded = $name {
                    $(
                        // SAFETY: the field's type is the C function's, as the
                        // declaration states it from the library's ABI.
                        $func: *unsafe {
                            library.get::<$ty>(concat!(stringify!($func), "\0").as_bytes())
                        }
                        .map_err(|error| format!("{}: {error}", stringify!($func)))?,
                    )*
                };
                // The pointers stay valid only while the library is loaded: forever.
                std::mem::forget(library);
                Ok(loaded)
            }
        }
    };
}
