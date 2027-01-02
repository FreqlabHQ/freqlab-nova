//! Code generation: Rust and TypeScript parameter bindings from plugin.toml,
//! and the checked-in parameter ID registry (`params.lock`).
//!
//! ```text
//! <plugin>/src-plugin/plugin.toml  ──►  OUT_DIR/nova_generated.rs   (build.rs, every build)
//!                                  ──►  <plugin>/src-gui/src/nova.generated.ts  (checked in)
//!                                  ──►  <plugin>/src-plugin/params.lock         (checked in)
//! ```
//!
//! [`sync`] with [`Mode::Write`] updates the two checked-in files (`nova codegen`, or
//! automatically at the start of `nova build`). [`Mode::Check`] fails if either is
//! stale, which build scripts use so a plain `cargo build` can't ship mismatched bindings.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use nova_manifest::nova_schema::NovaManifest;

mod error;
mod presets;
mod registry;
mod resources;
mod rust;
mod typescript;

pub use error::{Error, Result};
use presets::generate_typescript_presets;
pub use presets::{PresetFile, read_presets};
pub use registry::Registry;
pub use rust::{channel_layout_expr, generate_rust};
pub use typescript::generate_typescript;

/// The registry of permanent parameter IDs, beside plugin.toml.
pub const REGISTRY_FILE: &str = "params.lock";
/// The TypeScript bindings, in `src-gui/src`.
pub const TS_FILE: &str = "nova.generated.ts";
/// The Rust bindings, in the build's `OUT_DIR`.
pub const RUST_FILE: &str = "nova_generated.rs";
/// The module the Rust bindings are, which `nova_plugin::include_generated!()` includes.
const GENERATED_MODULE: &str = "nova_generated";
/// Factory presets: `presets/*.json` beside plugin.toml.
pub const PRESETS_DIR: &str = "presets";

/// What [`sync`] does about a checked-in file that no longer matches plugin.toml.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mode {
    /// Fail if a checked-in file would change.
    Check,
    /// Update the checked-in files.
    Write,
}

/// Paths for one plugin: `<root>/src-plugin/plugin.toml` and friends.
#[derive(Debug, Clone)]
pub struct PluginPaths {
    /// `plugin.toml`.
    pub manifest: PathBuf,
    /// `params.lock`.
    pub registry: PathBuf,
    /// `None` when the plugin has no `src-gui` directory.
    pub typescript: Option<PathBuf>,
    /// The `presets` directory, which need not exist.
    pub presets: PathBuf,
}

impl PluginPaths {
    /// From the plugin crate directory (`<root>/src-plugin`).
    pub fn from_crate_dir(crate_dir: &Path) -> Self {
        let gui_src = crate_dir
            .parent()
            .map(|root| root.join("src-gui").join("src"));
        Self {
            presets: crate_dir.join(PRESETS_DIR),
            manifest: crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE),
            registry: crate_dir.join(REGISTRY_FILE),
            typescript: gui_src
                .filter(|dir| dir.is_dir())
                .map(|dir| dir.join(TS_FILE)),
        }
    }

    /// For the plugin `name` of a bundle (plugin.toml `[bundle]`) in the crate at
    /// `crate_dir`: `<crate>/<name>/plugin.toml`, `params.lock` and `presets/` beside it,
    /// and `src-gui/src/nova.<name>.generated.ts`.
    pub fn for_member(crate_dir: &Path, name: &str) -> Self {
        let dir = crate_dir.join(name);
        let gui_src = crate_dir
            .parent()
            .map(|root| root.join("src-gui").join("src"));
        Self {
            presets: dir.join(PRESETS_DIR),
            manifest: dir.join(nova_manifest::NOVA_MANIFEST_FILE),
            registry: dir.join(REGISTRY_FILE),
            typescript: gui_src
                .filter(|dir| dir.is_dir())
                .map(|dir| dir.join(format!("nova.{name}.generated.ts"))),
        }
    }

    /// What a build script asks cargo to watch (`cargo:rerun-if-changed`). Cargo counts a
    /// missing path as changed and would rerun the script, and rebuild the plugin, on every
    /// build, so a plugin without a `presets` folder watches the folder it would appear in.
    fn watched(&self) -> Vec<PathBuf> {
        let presets = if self.presets.exists() {
            Some(self.presets.clone())
        } else {
            self.presets.parent().map(Path::to_path_buf)
        };
        [Some(self.manifest.clone()), Some(self.registry.clone())]
            .into_iter()
            .chain([presets, self.typescript.clone()])
            .flatten()
            .collect()
    }

    /// Every plugin's paths in the crate at `crate_dir`, with its module name in a bundle:
    /// one entry (named `None`) unless plugin.toml lists a `[bundle]`.
    ///
    /// # Errors
    ///
    /// [`Error::Read`] when plugin.toml can't be read, and [`Error::Manifest`] when its
    /// `[bundle]` table is invalid.
    pub fn for_crate(crate_dir: &Path) -> Result<Vec<(Option<String>, Self)>> {
        let root = crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE);
        let text = std::fs::read_to_string(&root).map_err(|error| Error::read(&root, error))?;
        if !nova_manifest::bundle::declares_bundle(&text) {
            return Ok(vec![(None, Self::from_crate_dir(crate_dir))]);
        }
        let manifest = nova_manifest::CrateManifest::read(&root)?;
        Ok(manifest
            .plugins()
            .iter()
            .filter_map(|(name, _)| *name)
            .map(|name| (Some(name.to_string()), Self::for_member(crate_dir, name)))
            .collect())
    }
}

/// What [`sync`] generated and found.
#[derive(Debug, Default)]
pub struct Report {
    /// The Rust bindings.
    pub rust: String,
    /// Checked-in files that were (in Write mode) or would be (in Check mode) changed.
    pub changed: Vec<PathBuf>,
    /// Parameter keys this run moved to `[retired]` in `params.lock`.
    pub retired: Vec<String>,
}

/// Reads plugin.toml, checks the registry, and writes or checks the checked-in files.
/// The bindings in the report are the module `nova_generated`.
///
/// # Errors
///
/// Any [`Error`] but [`Error::Bundle`]: an invalid plugin.toml, a registry that
/// disagrees with it, a bad preset, names that collide in the bindings, a file that
/// can't be read or written, and in [`Mode::Check`] [`Error::Stale`] listing the
/// checked-in files that would change.
pub fn sync(paths: &PluginPaths, mode: Mode) -> Result<Report> {
    sync_module(paths, mode, GENERATED_MODULE)
}

/// [`sync`] with the bindings as the module `module`.
fn sync_module(paths: &PluginPaths, mode: Mode, module: &str) -> Result<Report> {
    let manifest = NovaManifest::read(&paths.manifest)?;
    let params = manifest.resolved_params()?;
    // Only a missing params.lock means a new plugin: any other read error (permissions,
    // invalid UTF-8) must not regenerate it without its [retired] keys.
    let registry = match std::fs::read_to_string(&paths.registry) {
        Ok(text) => Registry::parse(&text)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Registry::default(),
        Err(error) => return Err(Error::read(&paths.registry, error)),
    };
    let updated = registry.updated(&params)?;
    let retired = updated
        .retired
        .keys()
        .filter(|key| !registry.retired.contains_key(*key))
        .cloned()
        .collect();
    let presets = read_presets(&paths.presets, &manifest, &params)?;
    let mut report = Report {
        rust: generate_rust(&manifest, &params, &presets, module, &updated.order_ids())?,
        changed: Vec::new(),
        retired,
    };
    let mut files = vec![(paths.registry.clone(), updated.render())];
    if let Some(ts) = &paths.typescript {
        files.push((
            ts.clone(),
            generate_typescript(&manifest, &params) + &generate_typescript_presets(&presets),
        ));
    }
    for (path, contents) in files {
        // A Windows checkout with `core.autocrlf` holds the files with CRLF endings.
        let current = std::fs::read_to_string(&path)
            .ok()
            .map(|text| text.replace("\r\n", "\n"));
        if current.as_deref() == Some(contents.as_str()) {
            continue;
        }
        if mode == Mode::Write {
            std::fs::write(&path, contents).map_err(|source| Error::Write {
                path: path.clone(),
                source,
            })?;
        }
        report.changed.push(path);
    }
    if mode == Mode::Check && !report.changed.is_empty() {
        return Err(Error::Stale {
            files: report.changed,
        });
    }
    Ok(report)
}

/// [`sync`] for every plugin of the crate at `crate_dir`. For a bundle (plugin.toml
/// `[bundle]`) each plugin's bindings become a module of `nova_generated` named after it
/// (`nova_generated::trim::PARAMS`); one plugin keeps them at the top
/// (`nova_generated::PARAMS`).
///
/// # Errors
///
/// As [`sync`] for a single plugin. For a bundle, [`Error::Bundle`] with every member
/// that failed and why, after all of them were tried.
pub fn sync_crate(crate_dir: &Path, mode: Mode) -> Result<Report> {
    let plugins = PluginPaths::for_crate(crate_dir)?;
    // Read once every plugin's own file has been checked, so the errors name them.
    let resources = || -> Result<String> {
        let manifest =
            nova_manifest::CrateManifest::read(&crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE))?;
        Ok(resources::generate_resources(crate_dir, &manifest))
    };
    if let [(None, paths)] = plugins.as_slice() {
        let mut report = sync(paths, mode)?;
        // Inside the module, before its closing brace.
        let end = report.rust.trim_end().len().saturating_sub(1);
        report.rust.insert_str(end, &resources()?);
        return Ok(report);
    }
    let mut combined = Report {
        rust: format!(
            "// Generated by nova_codegen from plugin.toml ([bundle]). Do not edit.\n#[allow(missing_docs, reason = \"generated\")]\npub mod {GENERATED_MODULE} {{\n"
        ),
        ..Report::default()
    };
    let mut failures = Vec::new();
    for (name, paths) in &plugins {
        let name = name.as_deref().unwrap_or_default();
        // Check every plugin before failing, so one run lists every stale file.
        let report = match sync_module(paths, mode, name) {
            Ok(report) => report,
            Err(error) => {
                failures.push((name.to_string(), error));
                continue;
            }
        };
        combined.rust.push_str(&report.rust);
        combined.changed.extend(report.changed);
        combined.retired.extend(
            report
                .retired
                .into_iter()
                .map(|key| format!("{name}.{key}")),
        );
    }
    if !failures.is_empty() {
        return Err(Error::Bundle(failures));
    }
    combined.rust.push_str(&resources()?);
    combined.rust.push_str("}\n");
    Ok(combined)
}

/// For build scripts: checks the checked-in files and writes the Rust bindings to
/// `OUT_DIR/nova_generated.rs`. Set `NOVA_CODEGEN_WRITE=1` to update instead of failing.
///
/// # Errors
///
/// [`Error::Environment`] outside a build script, [`Error::Write`] when the bindings
/// can't be written to `OUT_DIR`, and whatever [`sync_crate`] returns.
#[expect(
    clippy::print_stdout,
    reason = "Cargo reads a build script's directives from its standard output"
)]
pub fn build_script() -> Result<PathBuf> {
    let crate_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR")
            .map_err(|_| Error::Environment("CARGO_MANIFEST_DIR"))?,
    );
    let out_dir =
        PathBuf::from(std::env::var("OUT_DIR").map_err(|_| Error::Environment("OUT_DIR"))?);
    let root_manifest = crate_dir.join(nova_manifest::NOVA_MANIFEST_FILE);
    println!("cargo:rerun-if-changed={}", root_manifest.display());
    let plugins = PluginPaths::for_crate(&crate_dir)?;
    for (_, paths) in &plugins {
        for path in paths.watched() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    println!("cargo:rerun-if-env-changed=NOVA_CODEGEN_WRITE");
    let mode = if std::env::var("NOVA_CODEGEN_WRITE").is_ok_and(|v| v == "1") {
        Mode::Write
    } else {
        Mode::Check
    };
    let report = sync_crate(&crate_dir, mode)?;
    // For DSP hot reload in debug builds: the cargo profile directory the plugin's library
    // is rebuilt in, and a fingerprint a reloaded library must match.
    if let Some(profile_dir) = profile_dir(&out_dir) {
        println!(
            "cargo:rustc-env=NOVA_HOT_PROFILE_DIR={}",
            profile_dir.display()
        );
    }
    let mut fingerprint_source = std::fs::read(&root_manifest).unwrap_or_default();
    for (_, paths) in &plugins {
        fingerprint_source.extend(std::fs::read(&paths.manifest).unwrap_or_default());
        fingerprint_source.extend(std::fs::read(&paths.registry).unwrap_or_default());
    }
    // The compiler too: a reloaded DSP is called through Rust's unstable ABI, which only
    // holds between libraries the same rustc built.
    if let Ok(rustc) = std::env::var("RUSTC")
        && let Ok(output) = std::process::Command::new(rustc).arg("-vV").output()
    {
        fingerprint_source.extend(output.stdout);
    }
    println!(
        "cargo:rustc-env=NOVA_HOT_FINGERPRINT={:016x}",
        nova_params::fnv1a_64(&fingerprint_source)
    );
    let output = out_dir.join(RUST_FILE);
    write_if_changed(&output, &report.rust)?;
    Ok(output)
}

/// Writes `text` to `path` unless the file already holds it, so a build script that reruns
/// to the same bindings leaves the file's modification time, and what depends on it, alone.
/// The cargo profile directory a build script's `OUT_DIR` sits in: the parent of its `build`
/// folder, which holds `<package>/<hash>/out` (Cargo 1.101 and later) or
/// `<package>-<hash>/out` (before).
fn profile_dir(out_dir: &Path) -> Option<&Path> {
    out_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
}

fn write_if_changed(path: &Path, text: &str) -> Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|current| current == text) {
        return Ok(());
    }
    std::fs::write(path, text).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests;
