//! The plugin crate's cargo build: the dynamic library (the CLAP plugin) and the static
//! library the clap-wrapper formats link.
//!
//! Built with `cargo rustc --crate-type`, so only those two, not the `rlib` plugin crates
//! also list for their tests (`test_host!`, `use my_plugin::...`). With an `rlib` among
//! a crate's types cargo applies no LTO to it at all, so the profile's `lto = "fat"`
//! would do nothing for shipped plugins.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::context::BuildContext;
use crate::paths::ensure_exists;
use crate::paths::remove_inside;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::{Platform, WindowsArch};
use nova_manifest::WindowsRuntime;

/// One build of the plugin crate's libraries, each in a target directory of its own.
#[derive(Debug, Clone, Copy)]
pub enum RustPluginBuild {
    /// The libraries the CLAP bundle, the native formats and the plugin wrappers use, in
    /// the plugin's target directory.
    Default,
    /// The static library the clap-wrapper standalone apps link, under
    /// `nova/cargo/standalone`.
    Standalone,
}

impl RustPluginBuild {
    /// Its name in task labels and its folder name (`"default"`, `"standalone"`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Standalone => "standalone",
        }
    }

    fn cargo_target_dir(self, ctx: &BuildContext) -> PathBuf {
        match self {
            Self::Default => ctx.target_dir.clone(),
            Self::Standalone => ctx.nova_dir().join("cargo").join(self.label()),
        }
    }

    pub(super) fn dynamic_library(self, ctx: &BuildContext, profile: BuildProfile) -> PathBuf {
        ctx.cargo_output_dir(&self.cargo_target_dir(ctx), profile)
            .join(
                ctx.platform
                    .dynamic_library_name(&ctx.metadata.package_name),
            )
    }

    pub(super) fn static_library(self, ctx: &BuildContext, profile: BuildProfile) -> PathBuf {
        ctx.cargo_output_dir(&self.cargo_target_dir(ctx), profile)
            .join(ctx.platform.static_library_name(&ctx.metadata.package_name))
    }
}

/// `cargo rustc` arguments for the libraries a plugin ships: the CLAP's dynamic library,
/// and the static library the clap-wrapper formats link (VST3 builds on every platform).
pub(crate) const SHIPPED_CRATE_TYPES: [&str; 4] =
    ["--crate-type", "cdylib", "--crate-type", "staticlib"];

/// `nova build --symbols`: line tables in the release build, and on macOS the object
/// files kept where `dsymutil` finds them (rustc deletes them after linking by default).
fn symbols_env(command: &mut Command, ctx: &BuildContext, profile: BuildProfile) {
    if !ctx.symbols || profile != BuildProfile::Release {
        return;
    }
    command.env("CARGO_PROFILE_RELEASE_DEBUG", "line-tables-only");
    if ctx.platform == Platform::Macos {
        command.env("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO", "unpacked");
    }
}

/// `cargo rustc` for the plugin crate's library with `crate_types`, in `build`'s target
/// directory, with the environment every plugin build sets.
pub(super) fn plugin_cargo_command(
    ctx: &BuildContext,
    profile: BuildProfile,
    build: RustPluginBuild,
    crate_types: &[&str],
) -> Command {
    plugin_cargo_command_in(ctx, profile, &build.cargo_target_dir(ctx), crate_types)
}

/// [`plugin_cargo_command`] with the target directory `target_dir`.
pub(super) fn plugin_cargo_command_in(
    ctx: &BuildContext,
    profile: BuildProfile,
    target_dir: &Path,
    crate_types: &[&str],
) -> Command {
    let mut command = Command::new("cargo");
    command
        .args(["rustc", "--lib"])
        .args(crate_types)
        .arg("--target-dir")
        .arg(target_dir)
        .arg("--manifest-path")
        .arg(ctx.plugin_manifest());
    if !ctx.cargo_features.is_empty() {
        command.arg("--features").arg(ctx.cargo_features.join(","));
    }
    if let Some(flag) = profile.cargo_flag() {
        command.arg(flag);
    }
    if let Some(triple) = ctx.windows_arch.rust_target() {
        command.arg("--target").arg(triple);
    }
    link_c_runtime(&mut command, ctx);
    // Always derived from the manifest, never inherited, so a value left in the shell by
    // another product can't make two products share Objective-C classes.
    command.env(
        crate::metadata::WRY_OBJC_SUFFIX_ENV,
        ctx.metadata.objc_class_suffix(),
    );
    if ctx.platform == Platform::Macos {
        // plugin.toml's minimum, else one set by CI or the user.
        command.env("MACOSX_DEPLOYMENT_TARGET", ctx.metadata.macos_minimum());
    }
    symbols_env(&mut command, ctx, profile);
    super::editor_helper::editor_helper_env(&mut command, ctx, profile);
    command.current_dir(&ctx.root);
    command
}

/// [`plugin_cargo_command_in`] for a native format's own build: in the plugin's target
/// directory, or for `slice`, a `(target directory, Rust target)` of a macOS universal
/// build. The caller adds its rustc arguments after `--`.
pub(super) fn native_cargo_command(
    ctx: &BuildContext,
    profile: BuildProfile,
    crate_type: &str,
    slice: Option<(&Path, &str)>,
) -> Command {
    let target_dir = slice.map_or_else(
        || RustPluginBuild::Default.cargo_target_dir(ctx),
        |(dir, _)| dir.to_path_buf(),
    );
    let mut command =
        plugin_cargo_command_in(ctx, profile, &target_dir, &["--crate-type", crate_type]);
    if let Some((_, triple)) = slice {
        command.arg("--target").arg(triple);
    }
    command
}

/// The rustc flag that links the C runtime statically.
const STATIC_C_RUNTIME: &str = "-Ctarget-feature=+crt-static";

/// The C runtime plugin.toml's `[build] windows_runtime` names, for a Windows build: the
/// Rust code, the C++ that build scripts compile (cc follows the target feature, `/MT` or
/// `/MD`) and the clap-wrapper formats (`CLAP_WRAPPER_BUILDER_STATIC_CRT`) then share one
/// runtime. The static one, the default, leaves users nothing to install; the DLL one is
/// rustc's own default, so it needs no flag.
pub(crate) fn link_c_runtime(command: &mut Command, ctx: &BuildContext) {
    if ctx.platform != Platform::Windows || ctx.metadata.windows_runtime != WindowsRuntime::Static {
        return;
    }
    match static_c_runtime_flags(
        std::env::var_os("CARGO_ENCODED_RUSTFLAGS"),
        std::env::var_os("RUSTFLAGS"),
    ) {
        RustFlags::Config(value) => {
            command.arg("--config").arg(value);
        }
        RustFlags::Encoded(value) => {
            command.env("CARGO_ENCODED_RUSTFLAGS", value);
        }
    }
}

/// Where the static runtime flag goes.
#[derive(Debug, PartialEq, Eq)]
enum RustFlags {
    /// A `--config` value, added to the config files' flags.
    Config(String),
    /// `CARGO_ENCODED_RUSTFLAGS`: flags in the environment replace the config files' flags
    /// entirely, so the flag joins them there.
    Encoded(String),
}

/// The static runtime flag added to the flags cargo would use, given its two environment
/// variables (`CARGO_ENCODED_RUSTFLAGS` wins over `RUSTFLAGS`, as in cargo).
fn static_c_runtime_flags(
    encoded: Option<std::ffi::OsString>,
    plain: Option<std::ffi::OsString>,
) -> RustFlags {
    let existing: Option<Vec<String>> = match (encoded, plain) {
        (Some(encoded), _) => Some(
            encoded
                .to_string_lossy()
                .split('\x1f')
                .filter(|flag| !flag.is_empty())
                .map(str::to_string)
                .collect(),
        ),
        (None, Some(plain)) => Some(
            plain
                .to_string_lossy()
                .split_whitespace()
                .map(str::to_string)
                .collect(),
        ),
        (None, None) => None,
    };
    match existing {
        Some(mut flags) => {
            flags.push(STATIC_C_RUNTIME.to_string());
            RustFlags::Encoded(flags.join("\x1f"))
        }
        None => RustFlags::Config(format!(
            "target.'cfg(all(windows, target_env = \"msvc\"))'.rustflags = [\"{STATIC_C_RUNTIME}\"]"
        )),
    }
}

pub(crate) fn build_rust_plugin(
    ctx: &BuildContext,
    profile: BuildProfile,
    build: RustPluginBuild,
) -> Result<()> {
    let mut command = plugin_cargo_command(ctx, profile, build, &SHIPPED_CRATE_TYPES);
    // clap-wrapper links the static library directly rather than loading the CLAP bundle.
    let static_library = build.static_library(ctx, profile);
    print_native_libraries(ctx, &mut command, &static_library)?;
    // After the `--` print_native_libraries adds; the static library ignores it.
    command.args(super::windows_resource::link_args(
        ctx,
        super::windows_resource::Binary::Plugins,
    )?);
    run(&mut command)?;

    ensure_exists(
        &build.dynamic_library(ctx, profile),
        "dynamic plugin library",
    )?;
    ensure_exists(&static_library, "static plugin library")?;
    ensure_exists(
        &native_libraries_file(&static_library),
        "static plugin library's native library list",
    )
}

/// The file beside `static_library` that rustc writes the native libraries and frameworks
/// it needs to (`--print native-static-libs`): a static library doesn't carry them, so the
/// wrapper link adds them (see [`native_link_libraries`]).
pub(crate) fn native_libraries_file(static_library: &Path) -> PathBuf {
    let mut name = static_library
        .file_name()
        .unwrap_or_default()
        .to_os_string();
    name.push(".native-static-libs");
    static_library.with_file_name(name)
}

/// Adds `--print native-static-libs=<file>` to a `cargo rustc` that builds `static_library`.
/// rustc writes the file only when it compiles the crate, and cargo skips that while the
/// library is up to date, so a library from before the list existed is removed first to
/// make cargo rebuild it.
pub(crate) fn print_native_libraries(
    ctx: &BuildContext,
    command: &mut Command,
    static_library: &Path,
) -> Result<()> {
    let file = native_libraries_file(static_library);
    if !file.is_file() {
        remove_inside(&ctx.target_dir, static_library)?;
    }
    let mut print = std::ffi::OsString::from("native-static-libs=");
    print.push(&file);
    command.arg("--").arg("--print").arg(print);
    Ok(())
}

/// What the wrapper link adds for the static library: rustc's list from
/// `--print native-static-libs` (in `file`), as CMake link items. A macOS framework stays
/// one item (`-framework AudioToolbox`), and repeats go (Apple's linker warns about them).
/// On Windows the C runtime choices (`/defaultlib:`) are the wrapper's own, and a
/// `windows-targets` import library is named by its full path: cargo finds it through a
/// search path its crate's build script adds, which the static library doesn't carry.
pub(crate) fn native_link_libraries(ctx: &BuildContext, file: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(file).map_err(|error| {
        format!(
            "can't read the static library's native library list {}: {error}",
            file.display()
        )
    })?;
    let mut items = parse_native_libraries(&text);
    if items.iter().any(|item| is_windows_targets_library(item)) {
        let directories = windows_targets_library_dirs(ctx)?;
        for item in &mut items {
            if is_windows_targets_library(item) {
                *item = locate_windows_targets_library(item, &directories)?
                    .display()
                    .to_string();
            }
        }
    }
    Ok(items)
}

/// `windows.0.52.0.lib` (`windows.lib` before 0.48): the import library of one
/// `windows-targets` version. It declares every function its `windows-sys` versions bind,
/// from whichever DLL exports it, so it can't be left to the few Windows SDK libraries the
/// wrapper links by default.
fn is_windows_targets_library(item: &str) -> bool {
    item == "windows.lib" || (item.starts_with("windows.0.") && item.ends_with(".lib"))
}

/// The `lib` folders of the crates that carry the `windows-targets` import libraries for
/// the CPU being built for, one per version in the lock file.
fn windows_targets_library_dirs(ctx: &BuildContext) -> Result<Vec<PathBuf>> {
    let crate_name = match ctx.windows_arch {
        WindowsArch::X64 => "windows_x86_64_msvc",
        WindowsArch::Arm64 => "windows_aarch64_msvc",
    };
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(&ctx.manifest_path)
        .exec()?;
    Ok(metadata
        .packages
        .iter()
        .filter(|package| package.name.as_str() == crate_name)
        .filter_map(|package| package.manifest_path.parent())
        .map(|directory| directory.join("lib").into_std_path_buf())
        .collect())
}

fn locate_windows_targets_library(name: &str, directories: &[PathBuf]) -> Result<PathBuf> {
    directories
        .iter()
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            format!(
                "can't find {name}, the Windows import library the plugin's static library links, in the windows-targets crates of its lock file"
            )
            .into()
        })
}

fn parse_native_libraries(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut tokens = text.split_whitespace();
    while let Some(token) = tokens.next() {
        let item = match token {
            "-framework" | "-weak_framework" => match tokens.next() {
                Some(framework) => format!("{token} {framework}"),
                None => break,
            },
            _ if token.to_ascii_lowercase().starts_with("/defaultlib:") => continue,
            _ => token.to_string(),
        };
        // A repeat keeps its last place: a library later on a GNU ld command line also
        // resolves what the ones before it need.
        items.retain(|existing| *existing != item);
        items.push(item);
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_libraries_keep_frameworks_whole_and_drop_repeats() {
        assert_eq!(
            parse_native_libraries(
                "-framework AudioToolbox -lSystem -framework CoreFoundation -lc -lm -lSystem\n"
            ),
            [
                "-framework AudioToolbox",
                "-framework CoreFoundation",
                "-lc",
                "-lm",
                "-lSystem"
            ]
        );
        assert_eq!(
            parse_native_libraries("-lgcc_s -lutil -lrt -lpthread -lm -ldl -lc"),
            [
                "-lgcc_s",
                "-lutil",
                "-lrt",
                "-lpthread",
                "-lm",
                "-ldl",
                "-lc"
            ]
        );
    }

    #[test]
    fn windows_runtime_choices_are_left_out() {
        let items = parse_native_libraries(
            "windows.0.52.0.lib ole32.lib windows.lib kernel32.lib ntdll.lib /defaultlib:msvcrt",
        );
        assert_eq!(
            items,
            [
                "windows.0.52.0.lib",
                "ole32.lib",
                "windows.lib",
                "kernel32.lib",
                "ntdll.lib"
            ]
        );
        let import_libraries: Vec<_> = items
            .iter()
            .filter(|item| is_windows_targets_library(item))
            .collect();
        assert_eq!(import_libraries, ["windows.0.52.0.lib", "windows.lib"]);
    }

    #[test]
    fn a_windows_targets_import_library_is_found_in_the_version_that_ships_it() {
        let root =
            std::env::temp_dir().join(format!("nova-windows-targets-{}", std::process::id()));
        let older = root.join("windows_x86_64_msvc-0.48.5/lib");
        let newer = root.join("windows_x86_64_msvc-0.52.6/lib");
        std::fs::create_dir_all(&older).unwrap();
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::write(older.join("windows.0.48.5.lib"), b"").unwrap();
        std::fs::write(newer.join("windows.0.52.0.lib"), b"").unwrap();

        let directories = [older, newer.clone()];
        let found = locate_windows_targets_library("windows.0.52.0.lib", &directories);
        let missing = locate_windows_targets_library("windows.0.53.0.lib", &directories);
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(found.unwrap(), newer.join("windows.0.52.0.lib"));
        assert!(missing.is_err());
    }

    #[test]
    fn the_static_runtime_goes_where_cargo_reads_flags() {
        assert_eq!(
            static_c_runtime_flags(None, None),
            RustFlags::Config(
                "target.'cfg(all(windows, target_env = \"msvc\"))'.rustflags = \
                 [\"-Ctarget-feature=+crt-static\"]"
                    .to_string()
            ),
            "beside the config files' own flags"
        );
        assert_eq!(
            static_c_runtime_flags(None, Some("-C  opt-level=2 --cfg x".into())),
            RustFlags::Encoded(
                "-C\x1fopt-level=2\x1f--cfg\x1fx\x1f-Ctarget-feature=+crt-static".to_string()
            ),
            "RUSTFLAGS kept"
        );
        assert_eq!(
            static_c_runtime_flags(Some("-Cdebuginfo=1".into()), Some("ignored".into())),
            RustFlags::Encoded("-Cdebuginfo=1\x1f-Ctarget-feature=+crt-static".to_string()),
            "CARGO_ENCODED_RUSTFLAGS wins over RUSTFLAGS, as in cargo"
        );
        assert_eq!(
            static_c_runtime_flags(Some("".into()), None),
            RustFlags::Encoded("-Ctarget-feature=+crt-static".to_string()),
            "an empty variable still replaces the config files' flags"
        );
    }

    #[test]
    fn the_list_lives_beside_its_library() {
        assert_eq!(
            native_libraries_file(Path::new("/t/release/libnova_gain.a")),
            Path::new("/t/release/libnova_gain.a.native-static-libs")
        );
    }
}
