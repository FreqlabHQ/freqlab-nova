//! VST3: Steinberg's validator, then Nova's own checks on its output (class IDs, the
//! factory preset program list) and the bundle's moduleinfo.json.

use std::path::Path;
use std::process::Command;

use super::tools::{ensure_vst3_moduleinfotool, ensure_vst3_validator};
use super::{ExternalValidatorConfig, validate_no_webview_without_editor};
use crate::Result;
use crate::console::print_detail;
use crate::context::BuildContext;
use crate::paths::ensure_exists;
use crate::process::Run;
use crate::profile::BuildProfile;
use crate::targets::Platform;

pub(super) fn validate_vst3(
    ctx: &BuildContext,
    profile: BuildProfile,
    config: &ExternalValidatorConfig,
) -> Result<()> {
    let vst3 = ctx.vst3_bundle(profile);
    ensure_exists(&vst3, "VST3 artifact")?;
    validate_no_webview_without_editor(ctx, profile, &vst3)?;
    let validator = ensure_vst3_validator(ctx)?;
    crate::commands::report::timed(ctx, "vst3-validator", "vst3", serde_json::json!({}), || {
        let output = Run::new(
            Command::new(&validator)
                .env("NOVA_PLUGIN_VALIDATOR", "1")
                .arg(&vst3)
                .current_dir(&ctx.root),
        )
        .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        print!("{stdout}");
        eprint!("{stderr}");
        // The VST3 validator prints the class IDs hosts see while it scans the bundle; the
        // component-ID byte-order check reads them there. moduleinfo.json is then checked
        // with moduleinfotool on macOS and Linux only: on Windows it can keep GUI or runtime
        // dependencies alive after validation and hang CI (see `validate_vst3_moduleinfo`).
        validate_vst3_component_ids(ctx, &vst3, &stdout, &stderr)?;
        validate_vst3_program_lists(ctx, &stdout, &stderr)?;
        validate_vst3_moduleinfo(ctx, &vst3)
    })?;
    if let Some(pluginval) = &config.pluginval {
        // pluginval's VST3 host lists every class of a bundle, so one run covers a
        // bundle of several plugins.
        crate::commands::pluginval::run_pluginval(ctx, vst3.as_os_str(), "vst3", None, pluginval)?;
    }
    Ok(())
}

fn validate_vst3_component_ids(
    ctx: &BuildContext,
    vst3: &Path,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    let actual = parse_vst3_validator_cids(stdout)
        .into_iter()
        .chain(parse_vst3_validator_cids(stderr))
        .collect::<Vec<_>>();
    // The native build lists each plugin's controller class after its processor.
    let native = ctx.vst3_backend() == nova_manifest::Backend::Native;
    let expected = ctx
        .metadata
        .plugins
        .iter()
        .flat_map(|plugin| {
            let controller = native.then(|| {
                nova_manifest::vst3::class_id_string(nova_manifest::vst3::name_uuid(&format!(
                    "{}{}",
                    plugin.plugin_id,
                    nova_manifest::vst3::CONTROLLER_SUFFIX
                )))
            });
            std::iter::once(normalize_vst3_cid(&plugin.vst3_component_id)).chain(controller)
        })
        .collect::<Vec<_>>();

    if actual != expected {
        return Err(format!(
            "VST3 component ID mismatch for {}: metadata={expected:?}, validator={actual:?}",
            vst3.display()
        )
        .into());
    }

    print_detail("VST3 class IDs match plugins.vst3_component_id");
    Ok(())
}

/// The bundle's moduleinfo.json (written by the build) must describe what
/// its factory really holds: the SDK's moduleinfotool loads the bundle and compares.
fn validate_vst3_moduleinfo(ctx: &BuildContext, vst3: &Path) -> Result<()> {
    let info = vst3
        .join("Contents")
        .join("Resources")
        .join("moduleinfo.json");
    if ctx.platform == Platform::Windows || !info.is_file() {
        return Ok(());
    }
    let tool = ensure_vst3_moduleinfotool(ctx)?;
    let output = Command::new(&tool)
        .arg("-validate")
        .arg("-path")
        .arg(vst3)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "moduleinfo.json doesn't match the VST3 factory: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    print_detail("VST3 moduleinfo.json matches the factory");
    Ok(())
}

/// Factory presets reach VST3 hosts as the root unit's "Presets" program
/// list (clap-wrapper, from CLAP preset discovery): every plugin with presets must show
/// them all, by the time the validator first scans.
fn validate_vst3_program_lists(ctx: &BuildContext, stdout: &str, stderr: &str) -> Result<()> {
    let Some(expected) = ctx
        .metadata
        .plugins
        .iter()
        .map(|plugin| plugin.factory_presets)
        .max()
        .filter(|count| *count > 0)
    else {
        return Ok(());
    };
    let lists: Vec<usize> = parse_vst3_preset_lists(stdout)
        .into_iter()
        .chain(parse_vst3_preset_lists(stderr))
        .collect();
    if lists.is_empty() || lists.iter().any(|count| *count != expected) {
        return Err(format!(
            "VST3 program list: expected {expected} factory presets in the \"Presets\" list, the validator saw {lists:?}"
        )
        .into());
    }
    print_detail(&format!(
        "VST3 program list shows the {expected} factory presets"
    ));
    Ok(())
}

/// The program counts of the "Presets" program lists the VST3 validator scanned
/// (`Programlist 001 (id=…):  "Presets" (3 programs).`).
pub(crate) fn parse_vst3_preset_lists(output: &str) -> Vec<usize> {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.split_once("\"Presets\" (")?.1;
            line.contains("Programlist")
                .then(|| rest.split_once(" programs")?.0.trim().parse().ok())?
        })
        .collect()
}

/// The plugin class IDs the VST3 validator lists. A plugin-compatibility class (a plugin
/// that replaces older ones, plugin.toml `vst3_replaces`) is the factory's, not a plugin's.
pub(crate) fn parse_vst3_validator_cids(output: &str) -> Vec<String> {
    let mut cids = Vec::new();
    let mut compatibility = false;
    for line in output.lines().map(str::trim_start) {
        if line.starts_with("Class Info") {
            compatibility = false;
        } else if let Some(category) = line.strip_prefix("category = ") {
            compatibility = category.contains("Plugin Compatibility");
        } else if let Some((_, cid)) = line.split_once("cid = ")
            && !compatibility
        {
            cids.push(normalize_vst3_cid(cid));
        }
    }
    cids
}

fn normalize_vst3_cid(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_hexdigit())
        .flat_map(char::to_uppercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vst3_validator_cids_from_logged_output() {
        let output = r#"
* Scanning classes...
  Class Info 0:
    name = Nova Gain
    cid = 822011CA37EC5CEF92D7EC7E67207195
  Class Info 1:
    name = Companion Controller
    cid = ffff664c-b963-53e6-87cc-2a7ceb29674b
  Class Info 2:
    name = Compatibility
    category = Plugin Compatibility Class
    cid = ADCA4AD58E4F5885A151E72752440CDE
"#;

        assert_eq!(
            parse_vst3_validator_cids(output),
            vec![
                "822011CA37EC5CEF92D7EC7E67207195".to_string(),
                "FFFF664CB96353E687CC2A7CEB29674B".to_string(),
            ]
        );
    }

    #[test]
    fn parses_vst3_preset_program_lists() {
        let output = r#"
Info:  Programlist 000 (id=11534466):  "Program Changes" (128 programs).
Info:  Programlist 001 (id=12582912): "P" No programs!!! (programCount is null!)
Info:  Programlist 001 (id=12582912):  "Presets" (0 programs).
Info:  Programlist 001 (id=12582912):  "Presets" (3 programs).
Info:  Programlist 001->Program 000: "Warm Pad"
"#;
        assert_eq!(parse_vst3_preset_lists(output), vec![0, 3]);
    }
}
