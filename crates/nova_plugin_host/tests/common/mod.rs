//! Nova's example plugins as `.clap` bundles for the hosting tests, and deliberately bad
//! plugins compiled from `tests/fixtures/bad_plugin.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests)"
)]
#![allow(dead_code, reason = "each test binary uses part of this")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

pub(crate) mod lv2_ffi;

/// Builds are serialised: tests in one binary run in parallel.
static BUILD: Mutex<()> = Mutex::new(());

/// `target/debug` (or the profile and target the tests run in): where this package's
/// binaries are, and where `cargo build` puts the example cdylibs. Taken from the scanner
/// binary's path rather than the test's own, which newer cargo keeps in a separate build
/// directory.
pub(crate) fn profile_dir() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_nova-plugin-scanner"))
        .parent()
        .expect("target/<profile>/nova-plugin-scanner")
        .to_path_buf()
}

fn library_name(stem: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{stem}.dylib")
    } else if cfg!(windows) {
        format!("{stem}.dll")
    } else {
        format!("lib{stem}.so")
    }
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

/// The example crate's cdylib, built when missing or older than this test binary:
/// `cargo test` builds the test but not other packages' cdylibs.
pub(crate) fn built_library(package: &str, stem: &str) -> PathBuf {
    built(profile_dir().join(library_name(stem)), package, &["--lib"])
}

/// A binary of another package, built when missing or older than this test binary (as
/// [`built_library`]).
pub(crate) fn built_binary(package: &str, name: &str) -> PathBuf {
    built(profile_dir().join(name), package, &["--bin", name])
}

/// `artifact`, after `cargo build -p <package> <target>` when it is missing or older than
/// this test binary.
fn built(artifact: PathBuf, package: &str, target: &[&str]) -> PathBuf {
    let _guard = BUILD.lock().unwrap_or_else(|poison| poison.into_inner());
    let test_built = std::env::current_exe().ok().as_deref().and_then(modified);
    if modified(&artifact).is_none_or(|built| test_built.is_some_and(|test| built < test)) {
        let mut command = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
        command
            .args(["build", "-p", package])
            .args(target)
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if !cfg!(debug_assertions) {
            command.arg("--release");
        }
        let status = command.status().expect("cargo");
        assert!(
            status.success(),
            "cargo build -p {package} {}",
            target.join(" ")
        );
    }
    artifact
}

/// An example's plugin built for LV2 (`--cfg nova_format_lv2`, as `nova build -t lv2`
/// builds it), as a bundle in `dir` with the Turtle the build writes: `<slug>.lv2`. The
/// LV2 library is kept in `<profile>/lv2/` and rebuilt when older than this test binary;
/// the crate's CLAP library, which the LV2 build replaces in cargo's output, is rebuilt
/// straight after, so the other tests find it as before.
pub(crate) fn lv2_example(dir: &Path, project: &str, package: &str, slug: &str) -> PathBuf {
    let library = {
        let _guard = BUILD.lock().unwrap_or_else(|poison| poison.into_inner());
        let kept = profile_dir().join("lv2").join(library_name(package));
        let test_built = std::env::current_exe().ok().as_deref().and_then(modified);
        if modified(&kept).is_none_or(|built| test_built.is_some_and(|test| built < test)) {
            let cargo = || {
                let mut command = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
                command.current_dir(env!("CARGO_MANIFEST_DIR"));
                command
            };
            let release: &[&str] = if cfg!(debug_assertions) {
                &[]
            } else {
                &["--release"]
            };
            let status = cargo()
                .args(["rustc", "-p", package, "--lib", "--crate-type", "cdylib"])
                .args(release)
                .args(["--", "--cfg", "nova_format_lv2"])
                .status()
                .expect("cargo");
            assert!(status.success(), "cargo rustc -p {package} for LV2");
            std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
            std::fs::copy(profile_dir().join(library_name(package)), &kept).unwrap();
            let status = cargo()
                .args(["build", "-p", package, "--lib"])
                .args(release)
                .status()
                .expect("cargo");
            assert!(status.success(), "cargo build -p {package}");
        }
        kept
    };
    let bundle = dir.join(format!("{slug}.lv2"));
    std::fs::create_dir_all(&bundle).unwrap();
    let extension = library.extension().unwrap().to_string_lossy().into_owned();
    let binary = format!("{slug}.{extension}");
    // A bundle made before in `dir` holds a link to the same library: copying over it
    // would copy the file onto itself and empty it, so it goes first.
    let _ = std::fs::remove_file(bundle.join(&binary));
    if std::fs::hard_link(&library, bundle.join(&binary)).is_err() {
        std::fs::copy(&library, bundle.join(&binary)).unwrap();
    }
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(project)
        .join("src-plugin");
    let presets = nova_export::pset::crate_bundle_presets(&crate_dir).unwrap();
    for (name, text) in
        nova_lv2_gen::crate_bundle_files(&crate_dir, &binary, Some(&presets)).unwrap()
    {
        std::fs::write(bundle.join(name), text).unwrap();
    }
    bundle
}

/// A fresh scratch folder for one test, emptied first (so a run never leaves more than
/// one copy behind; plugin binaries are hard-linked where the file system allows).
pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nova-host-test-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Links (or copies) `binary` into a `.clap` in `dir`: a bundle on macOS
/// (`Name.clap/Contents/MacOS/Name` with an Info.plist), the file itself elsewhere.
pub(crate) fn bundle(dir: &Path, name: &str, binary: &Path) -> PathBuf {
    let place = |to: &Path| {
        // A link made before to the same binary would be copied onto itself and emptied.
        let _ = std::fs::remove_file(to);
        if std::fs::hard_link(binary, to).is_err() {
            std::fs::copy(binary, to).expect("copy the plugin binary");
        }
    };
    let path = dir.join(format!("{name}.clap"));
    if cfg!(target_os = "macos") {
        let macos = path.join("Contents").join("MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        place(&macos.join(name));
        std::fs::write(
            path.join("Contents").join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>{name}</string>
<key>CFBundlePackageType</key><string>BNDL</string>
</dict></plist>"#
            ),
        )
        .unwrap();
    } else {
        place(&path);
    }
    path
}

/// Nova Gain as a `.clap` in `dir`.
pub(crate) fn gain(dir: &Path) -> PathBuf {
    bundle(dir, "Nova Gain", &built_library("nova_gain", "nova_gain"))
}

/// Nova Native Gain (a native AppKit editor, no WebView) as a `.clap` in `dir`.
pub(crate) fn native_gain(dir: &Path) -> PathBuf {
    bundle(
        dir,
        "Nova Native Gain",
        &built_library("nova_native_gain", "nova_native_gain"),
    )
}

/// Nova Native Gain Cpp (the same editor written in C++ against nova_editor.h) as a
/// `.clap` in `dir`.
pub(crate) fn native_gain_cpp(dir: &Path) -> PathBuf {
    bundle(
        dir,
        "Nova Native Gain Cpp",
        &built_library("nova_native_gain_cpp", "nova_native_gain_cpp"),
    )
}

/// Nova Egui Gain (an egui editor through baseview) as a `.clap` in `dir`.
pub(crate) fn egui_gain(dir: &Path) -> PathBuf {
    bundle(
        dir,
        "Nova Egui Gain",
        &built_library("nova_egui_gain", "nova_egui_gain"),
    )
}

/// Nova Synth as a `.clap` in `dir`.
pub(crate) fn synth(dir: &Path) -> PathBuf {
    bundle(
        dir,
        "Nova Synth",
        &built_library("nova_synth", "nova_synth"),
    )
}

/// Nova Latency Probe as a `.clap` in `dir`.
pub(crate) fn latency_probe(dir: &Path) -> PathBuf {
    bundle(
        dir,
        "Nova Latency Probe",
        &built_library("nova_latency_probe", "nova_latency_probe"),
    )
}

/// Nova Widener (processes in 64-bit) as a `.clap` in `dir`.
pub(crate) fn widener(dir: &Path) -> PathBuf {
    bundle(
        dir,
        "Nova Widener",
        &built_library("nova_widener", "nova_widener"),
    )
}

/// A plugin from `tests/fixtures/bad_plugin.rs` built with `--cfg <behaviour>`
/// (`crash`, `hang`, `no_entry`, `bad_version` or `good`), as a `.clap` in `dir`.
pub(crate) fn bad_plugin(dir: &Path, behaviour: &str) -> PathBuf {
    let built = dir.join(library_name(&format!("bad_{behaviour}")));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bad_plugin.rs");
    let status = Command::new(std::env::var("RUSTC").unwrap_or("rustc".into()))
        .args([
            "--edition",
            "2021",
            "--crate-type",
            "cdylib",
            "--cfg",
            behaviour,
            "-o",
        ])
        .arg(&built)
        .arg(&source)
        .status()
        .expect("rustc");
    assert!(status.success(), "rustc {}", source.display());
    bundle(dir, &format!("Bad {behaviour}"), &built)
}

/// `tests/fixtures/menu_plugin.rs` (a plugin with a context menu and fd callbacks) as a
/// `.clap` in `dir`, and its binary (for the test hooks it exports).
pub(crate) fn menu_plugin(dir: &Path) -> (PathBuf, PathBuf) {
    let built = dir.join(library_name("menu_fixture"));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/menu_plugin.rs");
    let status = Command::new(std::env::var("RUSTC").unwrap_or("rustc".into()))
        .args(["--edition", "2021", "--crate-type", "cdylib", "-o"])
        .arg(&built)
        .arg(&source)
        .status()
        .expect("rustc");
    assert!(status.success(), "rustc {}", source.display());
    let bundle = bundle(dir, "Menu Fixture", &built);
    let binary = nova_plugin_host::binary_path(&bundle).unwrap();
    (bundle, binary)
}

/// `tests/fixtures/pool_plugin.rs` (plugins that split their processing across the host's
/// thread pool) as a `.clap` in `dir`, and its binary (for its test hook).
pub(crate) fn pool_plugin(dir: &Path) -> (PathBuf, PathBuf) {
    let built = dir.join(library_name("pool_fixture"));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pool_plugin.rs");
    let status = Command::new(std::env::var("RUSTC").unwrap_or("rustc".into()))
        .args(["--edition", "2021", "--crate-type", "cdylib", "-o"])
        .arg(&built)
        .arg(&source)
        .status()
        .expect("rustc");
    assert!(status.success(), "rustc {}", source.display());
    let bundle = bundle(dir, "Pool Fixture", &built);
    let binary = nova_plugin_host::binary_path(&bundle).unwrap();
    (bundle, binary)
}

/// `tests/fixtures/lv2_gain.rs` as an LV2 bundle in `dir` (`manifest.ttl` and its
/// description beside the library, and its user interface, `lv2_gain_ui.rs`), and the
/// library (for its test hooks; the UI's is beside it). `extra` is Turtle added to the
/// description (another required feature, say).
pub(crate) fn lv2_gain(dir: &Path, extra: &str) -> (PathBuf, PathBuf) {
    let kind = if cfg!(target_os = "macos") {
        "CocoaUI"
    } else if cfg!(windows) {
        "WindowsUI"
    } else {
        "X11UI"
    };
    lv2_gain_with_ui(dir, extra, &format!("a ui:{kind}"), "ui")
}

/// [`lv2_gain`] with a user interface of another kind: `kind` is its `a` clause in
/// Turtle, `fragment` its URI's fragment (`ui` for the native one, `external` for one
/// with a window of its own).
pub(crate) fn lv2_gain_with_ui(
    dir: &Path,
    extra: &str,
    kind: &str,
    fragment: &str,
) -> (PathBuf, PathBuf) {
    let bundle = dir.join("gain.lv2");
    std::fs::create_dir_all(&bundle).unwrap();
    let build = |stem: &str| {
        let name = library_name(stem);
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/{stem}.rs"));
        let status = Command::new(std::env::var("RUSTC").unwrap_or("rustc".into()))
            .args(["--edition", "2021", "--crate-type", "cdylib", "-o"])
            .arg(bundle.join(&name))
            .arg(&source)
            .status()
            .expect("rustc");
        assert!(status.success(), "rustc {}", source.display());
        name
    };
    let name = build("lv2_gain");
    let ui_name = build("lv2_gain_ui");
    let built = bundle.join(&name);
    std::fs::write(
        bundle.join("manifest.ttl"),
        format!(
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             <urn:nova:test:lv2-gain> a lv2:Plugin ; lv2:binary <{name}> ; rdfs:seeAlso <gain.ttl> .\n"
        ),
    )
    .unwrap();
    std::fs::write(
        bundle.join("gain.ttl"),
        format!(
            r#"@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix doap: <http://usefulinc.com/ns/doap#> .
@prefix ui: <http://lv2plug.in/ns/extensions/ui#> .
@prefix atom: <http://lv2plug.in/ns/ext/atom#> .
@prefix kx: <http://kxstudio.sf.net/ns/lv2ext/external-ui#> .
@prefix patch: <http://lv2plug.in/ns/ext/patch#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<urn:nova:test:lv2-gain#trim> a lv2:Parameter ; rdfs:label "Trim" ; rdfs:range atom:Float ;
    lv2:default 1.0 ; lv2:minimum 0.0 ; lv2:maximum 1.0 .
<urn:nova:test:lv2-gain> a lv2:Plugin, lv2:AmplifierPlugin ;
    patch:writable <urn:nova:test:lv2-gain#trim> ;
    doap:name "LV2 Gain" ;
    ui:ui <urn:nova:test:lv2-gain#{fragment}> ;
    lv2:requiredFeature <http://lv2plug.in/ns/ext/urid#map> ;
    lv2:optionalFeature <http://lv2plug.in/ns/ext/options#options> ;
    lv2:port [ a lv2:InputPort, lv2:AudioPort ; lv2:index 0 ; lv2:symbol "in" ] ,
        [ a lv2:OutputPort, lv2:AudioPort ; lv2:index 1 ; lv2:symbol "out" ] ,
        [ a lv2:InputPort, lv2:ControlPort ; lv2:index 2 ; lv2:symbol "gain" ; lv2:name "Gain" ;
          lv2:default 1.0 ; lv2:minimum 0.0 ; lv2:maximum 2.0 ] ,
        [ a lv2:InputPort, lv2:ControlPort ; lv2:index 3 ; lv2:symbol "delay" ; lv2:name "Delay" ;
          lv2:default 0 ; lv2:minimum 0 ; lv2:maximum 1000 ; lv2:portProperty lv2:integer ] ,
        [ a lv2:OutputPort, lv2:ControlPort ; lv2:index 4 ; lv2:symbol "latency" ;
          lv2:designation lv2:latency ] ,
        [ a lv2:InputPort, atom:AtomPort ; atom:bufferType atom:Sequence ; lv2:index 5 ;
          lv2:symbol "control" ; atom:supports <http://lv2plug.in/ns/ext/time#Position> ] ,
        [ a lv2:OutputPort, atom:AtomPort ; atom:bufferType atom:Sequence ; lv2:index 6 ;
          lv2:symbol "notify" ] .
<urn:nova:test:lv2-gain#{fragment}> {kind} ; ui:binary <{ui_name}> .
{extra}
"#
        ),
    )
    .unwrap();
    (bundle, built)
}

/// `tests/fixtures/lv2_cv.rs` (audio through, CV in doubled to CV out) as an LV2 bundle
/// in `dir`.
pub(crate) fn lv2_cv(dir: &Path) -> PathBuf {
    let bundle = dir.join("cv.lv2");
    std::fs::create_dir_all(&bundle).unwrap();
    let name = library_name("lv2_cv");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lv2_cv.rs");
    let status = Command::new(std::env::var("RUSTC").unwrap_or("rustc".into()))
        .args(["--edition", "2021", "--crate-type", "cdylib", "-o"])
        .arg(bundle.join(&name))
        .arg(&source)
        .status()
        .expect("rustc");
    assert!(status.success(), "rustc {}", source.display());
    std::fs::write(
        bundle.join("manifest.ttl"),
        format!(
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             <urn:nova:test:lv2-cv> a lv2:Plugin ; lv2:binary <{name}> ; rdfs:seeAlso <cv.ttl> .\n"
        ),
    )
    .unwrap();
    std::fs::write(
        bundle.join("cv.ttl"),
        r#"@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix doap: <http://usefulinc.com/ns/doap#> .
<urn:nova:test:lv2-cv> a lv2:Plugin ;
    doap:name "LV2 CV" ;
    lv2:port [ a lv2:InputPort, lv2:CVPort ; lv2:index 0 ; lv2:symbol "cv_in" ] ,
        [ a lv2:InputPort, lv2:AudioPort ; lv2:index 1 ; lv2:symbol "in" ] ,
        [ a lv2:OutputPort, lv2:CVPort ; lv2:index 2 ; lv2:symbol "cv_out" ] ,
        [ a lv2:OutputPort, lv2:AudioPort ; lv2:index 3 ; lv2:symbol "out" ] .
"#,
    )
    .unwrap();
    bundle
}

/// The plugins of `examples/misbehaving_plugin.rs` (one per way of misbehaving, ID
/// `com.nova.test.misbehave.<behaviour>`) as a `.clap` in `dir`, and its binary (for its
/// test hooks).
pub(crate) fn misbehaving(dir: &Path) -> (PathBuf, PathBuf) {
    let built = {
        let _guard = BUILD.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut command = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
        command
            .args([
                "build",
                "-p",
                "nova_plugin_host",
                "--example",
                "misbehaving_plugin",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if !cfg!(debug_assertions) {
            command.arg("--release");
        }
        assert!(
            command.status().expect("cargo").success(),
            "building the fixture"
        );
        profile_dir()
            .join("examples")
            .join(library_name("misbehaving_plugin"))
    };
    let bundle = bundle(dir, "Misbehaving", &built);
    let binary = nova_plugin_host::binary_path(&bundle).unwrap();
    (bundle, binary)
}

/// The full ID of a misbehaving fixture plugin.
pub(crate) fn misbehave_id(behaviour: &str) -> String {
    format!("com.nova.test.misbehave.{behaviour}")
}

/// The scanner child this package builds.
pub(crate) fn scanner() -> nova_plugin_host::OutOfProcessScanner {
    nova_plugin_host::OutOfProcessScanner::new(env!("CARGO_BIN_EXE_nova-plugin-scanner"))
}

/// A release bundle `nova build` wrote for an example (`target/nova-plugins/<project>/nova/
/// plugins/release/<name>.<extension>`), or `None` (with a note) when it hasn't been built.
/// With `NOVA_REQUIRE_WRAPPED_PLUGINS=1` a missing bundle fails the test instead.
/// `NOVA_PLUGINS_DIR` points at another `target/nova-plugins` (a second checkout or
/// worktree reusing bundles the main one built). The VST3 and AU are the native builds, as
/// `nova build` makes them by default; `NOVA_VST3_BACKEND=wrapper` and
/// `NOVA_AU_BACKEND=wrapper` take clap-wrapper's (`nova build --backend
/// vst3=wrapper,au=wrapper`) instead.
pub(crate) fn wrapped_bundle(project: &str, name: &str, extension: &str) -> Option<PathBuf> {
    let native = match extension {
        "vst3" => native_backend("NOVA_VST3_BACKEND"),
        "component" => native_backend("NOVA_AU_BACKEND"),
        _ => false,
    };
    bundle_of(project, name, extension, native)
}

/// Whether the tests take a format's native build: unless `variable` (`NOVA_VST3_BACKEND`
/// or `NOVA_AU_BACKEND`) is `wrapper`.
pub(crate) fn native_backend(variable: &str) -> bool {
    std::env::var_os(variable).is_none_or(|backend| backend != "wrapper")
}

/// Where `nova build` put the examples' bundles: `NOVA_PLUGINS_DIR`, else
/// `target/nova-plugins`.
fn plugins_root() -> PathBuf {
    std::env::var_os("NOVA_PLUGINS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/nova-plugins"),
        PathBuf::from,
    )
}

/// A native-backend bundle of an example (`extension` `component` or `vst3`), release or
/// debug; `None`, with a note, when neither is built.
pub(crate) fn native_bundle(project: &str, name: &str, extension: &str) -> Option<PathBuf> {
    let root = plugins_root().join(project).join("nova/plugins");
    let found = ["release", "debug"]
        .iter()
        .map(|profile| {
            root.join(profile)
                .join("native")
                .join(format!("{name}.{extension}"))
        })
        .find(|path| path.exists());
    if found.is_none() {
        let (format, target) = match extension {
            "component" => ("AU", "au"),
            _ => ("VST3", "vst3"),
        };
        eprintln!(
            "SKIP: no native {format} of {project}: run `nova build -p nova_{} -t {target}`",
            project.replace('-', "_")
        );
    }
    found
}

/// A release bundle of either backend of a format (`native` false for the wrapper's).
pub(crate) fn bundle_of(
    project: &str,
    name: &str,
    extension: &str,
    native: bool,
) -> Option<PathBuf> {
    let dir = plugins_root().join(project).join("nova/plugins/release");
    let dir = if native { dir.join("native") } else { dir };
    let path = dir.join(format!("{name}.{extension}"));
    if path.exists() {
        return Some(path);
    }
    let backend = match (native, extension) {
        (false, "vst3" | "component") => " --backend vst3=wrapper,au=wrapper",
        _ => "",
    };
    let message = format!(
        "{} not built: run `nova build --release{backend}` in examples/{project}",
        path.display()
    );
    if std::env::var_os("NOVA_REQUIRE_WRAPPED_PLUGINS").is_some_and(|v| v == "1") {
        panic!("{message}");
    }
    eprintln!("SKIP: {message}");
    None
}

/// 5.1 as CLAP and VST3 order it.
pub(crate) const FIVE_ONE: [u8; 6] = [0, 1, 2, 3, 4, 5];
/// 7.1.4 as CLAP and VST3 order it: the back pair before the side pair.
pub(crate) const SEVEN_ONE_FOUR: [u8; 12] = [0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17];
/// 7.0, which Nova Gain doesn't declare (it has 6.1, of the same width).
pub(crate) const SEVEN_ZERO: [u8; 7] = [0, 1, 2, 4, 5, 9, 10];

/// Requests for Nova Gain's main input and output, both `layout`.
pub(crate) fn main_ports(
    channels: u32,
    layout: nova_plugin_host::PortLayout,
) -> Vec<nova_plugin_host::PortRequest> {
    [true, false]
        .map(|is_input| nova_plugin_host::PortRequest {
            is_input,
            port_index: 0,
            channels,
            layout: layout.clone(),
        })
        .into()
}

/// Requests for Nova Gain's main input and output, both the surround layout `map`.
pub(crate) fn surround(map: &[u8]) -> Vec<nova_plugin_host::PortRequest> {
    main_ports(
        map.len() as u32,
        nova_plugin_host::PortLayout::Surround(map.to_vec()),
    )
}

/// The speakers of a surround shape, in channel order or sorted.
fn speakers(shape: &nova_plugin_host::PortShape, sorted: bool) -> Vec<u8> {
    let nova_plugin_host::PortLayout::Surround(map) = &shape.layout else {
        panic!("not surround: {shape:?}");
    };
    let mut map = map.clone();
    if sorted {
        map.sort_unstable();
    }
    map
}

/// Nova Gain through any format, from stereo: its main ports configured to 5.1 and to
/// 7.1.4 and read back (with the speakers in the order asked for when `exact_order`, else
/// the same speakers), and activated at 7.1.4; a width it has no layout of (3 channels)
/// refused with its ports as they were; no configuring while active; stereo again at the
/// end.
pub(crate) fn gain_takes_surround_layouts(
    gain: &mut dyn nova_plugin_host::HostedPlugin,
    exact_order: bool,
) {
    use nova_plugin_host::{HostError, PortLayout, PortShape};
    let stereo = PortShape {
        channels: 2,
        layout: PortLayout::Stereo,
    };
    let shapes = gain.port_shapes();
    assert_eq!(
        (&shapes.inputs[..], &shapes.outputs[..]),
        (&[stereo.clone()][..], &[stereo.clone()][..])
    );
    for map in [&FIVE_ONE[..], &SEVEN_ONE_FOUR[..]] {
        gain.configure_ports(&surround(map)).unwrap();
        let shapes = gain.port_shapes();
        for side in [&shapes.inputs, &shapes.outputs] {
            assert_eq!(side.len(), 1, "{shapes:?}");
            assert_eq!(side[0].channels, map.len() as u32);
            let mut wanted = map.to_vec();
            if !exact_order {
                wanted.sort_unstable();
            }
            assert_eq!(speakers(&side[0], !exact_order), wanted, "{shapes:?}");
        }
    }
    let configured = gain.port_shapes();
    assert!(
        gain.configure_ports(&main_ports(3, PortLayout::Channels))
            .is_err()
    );
    assert_eq!(
        gain.port_shapes(),
        configured,
        "refused: the ports as they were"
    );
    let node = gain.activate(48_000.0, 256).unwrap();
    assert_eq!(
        (node.layout().audio_inputs, node.layout().audio_outputs),
        (12, 12),
        "activated with the new layout"
    );
    assert_eq!(
        gain.configure_ports(&surround(&FIVE_ONE)),
        Err(HostError::Active)
    );
    drop(node);
    gain.poll();
    gain.configure_ports(&main_ports(2, PortLayout::Stereo))
        .unwrap();
    let shapes = gain.port_shapes();
    assert_eq!(
        (&shapes.inputs[..], &shapes.outputs[..]),
        (&[stereo.clone()][..], &[stereo][..])
    );
}

/// A borderless window far off any screen and never ordered front, so an editor embedded
/// in its content view shows nowhere. Main thread only.
#[cfg(target_os = "macos")]
pub(crate) fn offscreen_window(
    mtm: objc2::MainThreadMarker,
) -> objc2::rc::Retained<objc2_app_kit::NSWindow> {
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let _app = NSApplication::sharedApplication(mtm);
    let frame = NSRect::new(
        NSPoint::new(-30_000.0, -30_000.0),
        NSSize::new(900.0, 700.0),
    );
    // SAFETY: plain AppKit window creation on the main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: the window is owned by the returned `Retained`, which outlives every use of it.
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

/// A view as the parent an editor embeds in.
#[cfg(target_os = "macos")]
pub(crate) fn appkit_parent(view: &objc2_app_kit::NSView) -> raw_window_handle::RawWindowHandle {
    raw_window_handle::RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle::new(
        std::ptr::NonNull::from(view).cast(),
    ))
}

/// Runs the main run loop for `seconds`.
#[cfg(target_os = "macos")]
pub(crate) fn run_main_loop(seconds: f64) {
    let until = objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(seconds);
    objc2_foundation::NSRunLoop::currentRunLoop().runUntilDate(&until);
}
