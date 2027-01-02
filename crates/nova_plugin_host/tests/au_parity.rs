//! The native AU builds against the clap-wrapper builds of the same examples: the
//! parameters both list with their AU flags and units (and the list committed for each
//! example), the optional properties both answer, the factory presets, state that loads
//! from one into the other, and audio rendered bit-identically from the same input and
//! automation.
//!
//! Both builds register the same AU codes, and AudioToolbox keeps one component per
//! description in a process, so each build is loaded in a child process of this test
//! binary (the `child` test, given a task in `NOVA_AU_PARITY_TASK`) and the results are
//! compared here.
//!
//! Each test uses the release bundles that are there (`nova build --release --target au`
//! with and without `--backend au=wrapper`) and skips, with a note, what isn't.
//! `NOVA_UPDATE_AU_IDS=1` rewrites the committed lists from the native builds.

#![allow(
    clippy::unwrap_used,
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests); what they use depends on the \
              target"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(target_os = "macos")]

mod au_scenarios;
mod common;

use std::path::{Path, PathBuf};

use au_scenarios::{
    ChildTask, assert_same_samples, load, open, render, sample_bytes, samples, save_edited,
};

const EXAMPLES: [(&str, &str); 6] = [
    ("gain", "Nova Gain"),
    ("synth", "Nova Synth"),
    ("arp", "Nova Arp"),
    ("ducker", "Nova Ducker"),
    ("latency-probe", "Nova Latency Probe"),
    ("drive", "Nova Drive"),
];

fn bundle(project: &str, name: &str, native: bool) -> Option<PathBuf> {
    let path = common::bundle_of(project, name, "component", native);
    if path.is_none() {
        eprintln!(
            "SKIP: no {} AU of {project}",
            if native { "native" } else { "wrapper" }
        );
    }
    path
}

fn both(project: &str, name: &str) -> Option<(PathBuf, PathBuf)> {
    Some((bundle(project, name, false)?, bundle(project, name, true)?))
}

/// The bundle's first component, registered for this process, as AudioToolbox reads it.
mod raw {
    use std::ffi::{CStr, c_void};
    use std::path::Path;

    type OsStatus = i32;
    type CfRef = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct Description {
        kind: u32,
        subtype: u32,
        manufacturer: u32,
        flags: u32,
        mask: u32,
    }

    #[repr(C)]
    struct RawParameterInfo {
        name: [u8; 52],
        unit_name: CfRef,
        clump: u32,
        name_string: CfRef,
        unit: u32,
        min: f32,
        max: f32,
        default: f32,
        flags: u32,
    }

    pub(super) struct ParameterInfo {
        pub(super) name: String,
        pub(super) clump: u32,
        pub(super) unit: u32,
        pub(super) min: f32,
        pub(super) max: f32,
        pub(super) default: f32,
        pub(super) flags: u32,
    }

    type Factory = unsafe extern "C" fn(*const Description) -> *mut c_void;

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioComponentRegister(
            description: *const Description,
            name: CfRef,
            version: u32,
            factory: Factory,
        ) -> *mut c_void;
        fn AudioComponentInstanceNew(component: *mut c_void, unit: *mut *mut c_void) -> OsStatus;
        fn AudioComponentInstanceDispose(unit: *mut c_void) -> OsStatus;
        fn AudioUnitGetPropertyInfo(
            unit: *mut c_void,
            id: u32,
            scope: u32,
            element: u32,
            size: *mut u32,
            writable: *mut u8,
        ) -> OsStatus;
        fn AudioUnitGetProperty(
            unit: *mut c_void,
            id: u32,
            scope: u32,
            element: u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> OsStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: CfRef,
            path: *const u8,
            length: isize,
            directory: bool,
        ) -> CfRef;
        fn CFBundleCreate(allocator: CfRef, url: CfRef) -> CfRef;
        fn CFBundleLoadExecutable(bundle: CfRef) -> bool;
        fn CFBundleGetValueForInfoDictionaryKey(bundle: CfRef, key: CfRef) -> CfRef;
        fn CFBundleGetFunctionPointerForName(bundle: CfRef, name: CfRef) -> *const c_void;
        fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
        fn CFDictionaryGetValue(dictionary: CfRef, key: CfRef) -> CfRef;
        fn CFStringCreateWithCString(allocator: CfRef, text: *const i8, encoding: u32) -> CfRef;
        fn CFStringGetCString(text: CfRef, buffer: *mut i8, size: isize, encoding: u32) -> bool;
        fn CFRelease(object: CfRef);
    }

    const UTF8: u32 = 0x0800_0100;

    fn cf(text: &CStr) -> CfRef {
        // SAFETY: a NUL-terminated string.
        unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) }
    }

    fn code(dictionary: CfRef, key: &CStr) -> u32 {
        let key = cf(key);
        let mut text = [0i8; 8];
        // SAFETY: a CFString value of the Info.plist entry.
        unsafe {
            let value = CFDictionaryGetValue(dictionary, key);
            assert!(CFStringGetCString(value, text.as_mut_ptr(), 8, UTF8));
            CFRelease(key);
        }
        let bytes: Vec<u8> = text.iter().take(4).map(|&byte| byte as u8).collect();
        u32::from_be_bytes(bytes.try_into().unwrap())
    }

    pub(super) struct Unit(*mut c_void);

    impl Unit {
        /// Registers the bundle's first component with its factory and opens it.
        pub(super) fn open(path: &Path) -> Self {
            let bytes = path.as_os_str().as_encoded_bytes();
            // SAFETY: CoreFoundation and AudioToolbox calls on the bundle's own entries.
            unsafe {
                let url = CFURLCreateFromFileSystemRepresentation(
                    std::ptr::null(),
                    bytes.as_ptr(),
                    bytes.len() as isize,
                    true,
                );
                let bundle = CFBundleCreate(std::ptr::null(), url);
                CFRelease(url);
                assert!(
                    CFBundleLoadExecutable(bundle),
                    "cannot load {}",
                    path.display()
                );
                let components =
                    CFBundleGetValueForInfoDictionaryKey(bundle, cf(c"AudioComponents"));
                let entry = CFArrayGetValueAtIndex(components, 0);
                let description = Description {
                    kind: code(entry, c"type"),
                    subtype: code(entry, c"subtype"),
                    manufacturer: code(entry, c"manufacturer"),
                    ..Description::default()
                };
                let factory_name = CFDictionaryGetValue(entry, cf(c"factoryFunction"));
                let factory = CFBundleGetFunctionPointerForName(bundle, factory_name);
                assert!(!factory.is_null(), "no factory in {}", path.display());
                let component = AudioComponentRegister(
                    &description,
                    cf(c"AU parity"),
                    1,
                    std::mem::transmute::<*const c_void, Factory>(factory),
                );
                let mut unit = std::ptr::null_mut();
                assert_eq!(AudioComponentInstanceNew(component, &mut unit), 0);
                Self(unit)
            }
        }

        pub(super) fn parameter_ids(&self) -> Vec<u32> {
            let mut size = 0u32;
            let mut writable = 0u8;
            // SAFETY: the unit's parameter list, sized first.
            unsafe {
                assert_eq!(
                    AudioUnitGetPropertyInfo(self.0, 3, 0, 0, &mut size, &mut writable),
                    0
                );
                let mut ids = vec![0u32; size as usize / 4];
                if !ids.is_empty() {
                    assert_eq!(
                        AudioUnitGetProperty(self.0, 3, 0, 0, ids.as_mut_ptr().cast(), &mut size),
                        0
                    );
                }
                ids
            }
        }

        /// The size of global property `id`, or `None` when the unit doesn't answer it.
        pub(super) fn property_size(&self, id: u32) -> Option<u32> {
            let (mut size, mut writable) = (0u32, 0u8);
            // SAFETY: the unit's property info, into two locals.
            let status =
                unsafe { AudioUnitGetPropertyInfo(self.0, id, 0, 0, &mut size, &mut writable) };
            (status == 0).then_some(size)
        }

        /// `AllParameterMIDIMappings`: each mapping's parameter, flags, status and data byte.
        pub(super) fn midi_mappings(&self) -> Vec<(u32, u32, u8, u8)> {
            #[repr(C)]
            #[derive(Clone, Copy, Default)]
            struct Mapping {
                scope: u32,
                element: u32,
                param: u32,
                flags: u32,
                min: f32,
                max: f32,
                status: u8,
                data1: u8,
                reserved: [u8; 2],
                reserved3: u32,
            }
            let Some(mut size) = self.property_size(41) else {
                return Vec::new();
            };
            let mut mappings = vec![Mapping::default(); size as usize / size_of::<Mapping>()];
            if mappings.is_empty() {
                return Vec::new();
            }
            // SAFETY: a buffer of the size the unit gave.
            let status = unsafe {
                AudioUnitGetProperty(self.0, 41, 0, 0, mappings.as_mut_ptr().cast(), &mut size)
            };
            assert_eq!(status, 0);
            mappings
                .iter()
                .map(|m| (m.param, m.flags, m.status, m.data1))
                .collect()
        }

        /// `value` as the unit writes it (`ParameterStringFromValue`) and reads that text
        /// back (`ParameterValueFromString`): `None` when either isn't answered.
        pub(super) fn round_trip(&self, id: u32, value: f32) -> Option<f32> {
            #[repr(C)]
            struct StringFromValue {
                param: u32,
                value: *const f32,
                text: CfRef,
            }
            #[repr(C)]
            struct ValueFromString {
                param: u32,
                text: CfRef,
                value: f32,
            }
            let mut request = StringFromValue {
                param: id,
                value: &value,
                text: std::ptr::null(),
            };
            let mut size = size_of::<StringFromValue>() as u32;
            // SAFETY: the structs AudioUnitProperties.h defines; the text is released below.
            unsafe {
                let status =
                    AudioUnitGetProperty(self.0, 33, 0, 0, (&raw mut request).cast(), &mut size);
                if status != 0 || request.text.is_null() {
                    return None;
                }
                let mut parse = ValueFromString {
                    param: id,
                    text: request.text,
                    value: f32::NAN,
                };
                let mut size = size_of::<ValueFromString>() as u32;
                let status =
                    AudioUnitGetProperty(self.0, 38, 0, 0, (&raw mut parse).cast(), &mut size);
                CFRelease(request.text);
                (status == 0).then_some(parse.value)
            }
        }

        pub(super) fn parameter(&self, id: u32) -> ParameterInfo {
            let mut info = std::mem::MaybeUninit::<RawParameterInfo>::zeroed();
            let mut size = size_of::<RawParameterInfo>() as u32;
            // SAFETY: a ParameterInfo-sized buffer; the name is read, then released when
            // the flag says.
            unsafe {
                assert_eq!(
                    AudioUnitGetProperty(self.0, 4, 0, id, info.as_mut_ptr().cast(), &mut size),
                    0
                );
                let info = info.assume_init();
                let mut text = [0i8; 256];
                let name = if !info.name_string.is_null()
                    && CFStringGetCString(info.name_string, text.as_mut_ptr(), 256, UTF8)
                {
                    CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned()
                } else {
                    String::new()
                };
                if info.flags & (1 << 4) != 0 && !info.name_string.is_null() {
                    CFRelease(info.name_string);
                }
                ParameterInfo {
                    name,
                    clump: info.clump,
                    unit: info.unit,
                    min: info.min,
                    max: info.max,
                    default: info.default,
                    flags: info.flags,
                }
            }
        }
    }

    impl Drop for Unit {
        fn drop(&mut self) {
            // SAFETY: the unit `open` made.
            unsafe { AudioComponentInstanceDispose(self.0) };
        }
    }
}

/// Where `in_child` puts the task for the `child` test.
const TASK_ENV: &str = "NOVA_AU_PARITY_TASK";

/// Runs `task` on `bundle` in the `child` test of a child process.
fn in_child(task: &str, bundle: &Path, input: &[u8]) -> Vec<u8> {
    au_scenarios::in_child(
        TASK_ENV,
        &["--exact", "child", "--nocapture", "--test-threads=1"],
        task,
        bundle,
        input,
    )
}

/// The child's side: one task on one bundle.
#[test]
fn child() {
    let Some(task) = ChildTask::from_env(TASK_ENV) else {
        return;
    };
    let bundle = &task.spec;
    let result: Vec<u8> = match task.kind.as_str() {
        "ids" => id_list(bundle).into_bytes(),
        "units" => units(bundle).into_bytes(),
        "properties" => properties(bundle).into_bytes(),
        "presets" => format!("{:?}", open(bundle).factory_presets()).into_bytes(),
        "save" => save_edited(bundle),
        "load" => load(bundle, &task.input).into_bytes(),
        "render" => sample_bytes(&render(bundle, 64)),
        other => panic!("unknown task {other}"),
    };
    task.answer(&result);
}

/// One line per parameter, in the order the unit lists them: what a session, a mapping
/// or a generic view depends on. Units are checked separately.
fn id_list(path: &Path) -> String {
    let unit = raw::Unit::open(path);
    unit.parameter_ids()
        .into_iter()
        .map(|id| {
            let info = unit.parameter(id);
            format!(
                "{id:#010x} {:?} flags={:#010x} clump={} min={} max={} default={}\n",
                info.name, info.flags, info.clump, info.min, info.max, info.default
            )
        })
        .collect()
}

fn units(path: &Path) -> String {
    let unit = raw::Unit::open(path);
    unit.parameter_ids()
        .into_iter()
        .map(|id| format!("{id} {}\n", unit.parameter(id).unit))
        .collect()
}

/// What hosts read besides the parameter list: which optional properties the unit answers,
/// its MIDI mappings, and each writable parameter's default written as text and read back.
fn properties(path: &Path) -> String {
    const KINDS: [(u32, &str); 3] = [
        (41, "AllParameterMIDIMappings"),
        (1006, "MIDIXMLNames"),
        (60, "RenderContextObserver"),
    ];
    let unit = raw::Unit::open(path);
    let mut out = String::new();
    for (id, name) in KINDS {
        out += &format!("{name}: {}\n", unit.property_size(id).is_some());
    }
    out += &format!("mappings: {:?}\n", unit.midi_mappings());
    for id in unit.parameter_ids() {
        let info = unit.parameter(id);
        // Readable and writable: a visible control, not a meter or a placeholder.
        if info.flags & (3 << 30) != 3 << 30 {
            continue;
        }
        let back = unit.round_trip(id, info.default);
        out += &format!("{id} {} -> {back:?}\n", info.default);
    }
    out
}

fn fixture(project: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/au-ids")
        .join(format!("{project}.txt"))
}

#[test]
fn both_builds_list_the_committed_parameters() {
    let update = std::env::var_os("NOVA_UPDATE_AU_IDS").is_some_and(|value| value == "1");
    for (project, name) in EXAMPLES {
        let committed = fixture(project);
        if update && let Some(native) = bundle(project, name, true) {
            std::fs::create_dir_all(committed.parent().unwrap()).unwrap();
            std::fs::write(&committed, in_child("ids", &native, &[])).unwrap();
        }
        let Ok(expected) = std::fs::read_to_string(&committed) else {
            panic!("no committed parameter list {}", committed.display());
        };
        for native in [false, true] {
            if let Some(path) = bundle(project, name, native) {
                assert_eq!(
                    without_display_curves(
                        &String::from_utf8(in_child("ids", &path, &[])).unwrap()
                    ),
                    without_display_curves(&expected),
                    "{project} ({}) differs from {}",
                    if native { "native" } else { "wrapper" },
                    committed.display()
                );
            }
        }
    }
}

/// Both builds list the same parameters in the same order with the same flags, display
/// curves included.
#[test]
fn both_builds_list_the_same_parameters() {
    for (project, name) in EXAMPLES {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        let read = |path: &Path| String::from_utf8(in_child("ids", path, &[])).unwrap();
        assert_eq!(read(&wrapper), read(&native), "{project}");
    }
}

/// Both builds report the AU unit a parameter's unit text names.
#[test]
fn both_builds_report_the_same_units() {
    for (project, name) in EXAMPLES {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        let read = |path: &Path| String::from_utf8(in_child("units", path, &[])).unwrap();
        assert_eq!(read(&wrapper), read(&native), "{project}");
    }
}

/// Both builds answer the same optional properties: MIDI mappings, key names, the render
/// context observer, and typed-in values.
#[test]
fn both_builds_answer_the_same_properties() {
    for (project, name) in EXAMPLES {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        let read = |path: &Path| String::from_utf8(in_child("properties", path, &[])).unwrap();
        assert_eq!(read(&wrapper), read(&native), "{project}");
    }
}

#[test]
fn both_builds_list_the_same_factory_presets() {
    for (project, name) in EXAMPLES {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        assert_eq!(
            in_child("presets", &wrapper, &[]),
            in_child("presets", &native, &[]),
            "{project}"
        );
    }
}

/// Compares the parameters a state carries: the plugin's own visible, writable ones.
#[test]
fn state_saved_by_either_build_loads_in_the_other() {
    for (project, name) in EXAMPLES {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        for (from, into) in [(&wrapper, &native), (&native, &wrapper)] {
            let state = in_child("save", from, &[]);
            // What the source build shows from its own state is what the other must show.
            let expected = String::from_utf8(in_child("load", from, &state)).unwrap();
            let loaded = String::from_utf8(in_child("load", into, &state)).unwrap();
            assert_eq!(
                loaded,
                expected,
                "{project}: {}'s state loaded into {}",
                from.display(),
                into.display()
            );
        }
    }
}
#[test]
fn both_builds_render_the_same_samples() {
    for (project, name) in [
        ("gain", "Nova Gain"),
        ("synth", "Nova Synth"),
        ("ducker", "Nova Ducker"),
        ("drive", "Nova Drive"),
    ] {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        assert_same_samples(
            project,
            &samples(in_child("render", &wrapper, &[])),
            &samples(in_child("render", &native, &[])),
        );
    }
}

/// The listing with the display-curve bits (`kAudioUnitParameterFlag_DisplayMask`) cleared:
/// the committed lists predate them (both builds set them alike, checked by
/// `both_builds_list_the_same_parameters`).
fn without_display_curves(listing: &str) -> String {
    const DISPLAY_MASK: u32 = (7 << 16) | (1 << 22);
    listing
        .lines()
        .map(|line| {
            let Some(at) = line.find("flags=0x") else {
                return format!("{line}\n");
            };
            let start = at + "flags=0x".len();
            let end = line[start..]
                .find(' ')
                .map_or(line.len(), |offset| start + offset);
            let flags = u32::from_str_radix(&line[start..end], 16).unwrap() & !DISPLAY_MASK;
            format!("{}{flags:08x}{}\n", &line[..start], &line[end..])
        })
        .collect()
}
