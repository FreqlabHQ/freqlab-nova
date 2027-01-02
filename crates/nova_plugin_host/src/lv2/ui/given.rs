//! What the host gives a plugin's UI when it makes one (its features): URIs as numbers,
//! the window to go in, ways to ask for a size, find a port, say a control is being
//! dragged, reach the plugin instance and its extensions, the options it reads, and, for
//! a UI with a window of its own, a way to say the user closed it.

use std::ffi::{CStr, CString, c_char, c_void};

use super::super::features::{OPTIONS, URID_MAP, URID_UNMAP, map, map_callback, unmap_callback};
use super::super::ffi::{Feature, OptionsOption, UridMap, UridUnmap};

pub(super) const PARENT: &str = "http://lv2plug.in/ns/extensions/ui#parent";
pub(super) const RESIZE: &str = "http://lv2plug.in/ns/extensions/ui#resize";
const PORT_MAP: &str = "http://lv2plug.in/ns/extensions/ui#portMap";
const TOUCH: &str = "http://lv2plug.in/ns/extensions/ui#touch";
const IDLE_INTERFACE: &str = "http://lv2plug.in/ns/extensions/ui#idleInterface";
const INSTANCE_ACCESS: &str = "http://lv2plug.in/ns/ext/instance-access";
const DATA_ACCESS: &str = "http://lv2plug.in/ns/ext/data-access";
const EXTERNAL_HOST: &str = "http://kxstudio.sf.net/ns/lv2ext/external-ui#Host";
/// A UI that never leaves: its library stays loaded for the life of the process.
pub(super) const MAKE_RESIDENT: &str = "http://lv2plug.in/ns/extensions/ui#makeResident";
pub(super) const MAKE_SONAME_RESIDENT: &str =
    "http://lv2plug.in/ns/extensions/ui#makeSONameResident";
/// Hints a UI may mark required, though the host has nothing to give for them.
const NO_USER_RESIZE: &str = "http://lv2plug.in/ns/extensions/ui#noUserResize";
const FIXED_SIZE: &str = "http://lv2plug.in/ns/extensions/ui#fixedSize";

pub(super) const SCALE_FACTOR: &str = "http://lv2plug.in/ns/extensions/ui#scaleFactor";
const UPDATE_RATE: &str = "http://lv2plug.in/ns/extensions/ui#updateRate";
const WINDOW_TITLE: &str = "http://lv2plug.in/ns/extensions/ui#windowTitle";
const TRANSIENT_WINDOW: &str = "http://lv2plug.in/ns/extensions/ui#transientWindowId";
const SAMPLE_RATE: &str = "http://lv2plug.in/ns/ext/parameters#sampleRate";
pub(super) const ATOM_FLOAT: &str = "http://lv2plug.in/ns/ext/atom#Float";
const ATOM_LONG: &str = "http://lv2plug.in/ns/ext/atom#Long";
const ATOM_STRING: &str = "http://lv2plug.in/ns/ext/atom#String";

/// `LV2UI_INVALID_PORT_INDEX`.
const NO_PORT: u32 = u32::MAX;

/// Whether the host can give a UI that requires `feature` what it needs.
pub(super) fn supported(feature: &str) -> bool {
    [
        URID_MAP,
        URID_UNMAP,
        OPTIONS,
        PARENT,
        RESIZE,
        PORT_MAP,
        TOUCH,
        IDLE_INTERFACE,
        INSTANCE_ACCESS,
        DATA_ACCESS,
        EXTERNAL_HOST,
        super::super::uris::ui::EXTERNAL,
        MAKE_RESIDENT,
        MAKE_SONAME_RESIDENT,
        NO_USER_RESIZE,
        FIXED_SIZE,
        super::super::logging::LOG,
    ]
    .contains(&feature)
}

/// `LV2UI_Resize`, both ways: the host's for the UI to ask for a size, the UI's for the
/// host to give it one.
#[repr(C)]
pub(super) struct Resize {
    pub(super) handle: *mut c_void,
    pub(super) ui_resize: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
}

/// `LV2UI_Port_Map`.
#[repr(C)]
struct PortMap {
    handle: *mut c_void,
    port_index: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

/// Port symbols and their indexes, where the port map's handle points.
struct Ports(Vec<(CString, u32)>);

/// `LV2UI_Touch`.
#[repr(C)]
struct Touch {
    handle: *mut c_void,
    touch: unsafe extern "C" fn(*mut c_void, u32, bool),
}

/// `LV2_Extension_Data_Feature`: the plugin's own `extension_data`.
#[repr(C)]
struct DataAccess {
    data_access: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

/// `LV2_External_UI_Host`.
#[repr(C)]
struct ExternalHost {
    ui_closed: unsafe extern "C" fn(*mut c_void),
    plugin_human_id: *const c_char,
}

/// The option values, at addresses that stay put for the UI's life.
#[repr(C)]
struct Values {
    scale: f32,
    update_rate: f32,
    sample_rate: f32,
    transient: i64,
}

/// What a UI is made with, besides its controller (the inbox the callbacks fill).
pub(super) struct Setup<'a> {
    /// The window it goes in, for an embedded UI.
    pub(super) parent: Option<*mut c_void>,
    /// The X11 window its own window should stay above, for one that opens a window.
    pub(super) transient: Option<i64>,
    /// The plugin instance, for `instance-access`.
    pub(super) instance: *mut c_void,
    /// The plugin's `extension_data`, for `data-access`.
    pub(super) plugin_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
    /// Port symbols and their indexes, for `portMap`.
    pub(super) ports: Vec<(CString, u32)>,
    pub(super) scale: f32,
    pub(super) sample_rate: f32,
    /// What the host polls the UI at, per second.
    pub(super) update_rate: f32,
    pub(super) title: &'a str,
    /// The log feature, given as it is.
    pub(super) log: *const Feature,
    pub(super) host_resize: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
    pub(super) touch: unsafe extern "C" fn(*mut c_void, u32, bool),
    pub(super) closed: unsafe extern "C" fn(*mut c_void),
}

/// Everything a UI is given, kept alive as long as it is.
pub(super) struct Given {
    _map: Box<UridMap>,
    _unmap: Box<UridUnmap>,
    _resize: Box<Resize>,
    _ports: Box<Ports>,
    _port_map: Box<PortMap>,
    _touch: Box<Touch>,
    _data_access: Box<DataAccess>,
    _external: Box<ExternalHost>,
    _title: CString,
    _values: Box<Values>,
    _options: Box<[OptionsOption]>,
    _uris: Vec<CString>,
    _list: Vec<Feature>,
    /// The null-terminated list `instantiate` takes.
    pointers: Vec<*const Feature>,
}

impl Given {
    /// The features for a UI whose callbacks get `controller`.
    pub(super) fn new(setup: Setup<'_>, controller: *mut c_void) -> Self {
        let mut mapper = Box::new(UridMap {
            handle: std::ptr::null_mut(),
            map: map_callback,
        });
        let mut unmapper = Box::new(UridUnmap {
            handle: std::ptr::null_mut(),
            unmap: unmap_callback,
        });
        let mut resize = Box::new(Resize {
            handle: controller,
            ui_resize: setup.host_resize,
        });
        let mut ports = Box::new(Ports(setup.ports));
        let mut port_map = Box::new(PortMap {
            handle: (&mut *ports as *mut Ports).cast(),
            port_index,
        });
        let mut touch = Box::new(Touch {
            handle: controller,
            touch: setup.touch,
        });
        let mut data_access = Box::new(DataAccess {
            data_access: setup.plugin_data,
        });
        // A title with a NUL in it goes without.
        let title = CString::new(setup.title).unwrap_or_default();
        let mut external = Box::new(ExternalHost {
            ui_closed: setup.closed,
            plugin_human_id: title.as_ptr(),
        });
        let values = Box::new(Values {
            scale: setup.scale,
            update_rate: setup.update_rate,
            sample_rate: setup.sample_rate,
            transient: setup.transient.unwrap_or(0),
        });
        let option = |key: &str, kind: &str, value: *const c_void, size: usize| OptionsOption {
            context: 0,
            subject: 0,
            key: map(key),
            size: size as u32,
            value_type: map(kind),
            value,
        };
        let float = size_of::<f32>();
        let mut options = vec![
            option(
                SCALE_FACTOR,
                ATOM_FLOAT,
                (&values.scale as *const f32).cast(),
                float,
            ),
            option(
                UPDATE_RATE,
                ATOM_FLOAT,
                (&values.update_rate as *const f32).cast(),
                float,
            ),
            option(
                SAMPLE_RATE,
                ATOM_FLOAT,
                (&values.sample_rate as *const f32).cast(),
                float,
            ),
            option(
                WINDOW_TITLE,
                ATOM_STRING,
                title.as_ptr().cast(),
                title.as_bytes_with_nul().len(),
            ),
        ];
        if setup.transient.is_some() {
            options.push(option(
                TRANSIENT_WINDOW,
                ATOM_LONG,
                (&values.transient as *const i64).cast(),
                size_of::<i64>(),
            ));
        }
        options.push(OptionsOption {
            context: 0,
            subject: 0,
            key: 0,
            size: 0,
            value_type: 0,
            value: std::ptr::null(),
        });
        let options = options.into_boxed_slice();
        let external_pointer = (&mut *external as *mut ExternalHost).cast::<c_void>();
        let mut given: Vec<(&str, *mut c_void)> = vec![
            (URID_MAP, (&mut *mapper as *mut UridMap).cast()),
            (URID_UNMAP, (&mut *unmapper as *mut UridUnmap).cast()),
            (OPTIONS, options.as_ptr().cast_mut().cast()),
            (RESIZE, (&mut *resize as *mut Resize).cast()),
            (PORT_MAP, (&mut *port_map as *mut PortMap).cast()),
            (TOUCH, (&mut *touch as *mut Touch).cast()),
            (IDLE_INTERFACE, std::ptr::null_mut()),
        ];
        if !setup.instance.is_null() {
            given.push((INSTANCE_ACCESS, setup.instance));
        }
        if setup.plugin_data.is_some() {
            given.push((DATA_ACCESS, (&mut *data_access as *mut DataAccess).cast()));
        }
        match setup.parent {
            Some(parent) => given.push((PARENT, parent)),
            None => {
                given.push((EXTERNAL_HOST, external_pointer));
                given.push((super::super::uris::ui::EXTERNAL, external_pointer));
            }
        }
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
        let mut pointers: Vec<*const Feature> = list.iter().map(|f| f as *const Feature).collect();
        if !setup.log.is_null() {
            pointers.push(setup.log);
        }
        pointers.push(std::ptr::null());
        Self {
            _map: mapper,
            _unmap: unmapper,
            _resize: resize,
            _ports: ports,
            _port_map: port_map,
            _touch: touch,
            _data_access: data_access,
            _external: external,
            _title: title,
            _values: values,
            _options: options,
            _uris: uris,
            _list: list,
            pointers,
        }
    }

    /// The list for `instantiate`, valid while `self` is.
    pub(super) fn as_ptr(&self) -> *const *const Feature {
        self.pointers.as_ptr()
    }
}

/// `portMap`: the index of the port with a symbol, or `LV2UI_INVALID_PORT_INDEX`.
unsafe extern "C" fn port_index(handle: *mut c_void, symbol: *const c_char) -> u32 {
    if symbol.is_null() {
        return NO_PORT;
    }
    // SAFETY: the ports `Given` keeps alive as long as the UI.
    let Some(Ports(ports)) = (unsafe { handle.cast::<Ports>().as_ref() }) else {
        return NO_PORT;
    };
    // SAFETY: a NUL-terminated string the UI keeps valid for the call.
    let symbol = unsafe { CStr::from_ptr(symbol) };
    ports
        .iter()
        .find(|(name, _)| name.as_c_str() == symbol)
        .map_or(NO_PORT, |(_, index)| *index)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn nothing_sized(_: *mut c_void, _: i32, _: i32) -> i32 {
        0
    }
    unsafe extern "C" fn nothing_touched(_: *mut c_void, _: u32, _: bool) {}
    unsafe extern "C" fn nothing_closed(_: *mut c_void) {}

    fn setup(parent: Option<*mut c_void>) -> Setup<'static> {
        Setup {
            parent,
            transient: None,
            instance: std::ptr::null_mut(),
            plugin_data: None,
            ports: vec![(c"gain".to_owned(), 2), (c"out".to_owned(), 4)],
            scale: 2.0,
            sample_rate: 44_100.0,
            update_rate: 30.0,
            title: "Gain",
            log: std::ptr::null(),
            host_resize: nothing_sized,
            touch: nothing_touched,
            closed: nothing_closed,
        }
    }

    fn named(given: &Given) -> Vec<(String, *mut c_void)> {
        let mut named = Vec::new();
        // SAFETY: the list `Given` built, null-terminated, alive here.
        unsafe {
            let mut at = given.as_ptr();
            while !(*at).is_null() {
                let uri = CStr::from_ptr((**at).uri).to_string_lossy().into_owned();
                named.push((uri, (**at).data));
                at = at.add(1);
            }
        }
        named
    }

    #[test]
    fn an_embedded_ui_gets_its_parent_and_one_with_a_window_the_external_host() {
        let embedded = Given::new(setup(Some(8 as *mut c_void)), std::ptr::null_mut());
        let names: Vec<_> = named(&embedded).into_iter().map(|(uri, _)| uri).collect();
        assert!(names.iter().all(|uri| supported(uri)), "{names:?}");
        assert!(names.iter().any(|uri| uri == PARENT));
        assert!(!names.iter().any(|uri| uri == EXTERNAL_HOST));

        let external = Given::new(setup(None), std::ptr::null_mut());
        let names: Vec<_> = named(&external).into_iter().map(|(uri, _)| uri).collect();
        assert!(!names.iter().any(|uri| uri == PARENT));
        assert!(names.iter().any(|uri| uri == EXTERNAL_HOST));
    }

    #[test]
    fn the_port_map_finds_ports_by_symbol() {
        let given = Given::new(setup(None), std::ptr::null_mut());
        let (_, data) = named(&given)
            .into_iter()
            .find(|(uri, _)| uri == PORT_MAP)
            .unwrap_or_else(|| panic!("no port map"));
        // SAFETY: the port map `Given` made, alive here.
        let map = unsafe { &*data.cast::<PortMap>() };
        // SAFETY: as above, with NUL-terminated symbols.
        unsafe {
            assert_eq!((map.port_index)(map.handle, c"out".as_ptr()), 4);
            assert_eq!((map.port_index)(map.handle, c"gain".as_ptr()), 2);
            assert_eq!((map.port_index)(map.handle, c"nope".as_ptr()), NO_PORT);
            assert_eq!((map.port_index)(map.handle, std::ptr::null()), NO_PORT);
        }
    }

    #[test]
    fn the_options_carry_the_scale_rate_and_title() {
        let given = Given::new(setup(None), std::ptr::null_mut());
        let (_, data) = named(&given)
            .into_iter()
            .find(|(uri, _)| uri == OPTIONS)
            .unwrap_or_else(|| panic!("no options"));
        let mut seen = Vec::new();
        // SAFETY: the options `Given` made, ended by a zero key, alive here.
        unsafe {
            let mut at = data.cast::<OptionsOption>().cast_const();
            while (*at).key != 0 {
                seen.push(((*at).key, (*at).value_type, (*at).value));
                at = at.add(1);
            }
        }
        let find = |key: &str| {
            seen.iter()
                .find(|(found, ..)| *found == map(key))
                .copied()
                .unwrap_or_else(|| panic!("no {key}"))
        };
        let (_, kind, value) = find(SCALE_FACTOR);
        assert_eq!(kind, map(ATOM_FLOAT));
        // SAFETY: a float option's value.
        assert_eq!(unsafe { *value.cast::<f32>() }, 2.0);
        let (_, _, value) = find(SAMPLE_RATE);
        // SAFETY: as above.
        assert_eq!(unsafe { *value.cast::<f32>() }, 44_100.0);
        let (_, kind, value) = find(WINDOW_TITLE);
        assert_eq!(kind, map(ATOM_STRING));
        // SAFETY: a NUL-terminated string option.
        assert_eq!(unsafe { CStr::from_ptr(value.cast()) }, c"Gain");
        assert!(!seen.iter().any(|(key, ..)| *key == map(TRANSIENT_WINDOW)));
    }
}
