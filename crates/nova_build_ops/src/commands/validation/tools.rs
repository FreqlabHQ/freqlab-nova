//! Locating and downloading the external validators (AAX Validator, clap-validator,
//! VST3 validator).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::Result;
use crate::commands::install::macos_system_dir;
use crate::commands::pinned::CLAP_VALIDATOR;
use crate::commands::sdk::ensure_vst3_sdk_input;
use crate::context::BuildContext;
use crate::paths::{ensure_exists, make_dir_whole, remove_inside};
use crate::process::{Run, run};
use crate::settings::macos_deployment_target;
use crate::targets::{Platform, PluginFormat};

use super::quirks;

pub(super) fn ensure_aax_validator_dtt(ctx: &BuildContext) -> Result<PathBuf> {
    let root = aax_validator_dsh_root(ctx)?;
    let dtt = aax_validator_dtt_runner(&root, ctx.platform)?;
    ensure_exists(&dtt, "AAX validator DTT runner")?;
    if ctx.platform == Platform::Windows {
        normalize_windows_aax_validator_dtt_config(&root)?;
    }
    if ctx.platform == Platform::Macos {
        // Browser-downloaded Avid archives may carry quarantine attributes, and
        // `run_test.command` is not guaranteed to preserve its executable bit after
        // extraction. Normalize both here so first-run local validation behaves like CI.
        let _ = Command::new("xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        run(Command::new("chmod")
            .arg("+x")
            .arg(&dtt)
            .current_dir(&ctx.root))?;
    }
    Ok(dtt)
}

/// Applies [`quirks::dtt_arguments_in_double_quotes`] to the extracted validator's
/// `Main.valconfig`.
fn normalize_windows_aax_validator_dtt_config(root: &Path) -> Result<()> {
    // `AAX_VALIDATOR_DSH_ARCHIVE` may unpack to the archive's root or straight to
    // AAXValidatorResources: either layout is patched, so nobody repacks Avid's archive.
    for config in [
        root.join("DigiShell")
            .join("AAXValidatorResources")
            .join("Main.valconfig"),
        root.join("AAXValidatorResources").join("Main.valconfig"),
    ] {
        if !config.exists() {
            continue;
        }
        let content = fs::read_to_string(&config).map_err(|error| {
            format!(
                "failed to read AAX validator config {}: {error}",
                config.display()
            )
        })?;
        let quoted = quirks::dtt_arguments_in_double_quotes(&content);
        if quoted != content {
            fs::write(&config, quoted).map_err(|error| {
                format!(
                    "failed to write AAX validator config {}: {error}",
                    config.display()
                )
            })?;
        }
    }
    Ok(())
}

fn aax_validator_dsh_root(ctx: &BuildContext) -> Result<PathBuf> {
    let archive = aax_validator_dsh_archive(ctx)?;
    let extracted_root = ctx.target_dir.join("tools").join("aax-validator-dsh");
    // Extracted afresh for each run, into target/: Avid's validator is the developer's
    // own download and never part of a repository.
    remove_inside(&ctx.target_dir, &extracted_root)?;
    fs::create_dir_all(&extracted_root)?;
    if archive
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
    {
        // Windows validator downloads are zip archives. GitHub-hosted Windows runners
        // provide 7-Zip, and using it here avoids relying on tar implementations that
        // only support tar streams.
        run(Command::new("7z")
            .arg("x")
            .arg(&archive)
            .arg(format!("-o{}", extracted_root.display()))
            .arg("-y")
            .current_dir(&ctx.root))?;
    } else {
        run(Command::new("tar")
            .arg("-xf")
            .arg(&archive)
            .arg("--strip-components=1")
            .arg("-C")
            .arg(&extracted_root)
            .current_dir(&ctx.root))?;
    }
    Ok(extracted_root)
}

fn aax_validator_dsh_archive(ctx: &BuildContext) -> Result<PathBuf> {
    let archive = ctx
        .settings
        .path("AAX_VALIDATOR_DSH_ARCHIVE", &ctx.root)
        .ok_or("AAX validator/DSH archive path is not configured")?;
    if !archive.is_file() {
        return Err(format!("AAX validator/DSH archive not found: {}", archive.display()).into());
    }
    Ok(archive)
}

fn aax_validator_dtt_runner(root: &Path, platform: Platform) -> Result<PathBuf> {
    let runner = if platform == Platform::Windows {
        "run_test.bat"
    } else {
        "run_test.command"
    };
    for candidate in [
        root.join("DigiShell").join("DTT").join(runner),
        root.join("DTT").join(runner),
        root.join("DigiShell")
            .join("AAXValidatorResources")
            .join("Tools")
            .join("DTT")
            .join(runner),
        root.join("AAXValidatorResources")
            .join("Tools")
            .join("DTT")
            .join(runner),
    ] {
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "AAX validator DTT runner not found under {}",
        root.display()
    )
    .into())
}

/// The pinned clap-validator, downloaded and unpacked under the target folder on first
/// use. Its folder is there only once it is unpacked whole.
pub(super) fn ensure_clap_validator(ctx: &BuildContext) -> Result<PathBuf> {
    crate::commands::pluginval::require_linux_x86_64(
        ctx.platform,
        std::env::consts::ARCH,
        CLAP_VALIDATOR.name,
    )?;
    let home = ctx.target_dir.join("tools").join(CLAP_VALIDATOR.name);
    let validator_dir = home.join(CLAP_VALIDATOR.version);
    let validator = clap_validator_executable(ctx.platform, &validator_dir);
    if validator.exists() {
        return Ok(validator);
    }

    fs::create_dir_all(&home)?;
    let archive = CLAP_VALIDATOR.fetch(ctx.platform, &home)?;
    make_dir_whole(&ctx.target_dir, &validator_dir, |dir| {
        if ctx.platform == Platform::Linux {
            // GNU tar does not extract zip archives, while unzip is available on the
            // supported Ubuntu development and CI environments.
            run(Command::new("unzip")
                .arg("-o")
                .arg(&archive)
                .arg("-d")
                .arg(dir)
                .current_dir(&ctx.root))?;
        } else {
            // macOS and Windows provide bsdtar as `tar`, including zip support.
            run(Command::new("tar")
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(dir)
                .current_dir(&ctx.root))?;
        }
        if let Some(nested) = clap_validator_nested_archive(ctx.platform) {
            let nested = dir.join(nested);
            ensure_exists(&nested, "nested CLAP validator archive")?;
            run(Command::new("tar")
                .args(["-xzf"])
                .arg(nested)
                .arg("-C")
                .arg(dir)
                .current_dir(&ctx.root))?;
        }
        let unpacked = clap_validator_executable(ctx.platform, dir);
        ensure_exists(&unpacked, "CLAP validator")?;
        if ctx.platform != Platform::Windows {
            run(Command::new("chmod")
                .arg("+x")
                .arg(&unpacked)
                .current_dir(&ctx.root))?;
        }
        Ok(())
    })?;
    Ok(validator)
}

/// The archive inside the release's zip that holds the program, where there is one. Its
/// name carries an older version than the release's: that is how upstream published it.
fn clap_validator_nested_archive(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::Macos => Some("clap-validator-0.3.2-127-g152b982-macos-universal.tar.gz"),
        Platform::Windows => None,
        Platform::Linux => Some("clap-validator-0.3.2-127-g152b982-ubuntu-22.04.tar.gz"),
    }
}

fn clap_validator_executable(platform: Platform, validator_dir: &Path) -> PathBuf {
    match platform {
        Platform::Macos => validator_dir.join("binaries").join("clap-validator"),
        Platform::Windows => validator_dir.join("clap-validator.exe"),
        Platform::Linux => validator_dir.join("clap-validator"),
    }
}

pub(super) fn ensure_no_system_au_conflict(ctx: &BuildContext) -> Result<()> {
    let system_au =
        Path::new(macos_system_dir(PluginFormat::Au)).join(ctx.metadata.au_bundle_name());
    if system_au.exists() {
        return Err(format!(
            "system-wide AU already exists at {}. auval may validate that copy instead of the freshly built user-local AU. Remove the system-wide component and run validation again.",
            system_au.display()
        )
        .into());
    }
    Ok(())
}

pub(super) fn ensure_vst3_validator(ctx: &BuildContext) -> Result<PathBuf> {
    ensure_vst3_sdk_tool(ctx, "validator")
}

/// The VST3 SDK's moduleinfotool, which writes and checks a bundle's
/// moduleinfo.json (built next to the validator, from the same SDK build).
pub(crate) fn ensure_vst3_moduleinfotool(ctx: &BuildContext) -> Result<PathBuf> {
    ensure_vst3_sdk_tool(ctx, "moduleinfotool")
}

/// The file in the shared tool build naming the SDK revision it was built from.
const SDK_REVISION_STAMP: &str = "sdk-revision";

/// The revision of the VST3 SDK at `sdk`: the last commit that changed it (the submodule's
/// own commit when it is one). `None` outside a git checkout.
fn vst3_sdk_revision(sdk: &Path) -> Option<String> {
    let output = Run::new(
        Command::new("git")
            .args(["log", "-1", "--format=%H", "--", "."])
            .current_dir(sdk),
    )
    .quiet()
    .output()
    .ok()?;
    let revision = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!revision.is_empty()).then_some(revision)
}

/// Whether the tools built in `dir` are from `revision`. Another SDK revision rebuilds
/// them; with no revision known (no git), what is built is used.
fn built_from(dir: &Path, revision: Option<&str>) -> bool {
    revision.is_none_or(|revision| {
        fs::read_to_string(dir.join(SDK_REVISION_STAMP)).is_ok_and(|stamp| stamp.trim() == revision)
    })
}

/// One of the VST3 SDK's command-line tools (`target` is its CMake target and binary name).
fn ensure_vst3_sdk_tool(ctx: &BuildContext, target: &str) -> Result<PathBuf> {
    ensure_vst3_sdk_input(ctx)?;

    let executable = if ctx.platform == Platform::Windows {
        format!("{target}.exe")
    } else {
        target.to_string()
    };
    let shared_validator_dir = ctx
        .target_dir
        .parent()
        .map(|path| path.join("vst3sdk-validator"))
        .unwrap_or_else(|| ctx.target_dir.join("vst3sdk-validator"));
    let validator_bin_dir = shared_validator_dir.join("bin");
    let validator = validator_bin_dir.join("Debug").join(&executable);
    let validator_without_config = validator_bin_dir.join(&executable);
    let sdk = ctx.wrapper_dir.join("vst3sdk");
    let revision = vst3_sdk_revision(&sdk);

    if built_from(&shared_validator_dir, revision.as_deref()) {
        if validator.exists() {
            return Ok(validator);
        }
        if validator_without_config.exists() {
            return Ok(validator_without_config);
        }
    }

    // The validator doesn't depend on the plugin or its profile, so one Debug build is
    // shared by every plugin validation in the same target namespace.
    let build_dir = shared_validator_dir;
    let mut configure = Command::new("cmake");
    configure
        .arg("-S")
        .arg(&sdk)
        .arg("-B")
        .arg(&build_dir)
        .arg("-DSMTG_ENABLE_VST3_HOSTING_EXAMPLES=ON")
        .arg("-DSMTG_ENABLE_VST3_PLUGIN_EXAMPLES=OFF")
        .arg("-DSMTG_ENABLE_VSTGUI_SUPPORT=OFF");
    if ctx.platform == Platform::Macos {
        // The SDK defaults to macOS 10.13, which current Xcode releases reject before the
        // compiler probe.
        configure
            .arg(format!(
                "-DCMAKE_OSX_DEPLOYMENT_TARGET={}",
                macos_deployment_target()
            ))
            .arg("-G")
            .arg("Xcode");
    }
    run(configure.current_dir(&ctx.root))?;

    crate::commands::cmake::build_target(ctx, &build_dir, target, "Debug")?;
    if let Some(revision) = &revision {
        fs::write(build_dir.join(SDK_REVISION_STAMP), revision)?;
    }

    if validator.exists() {
        Ok(validator)
    } else {
        ensure_exists(&validator_without_config, &format!("VST3 SDK {target}"))?;
        Ok(validator_without_config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sdk_tools_are_rebuilt_when_the_sdk_revision_changes() {
        let dir = std::env::temp_dir().join(format!("nova-vst3-tools-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Built before revisions were stamped: rebuilt.
        assert!(!built_from(&dir, Some("aaaa")));
        fs::write(dir.join(SDK_REVISION_STAMP), "aaaa").unwrap();
        assert!(built_from(&dir, Some("aaaa")));
        assert!(!built_from(&dir, Some("bbbb")));
        // No revision to compare with: what is built stays.
        assert!(built_from(&dir, None));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_vendored_sdk_has_a_revision() {
        let sdk =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/clap_wrapper_builder/vst3sdk");
        if sdk.join("CMakeLists.txt").exists() {
            let revision = vst3_sdk_revision(&sdk).unwrap();
            assert_eq!(revision.len(), 40, "{revision}");
        }
    }
}
