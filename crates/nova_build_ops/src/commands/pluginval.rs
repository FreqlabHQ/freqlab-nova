//! pluginval 2 for VST3 and AU: download (the release pinned in `pinned`), run at each
//! configured strictness level with real-time checks, and write JSON reports.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::pinned::PLUGINVAL;
use crate::console::print_detail;
use crate::context::BuildContext;
use crate::paths::{ensure_exists, make_dir_whole};
use crate::process::run;
use crate::targets::Platform;
use crate::{ErrorKind, OpsError, Result};

/// pluginval's strictness levels and real-time checking.
#[derive(Debug, Clone)]
pub struct PluginvalConfig {
    /// Each level runs separately, e.g. `[5, 10]`: 5 is pluginval's standard, 10 adds the
    /// extreme and stress tests and real-time checks outside `process`.
    pub strictness: Vec<u8>,
    /// Real-time checking as asked; off on Windows, and lowered for a VST3 with MIDI, where
    /// pluginval's own host allocates inside the checked region.
    pub rtcheck: PluginvalRtcheck,
    /// Fixed seed so a failure can be replayed.
    pub random_seed: String,
    /// Headless CI: skip tests that open the editor.
    pub skip_gui_tests: bool,
}

/// pluginval's `--rtcheck` (RealtimeSanitizer interception of malloc, locks, syscalls…
/// inside `process`; macOS and Linux only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginvalRtcheck {
    /// No real-time checks.
    Disabled,
    /// Every processed block is checked.
    Enabled,
    /// The first block of each test isn't checked.
    Relaxed,
}

impl PluginvalRtcheck {
    fn arg(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Enabled => "enabled",
            Self::Relaxed => "relaxed",
        }
    }
}

/// Runs pluginval at each configured strictness level and writes its JSON
/// report beside the validation report, in
/// `<cargo target>/nova-plugins/<plugin dir>/validation/<package>/`.
///
/// `plugin` is the bundle, or (for one AU of a component with several) the AU's
/// identifier from [`au_identifier`]; `tag` then names its reports
/// (`pluginval-au-<tag>-s5.json`).
pub(super) fn run_pluginval(
    ctx: &BuildContext,
    plugin: &std::ffi::OsStr,
    format: &str,
    tag: Option<&str>,
    config: &PluginvalConfig,
) -> Result<()> {
    let pluginval = ensure_pluginval(ctx)?;
    let reports = ctx.target_dir.join("validation").join(&ctx.package_name);
    fs::create_dir_all(&reports)?;
    let instrument = ctx
        .metadata
        .plugins
        .iter()
        .any(|plugin| plugin.auv2_type == "aumu");
    let midi_output = ctx.metadata.plugins.iter().any(|plugin| plugin.midi_output);
    let mut rtcheck = config.rtcheck;
    if ctx.platform == Platform::Windows {
        // RealtimeSanitizer isn't available on Windows.
        rtcheck = PluginvalRtcheck::Disabled;
    } else if rtcheck != PluginvalRtcheck::Disabled && midi_output && format == "vst3" {
        // pluginval's VST3 host grows its output event list (realloc) inside the
        // checked region whenever a block carries more MIDI out than before. Nova's own
        // output path is covered by the debug allocation check in the CLAP host tests.
        rtcheck = PluginvalRtcheck::Disabled;
        print_detail(
            "pluginval: VST3 with MIDI output, real-time checks off (the host's output event list allocates)",
        );
    } else if rtcheck == PluginvalRtcheck::Enabled && instrument && format == "vst3" {
        // pluginval's VST3 host grows its own MIDI event list inside the checked
        // region on the first block it sends notes, and the check stops the whole run
        // there. Relaxed skips only each test's first block.
        rtcheck = PluginvalRtcheck::Relaxed;
        print_detail(
            "pluginval: VST3 instrument, real-time checks relaxed (the host's first-block MIDI allocation is pluginval's own)",
        );
    }
    for &level in &config.strictness {
        let label = match tag {
            Some(tag) => format!("{format}-{tag}"),
            None => format.to_string(),
        };
        let report = reports.join(format!("pluginval-{label}-s{level}.json"));
        let mut command = Command::new(&pluginval);
        command
            .arg("validate")
            .args(["--strictness-level", &level.to_string()])
            .args(["--rtcheck", rtcheck.arg()])
            .args(["--random-seed", &config.random_seed])
            .arg("--json-results")
            .arg(&report)
            .arg("--output-dir")
            .arg(&reports);
        if config.skip_gui_tests {
            command.arg("--skip-gui-tests");
        }
        command.arg(plugin).current_dir(&ctx.root);
        print_detail(&format!(
            "pluginval {label}: strictness {level}, rtcheck {}",
            rtcheck.arg()
        ));
        let started = std::time::Instant::now();
        let result = run(&mut command);
        let summary = fs::read_to_string(&report)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .map(|json| json["summary"].clone());
        super::report::record(
            ctx,
            serde_json::json!({
                "validator": "pluginval",
                "version": PLUGINVAL.version,
                "format": format,
                "plugin": tag,
                "strictness": level,
                "rtcheck": rtcheck.arg(),
                "ok": result.is_ok(),
                "duration_ms": started.elapsed().as_millis() as u64,
                "tests": summary.as_ref().map(|s| s["tests"].clone()),
                "passed": summary.as_ref().map(|s| s["passed"].clone()),
                "failed": summary.as_ref().map(|s| s["failed"].clone()),
                "report": report,
            }),
        );
        if let Some(summary) = &summary {
            println!(
                "pluginval {label} s{level}: {} of {} passed, {} failed ({})",
                summary["passed"],
                summary["tests"],
                summary["failed"],
                report.display()
            );
        }
        result?;
    }
    Ok(())
}

/// The identifier pluginval opens one installed AU by:
/// `AudioUnit:<category>/<type>,<subtype>,<manufacturer>`. Given a component's path, it
/// only reads its first `AudioComponents` entry, so a component holding several plugins
/// (plugin.toml `[bundle]`) is validated one AU at a time through these.
pub(super) fn au_identifier(au_type: &str, subtype: &str, manufacturer: &str) -> String {
    // The category prefixes pluginval's AU host puts on an identifier.
    let category = match au_type {
        "aumu" => "Synths/",
        "aufx" | "aumf" => "Effects/",
        "augn" => "Generators/",
        "aupn" => "Panners/",
        "aumx" => "Mixers/",
        "aumi" => "MidiEffects/",
        _ => "",
    };
    format!("AudioUnit:{category}{au_type},{subtype},{manufacturer}")
}

/// pluginval and clap-validator publish Linux builds for x86_64 only. On another Linux
/// architecture (aarch64), say so instead of downloading a binary that can't run.
pub(super) fn require_linux_x86_64(platform: Platform, arch: &str, tool: &str) -> Result<()> {
    if platform == Platform::Linux && arch != "x86_64" {
        return Err(OpsError::new(
            ErrorKind::ToolMissing,
            format!(
                "{tool} publishes Linux builds for x86_64 only (this is {arch}); validate on an \
                 x86_64 machine or container"
            ),
        ));
    }
    Ok(())
}

/// pluginval's Linux build is made on Ubuntu 24.04 and needs glibc 2.38; on an older system
/// (the Ubuntu 22.04 build container) it can't start. Say so, and how to go on.
fn require_glibc(platform: Platform, have: Option<(u32, u32)>, tool: &str) -> Result<()> {
    const NEEDED: (u32, u32) = (2, 38);
    match have {
        Some(have) if platform == Platform::Linux && have < NEEDED => Err(OpsError::new(
            ErrorKind::ToolMissing,
            format!(
                "{tool}'s Linux build needs glibc {}.{} (Ubuntu 24.04), this system has {}.{}; \
                     pass --no-pluginval, or run it on a newer system",
                NEEDED.0, NEEDED.1, have.0, have.1
            ),
        )),
        _ => Ok(()),
    }
}

/// The running glibc's version (`None` off glibc Linux).
fn glibc_version() -> Option<(u32, u32)> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn gnu_get_libc_version() -> *const std::ffi::c_char;
        }
        // SAFETY: returns a static NUL-terminated string such as "2.35".
        let version = unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) };
        let mut parts = version.to_str().ok()?.split('.');
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        None
    }
}

/// The pinned pluginval, downloaded and unpacked under the target folder on first use.
fn ensure_pluginval(ctx: &BuildContext) -> Result<PathBuf> {
    require_linux_x86_64(ctx.platform, std::env::consts::ARCH, PLUGINVAL.name)?;
    require_glibc(ctx.platform, glibc_version(), PLUGINVAL.name)?;
    let home = ctx.target_dir.join("tools").join(PLUGINVAL.name);
    let dir = home.join(PLUGINVAL.version);
    let executable_in = |dir: &Path| {
        dir.join(match ctx.platform {
            Platform::Macos => "pluginval.app/Contents/MacOS/pluginval",
            Platform::Windows => "pluginval.exe",
            Platform::Linux => "pluginval",
        })
    };
    let executable = executable_in(&dir);
    if executable.exists() {
        return Ok(executable);
    }
    fs::create_dir_all(&home)?;
    let zip = PLUGINVAL.fetch(ctx.platform, &home)?;
    // Its folder is there only once it is unpacked whole.
    make_dir_whole(&ctx.target_dir, &dir, |dir| {
        // `ditto` keeps the macOS app bundle's symlinks and code signature intact.
        let mut unpack = if ctx.platform == Platform::Macos {
            let mut command = Command::new("ditto");
            command.args(["-x", "-k"]).arg(&zip).arg(dir);
            command
        } else if ctx.platform == Platform::Linux {
            let mut command = Command::new("unzip");
            command.arg("-o").arg(&zip).arg("-d").arg(dir);
            command
        } else {
            let mut command = Command::new("tar");
            command.arg("-xf").arg(&zip).arg("-C").arg(dir);
            command
        };
        run(unpack.current_dir(&ctx.root))?;
        ensure_exists(&executable_in(dir), "pluginval")
    })?;
    Ok(executable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_validators_are_refused_off_x86_64_with_a_tool_missing_error() {
        let error = require_linux_x86_64(Platform::Linux, "aarch64", "pluginval").unwrap_err();
        assert_eq!(error.kinds(), [ErrorKind::ToolMissing]);
        assert!(error.to_string().contains("x86_64 only"));
        assert!(require_linux_x86_64(Platform::Linux, "x86_64", "pluginval").is_ok());
        assert!(require_linux_x86_64(Platform::Macos, "aarch64", "pluginval").is_ok());
    }

    #[test]
    fn pluginval_is_refused_on_linux_older_than_glibc_2_38() {
        let error = require_glibc(Platform::Linux, Some((2, 35)), "pluginval").unwrap_err();
        assert_eq!(error.kinds(), [ErrorKind::ToolMissing]);
        assert!(error.to_string().contains("--no-pluginval"));
        assert!(require_glibc(Platform::Linux, Some((2, 39)), "pluginval").is_ok());
        assert!(require_glibc(Platform::Linux, None, "pluginval").is_ok());
        assert!(require_glibc(Platform::Macos, Some((2, 35)), "pluginval").is_ok());
    }

    #[test]
    fn au_identifiers_match_juces() {
        assert_eq!(
            au_identifier("aufx", "NvBl", "Frql"),
            "AudioUnit:Effects/aufx,NvBl,Frql"
        );
        assert_eq!(
            au_identifier("aumf", "NvDk", "Frql"),
            "AudioUnit:Effects/aumf,NvDk,Frql"
        );
        assert_eq!(
            au_identifier("aumu", "NvSy", "Frql"),
            "AudioUnit:Synths/aumu,NvSy,Frql"
        );
        assert_eq!(
            au_identifier("aumi", "NvAr", "Frql"),
            "AudioUnit:MidiEffects/aumi,NvAr,Frql"
        );
    }
}
