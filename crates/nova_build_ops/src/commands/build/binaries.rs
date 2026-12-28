//! Release binaries ship stripped; `nova build --symbols` keeps what a crash report needs
//! beside each bundle.
//!
//! - macOS: `strip -x` (local symbols out, exported ones kept: what the linker's `-x`
//!   does). With `--symbols`, a `<bundle>.dSYM` from `dsymutil` first (the Rust code built
//!   with line tables), which Xcode, `atos` and crash reporters match to the binary by UUID.
//! - Linux: `strip --strip-unneeded`; with `--symbols`, `<bundle>.debug` from
//!   `objcopy --only-keep-debug`, linked to the binary with `--add-gnu-debuglink`.
//! - Windows: MSVC binaries carry no symbols to strip (they are in the PDB the linker
//!   writes beside them in the build tree); `--symbols` copies each binary's PDB beside
//!   it as `<file name>.pdb` (`Nova Gain.clap.pdb`, `Nova Gain.vst3.pdb`), so binaries
//!   built from one crate don't share a name.
//!
//! Debug builds are left alone. Runs before code signing, which the strip would break.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::context::BuildContext;
use crate::paths::copy_path;
use crate::paths::remove_inside;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::Platform;

/// Strips the executables of `artifact` (a bundle or a single library file) and,
/// with `ctx.symbols`, writes their symbols beside it first. Release only.
pub(crate) fn finish_release_binaries(
    ctx: &BuildContext,
    profile: BuildProfile,
    artifact: &Path,
) -> Result<()> {
    if profile != BuildProfile::Release {
        return Ok(());
    }
    for executable in executables(artifact)? {
        match ctx.platform {
            Platform::Macos => {
                if ctx.symbols {
                    let dsym = symbols_path(artifact, &executable, "dSYM");
                    remove_inside(&ctx.nova_dir(), &dsym)?;
                    run(Command::new("dsymutil")
                        .arg(&executable)
                        .arg("-o")
                        .arg(&dsym))?;
                }
                run(Command::new("strip").arg("-x").arg(&executable))?;
            }
            Platform::Linux => {
                if ctx.symbols {
                    let debug = symbols_path(artifact, &executable, "debug");
                    run(Command::new("objcopy")
                        .arg("--only-keep-debug")
                        .arg(&executable)
                        .arg(&debug))?;
                    run(Command::new("strip")
                        .arg("--strip-unneeded")
                        .arg(&executable))?;
                    run(Command::new("objcopy")
                        .arg(format!("--add-gnu-debuglink={}", debug.display()))
                        .arg(&executable))?;
                } else {
                    run(Command::new("strip")
                        .arg("--strip-unneeded")
                        .arg(&executable))?;
                }
            }
            Platform::Windows => {}
        }
    }
    Ok(())
}

/// Fails unless `library` exports `symbol`: a native format's entry, which the plugin
/// crate exports only if its export macro has that format's arm (`nova_plugin::export_entry!`
/// does). Without the check a crate exporting only CLAP builds a bundle no host can open.
/// `nm` on macOS and Linux; Windows (no `nm` with MSVC) isn't checked.
pub(crate) fn ensure_exported(
    platform: Platform,
    library: &Path,
    symbol: &str,
    format: &str,
) -> Result<()> {
    let mut nm = Command::new("nm");
    match platform {
        Platform::Macos => nm.arg("-gU"),
        Platform::Linux => nm.args(["-D", "--defined-only"]),
        Platform::Windows => return Ok(()),
    };
    let output = nm.arg(library).output()?;
    if !output.status.success() {
        return Err(format!("nm couldn't read {}", library.display()).into());
    }
    if lists_symbol(&String::from_utf8_lossy(&output.stdout), platform, symbol) {
        return Ok(());
    }
    Err(format!(
        "{} doesn't export {symbol}, the {format} entry: export the plugin with \
         `nova_plugin::export_plugin!`, `export_plugins!` or `export_entry!`",
        library.display()
    )
    .into())
}

/// Whether `nm` output lists `symbol` (with Mach-O's leading underscore on macOS).
fn lists_symbol(nm: &str, platform: Platform, symbol: &str) -> bool {
    let name = match platform {
        Platform::Macos => format!("_{symbol}"),
        Platform::Linux | Platform::Windows => symbol.to_string(),
    };
    nm.lines()
        .any(|line| line.split_whitespace().last() == Some(name.as_str()))
}

/// Windows `--symbols`: the plugin library's PDB beside the CLAP.
pub(crate) fn copy_windows_pdb(ctx: &BuildContext, profile: BuildProfile) -> Result<()> {
    copy_windows_pdb_to(ctx, profile, &ctx.clap_bundle(profile))
}

/// `--symbols` on Windows: the PDB of the plugin crate's last build, copied beside
/// `binary` (a file or a bundle) as `<file name>.pdb`.
pub(crate) fn copy_windows_pdb_to(
    ctx: &BuildContext,
    profile: BuildProfile,
    binary: &Path,
) -> Result<()> {
    if ctx.platform != Platform::Windows || profile != BuildProfile::Release || !ctx.symbols {
        return Ok(());
    }
    let pdb = ctx.cargo_profile_dir(profile).join(format!(
        "{}.pdb",
        ctx.metadata.package_name.replace('-', "_")
    ));
    if !pdb.is_file() {
        return Err(format!("--symbols: no PDB at {}", pdb.display()).into());
    }
    let mut name = binary
        .file_name()
        .ok_or_else(|| format!("--symbols: {} has no file name", binary.display()))?
        .to_os_string();
    name.push(".pdb");
    copy_path(&pdb, &binary.with_file_name(name))
}

/// Where the symbols of `executable` (inside `artifact`) go: beside the artifact, named
/// after the bundle that holds the executable (`Nova Gain.vst3.dSYM`).
fn symbols_path(artifact: &Path, executable: &Path, extension: &str) -> PathBuf {
    let owner = executable
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "Contents"))
        .and_then(Path::parent)
        .unwrap_or(executable);
    let name = owner
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let directory = artifact.parent().unwrap_or(artifact);
    directory.join(format!("{name}.{extension}"))
}

/// The executables in `artifact`: the file itself, or every file in a bundle's
/// `Contents/MacOS` and every `.so` (Linux VST3 layout), nested bundles included.
fn executables(artifact: &Path) -> Result<Vec<PathBuf>> {
    if artifact.is_file() {
        return Ok(vec![artifact.to_path_buf()]);
    }
    let mut found = Vec::new();
    let mut pending = vec![artifact.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let in_macos = directory.file_name().is_some_and(|name| name == "MacOS");
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                // A dSYM written into a bundle by mistake is not an executable to strip.
                if path.extension().is_none_or(|extension| extension != "dSYM") {
                    pending.push(path);
                }
            } else if kind.is_file()
                && (in_macos || path.extension().is_some_and(|extension| extension == "so"))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_an_exported_entry_in_nm_output() {
        let mac = "0000000000001444 T _get_clap_entry\n00000000002cce50 S _clap_entry\n";
        assert!(lists_symbol(mac, Platform::Macos, "clap_entry"));
        assert!(!lists_symbol(mac, Platform::Macos, "GetPluginFactory"));
        assert!(!lists_symbol(mac, Platform::Macos, "get_clap"));
        let linux = "0000000000012340 T GetPluginFactory\n";
        assert!(lists_symbol(linux, Platform::Linux, "GetPluginFactory"));
    }

    #[test]
    fn finds_bundle_executables_and_names_their_symbols_after_the_bundle() {
        let root = std::env::temp_dir().join(format!("nova-binaries-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bundle = root.join("Nova Gain.vst3");
        let macos = bundle.join("Contents/MacOS");
        let nested = bundle.join("Contents/PlugIns/Nova Gain.clap/Contents/MacOS");
        let linux = bundle.join("Contents/x86_64-linux");
        for directory in [&macos, &nested, &linux, &bundle.join("Contents/Resources")] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(macos.join("Nova Gain"), b"").unwrap();
        fs::write(nested.join("Nova Gain"), b"").unwrap();
        fs::write(linux.join("Nova Gain.so"), b"").unwrap();
        fs::write(bundle.join("Contents/Info.plist"), b"").unwrap();
        fs::write(bundle.join("Contents/Resources/moduleinfo.json"), b"").unwrap();

        let found = executables(&bundle).unwrap();
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(
            symbols_path(&bundle, &macos.join("Nova Gain"), "dSYM"),
            root.join("Nova Gain.vst3.dSYM")
        );
        assert_eq!(
            symbols_path(&bundle, &nested.join("Nova Gain"), "dSYM"),
            root.join("Nova Gain.clap.dSYM")
        );
        // A bare library (a Linux or Windows CLAP) is its own executable.
        let library = root.join("Nova Gain.clap");
        fs::write(&library, b"").unwrap();
        assert_eq!(
            executables(&library).unwrap(),
            std::slice::from_ref(&library)
        );
        assert_eq!(
            symbols_path(&library, &library, "debug"),
            root.join("Nova Gain.clap.debug")
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
