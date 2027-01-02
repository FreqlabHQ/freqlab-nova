//! Nova's example plugins as `.clap` bundles, and the helper program, for the kit's tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use nova_plugin_host::{InProcessScanner, PluginDescription, Scanner};

static BUILD: Mutex<()> = Mutex::new(());

/// `target/<profile>` of this workspace (or `CARGO_TARGET_DIR`).
pub(crate) fn profile_dir() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join(if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    })
}

fn cargo(args: &[&str]) {
    let mut command = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
    command.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    if !cfg!(debug_assertions) {
        command.arg("--release");
    }
    let status = command.status().expect("cargo");
    assert!(status.success(), "cargo {args:?}");
}

fn stale(path: &Path) -> bool {
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let test = std::env::current_exe().ok().as_deref().and_then(modified);
    modified(path).is_none_or(|built| test.is_some_and(|test| built < test))
}

/// A package's cdylib, built when missing or older than the test.
pub(crate) fn built_library(package: &str) -> PathBuf {
    let _guard = BUILD.lock().unwrap_or_else(|poison| poison.into_inner());
    let library = profile_dir().join(if cfg!(target_os = "macos") {
        format!("lib{package}.dylib")
    } else if cfg!(windows) {
        format!("{package}.dll")
    } else {
        format!("lib{package}.so")
    });
    if stale(&library) {
        cargo(&["build", "-p", package, "--lib"]);
    }
    library
}

/// One of this crate's examples as a library, built when missing or older than the test.
pub(crate) fn built_example(name: &str) -> PathBuf {
    let _guard = BUILD.lock().unwrap_or_else(|poison| poison.into_inner());
    let library = profile_dir()
        .join("examples")
        .join(if cfg!(target_os = "macos") {
            format!("lib{name}.dylib")
        } else if cfg!(windows) {
            format!("{name}.dll")
        } else {
            format!("lib{name}.so")
        });
    if stale(&library) {
        cargo(&["build", "-p", "nova_host_kit", "--example", name]);
    }
    library
}

/// Build `build` of Nova Mutant (`examples/mutant_plugin.rs`) as `Mutant <build>.clap` in
/// `dir`, and its description.
pub(crate) fn mutant(dir: &Path, build: u32) -> PluginDescription {
    let path = bundle(
        dir,
        &format!("Mutant {build}"),
        &built_example("mutant_plugin"),
    );
    describe(&path)
}

/// The out-of-process helper, built when missing, with VST3 hosting as `nova build` ships
/// it (the workspace's tests share this binary).
pub(crate) fn helper() -> PathBuf {
    static WARMED: std::sync::Once = std::sync::Once::new();
    let _guard = BUILD.lock().unwrap_or_else(|poison| poison.into_inner());
    let helper = profile_dir().join(crate::helper::HELPER_NAME);
    if !helper.exists() {
        cargo(&[
            "build",
            "-p",
            "nova_plugin_host",
            "--features",
            "vst3",
            "--bin",
            "nova-plugin-scanner",
        ]);
    }
    // A binary's first run after it is built waits on the system's checks of it (seconds,
    // on a busy macOS): run once here, so no test's load pays for it against its time
    // limit. Without arguments it prints its usage and ends.
    WARMED.call_once(|| {
        let _ = std::process::Command::new(&helper)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
    helper
}

/// Scratch folders are `nova-host-kit-<name>-<process id>` in the temporary folder.
const SCRATCH_PREFIX: &str = "nova-host-kit-";

/// Removes scratch folders that earlier test runs left behind (their process is gone):
/// each run copies plugin bundles into several, and nothing else would delete them.
#[cfg(unix)]
fn remove_stale_scratch() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .filter(|name| name.starts_with(SCRATCH_PREFIX))
                .and_then(|name| name.rsplit('-').next())
                .and_then(|pid| pid.parse::<libc::pid_t>().ok())
            else {
                continue;
            };
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            if !alive {
                // Best effort: another run may be removing it at the same time.
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    });
}

#[cfg(not(unix))]
fn remove_stale_scratch() {}

/// Buses known by their channel counts, as [`SlotConfig`](crate::slot::SlotConfig) takes them.
pub(crate) fn shapes(counts: &[u32]) -> Vec<nova_plugin_host::PortShape> {
    counts
        .iter()
        .map(|&count| nova_plugin_host::PortShape::of_channels(count))
        .collect()
}

/// A fresh scratch folder.
pub(crate) fn scratch(name: &str) -> PathBuf {
    remove_stale_scratch();
    let dir = std::env::temp_dir().join(format!("{SCRATCH_PREFIX}{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `binary` as `name.clap` in `dir` (a bundle on macOS).
pub(crate) fn bundle(dir: &Path, name: &str, binary: &Path) -> PathBuf {
    let path = dir.join(format!("{name}.clap"));
    if cfg!(target_os = "macos") {
        let macos = path.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::copy(binary, macos.join(name)).unwrap();
        std::fs::write(
            path.join("Contents/Info.plist"),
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
        std::fs::copy(binary, &path).unwrap();
    }
    path
}

/// The plugin a bundle holds, scanned in this process (Nova's own plugins only).
pub(crate) fn describe(bundle: &Path) -> PluginDescription {
    InProcessScanner::new()
        .instantiating()
        .scan(bundle)
        .expect("scan")
        .into_iter()
        .next()
        .expect("a plugin")
}

pub(crate) struct Example {
    pub(crate) package: &'static str,
    pub(crate) name: &'static str,
}

pub(crate) const GAIN: Example = Example {
    package: "nova_gain",
    name: "Nova Gain",
};
pub(crate) const PROBE: Example = Example {
    package: "nova_latency_probe",
    name: "Nova Latency Probe",
};
pub(crate) const SYNTH: Example = Example {
    package: "nova_synth",
    name: "Nova Synth",
};

/// The example as a bundle in `dir`, and its description.
pub(crate) fn example(dir: &Path, example: &Example) -> PluginDescription {
    let path = bundle(dir, example.name, &built_library(example.package));
    describe(&path)
}
