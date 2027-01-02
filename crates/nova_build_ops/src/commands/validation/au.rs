//! AUv2: auval for each plugin in the component, with Nova's checks on what it reports
//! (factory presets, channel capabilities), then pluginval.

use std::process::Command;

use super::tools::ensure_no_system_au_conflict;
use super::{ExternalValidatorConfig, validate_no_webview_without_editor};
use crate::console::{print_detail, print_warning};
use crate::context::BuildContext;
use crate::paths::ensure_exists;
use crate::process::{CommandError, Run};
use crate::profile::BuildProfile;
use crate::{OpsError, Result};

pub(super) fn validate_au(
    ctx: &BuildContext,
    profile: BuildProfile,
    config: &ExternalValidatorConfig,
) -> Result<()> {
    ensure_no_system_au_conflict(ctx)?;
    let artifact = ctx.au_bundle(profile);
    ensure_exists(&artifact, "AU artifact")?;
    validate_no_webview_without_editor(ctx, profile, &artifact)?;

    // The registrar caches component metadata, so it's restarted to see the AU just
    // installed. Best effort: auval may still find the component if `killall` fails.
    let _ = Command::new("killall")
        .args(["-9", "AudioComponentRegistrar"])
        .status();

    for plugin in &ctx.metadata.plugins {
        let code = format!(
            "{} {} {}",
            plugin.auv2_type, plugin.auv2_subtype, ctx.metadata.auv2_manufacturer_code
        );
        crate::commands::report::timed(
            ctx,
            "auval",
            "au",
            serde_json::json!({ "component": code }),
            || {
                let lines = Run::new(
                    Command::new("/usr/bin/auval")
                        .args([
                            "-v",
                            &plugin.auv2_type,
                            &plugin.auv2_subtype,
                            &ctx.metadata.auv2_manufacturer_code,
                        ])
                        .current_dir(&ctx.root),
                )
                .lines()
                .map_err(with_auval_hint)?;
                if let Some(hint) = auval_hint(&lines) {
                    print_warning(hint);
                }
                let stdout = lines.join("\n");
                validate_au_factory_presets(plugin.factory_presets, &stdout)?;
                // A MIDI processor (aumi) has no audio buses, so auval reports no
                // channel capabilities for it.
                let expected: &[(u32, u32)] = if plugin.auv2_type == "aumi" {
                    &[]
                } else {
                    &plugin.au_channels
                };
                validate_au_channel_capabilities(expected, &stdout)
            },
        )?;
    }
    if let Some(pluginval) = &config.pluginval {
        // pluginval opens AUs through the component registry, which points at the
        // user-local copy just installed.
        if let [_, _, ..] = ctx.metadata.plugins.as_slice() {
            // Several plugins in one component: given its path, pluginval only opens
            // the first, so each AU goes by identifier.
            for plugin in &ctx.metadata.plugins {
                let identifier = crate::commands::pluginval::au_identifier(
                    &plugin.auv2_type,
                    &plugin.auv2_subtype,
                    &ctx.metadata.auv2_manufacturer_code,
                );
                crate::commands::pluginval::run_pluginval(
                    ctx,
                    identifier.as_ref(),
                    "au",
                    Some(&plugin.auv2_subtype),
                    pluginval,
                )?;
            }
        } else {
            crate::commands::pluginval::run_pluginval(
                ctx,
                ctx.au_bundle(profile).as_os_str(),
                "au",
                None,
                pluginval,
            )?;
        }
    }
    Ok(())
}

/// What to change in plugin.toml for a failure auval names in `lines`, when it is one
/// with a known cause.
fn auval_hint(lines: &[String]) -> Option<&'static str> {
    // "Parameter values are different since last set - probable cause: a Meta Param Flag
    // is NOT set on a parameter that will change values of other parameters."
    lines
        .iter()
        .any(|line| line.contains("Meta Param Flag"))
        .then_some(
            "auval set a parameter and found another one changed: a parameter that moves \
             others (a preset selector, a macro) must be marked. Add `meta = true` to its \
             [[param]] in plugin.toml. Until then Logic, GarageBand and MainStage fail the \
             plugin and don't load it",
        )
}

/// auval's failure, with what to change in plugin.toml when the cause is known.
fn with_auval_hint(error: CommandError) -> OpsError {
    let hint = match &error {
        CommandError::Failed { lines, .. } => auval_hint(lines),
        _ => None,
    };
    match hint {
        Some(hint) => format!("{error}\n{hint}").into(),
        None => error.into(),
    }
}

/// Factory presets reach AU hosts as `kAudioUnitProperty_FactoryPresets`;
/// auval lists them under "HAS FACTORY PRESETS".
fn validate_au_factory_presets(expected: usize, stdout: &str) -> Result<()> {
    if expected == 0 {
        return Ok(());
    }
    let listed = parse_auval_factory_presets(stdout);
    if listed != expected {
        return Err(
            format!("AU factory presets: expected {expected}, auval listed {listed}").into(),
        );
    }
    print_detail(&format!("AU lists the {expected} factory presets"));
    Ok(())
}

/// Every main-bus layout in plugin.toml must reach AU hosts as a channel
/// capability (clap-wrapper probes for them).
fn validate_au_channel_capabilities(expected: &[(u32, u32)], stdout: &str) -> Result<()> {
    if expected.is_empty() {
        return Ok(());
    }
    let reported = parse_auval_channel_capabilities(stdout);
    let missing: Vec<_> = expected
        .iter()
        .filter(|pair| !reported.contains(pair))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "AU channel capabilities: plugin.toml declares {missing:?} (input, output), auval reported {reported:?}"
        )
        .into());
    }
    print_detail(&format!(
        "AU offers every declared layout ({} channel configurations)",
        expected.len()
    ));
    Ok(())
}

/// The (input, output) pairs auval lists under "Reported Channel Capabilities"
/// (`[2, 2]  [1, 1]  [0, 2]`), twelve to a line, up to the blank line after them.
pub(crate) fn parse_auval_channel_capabilities(output: &str) -> Vec<(u32, u32)> {
    output
        .lines()
        .skip_while(|line| !line.contains("Reported Channel Capabilities"))
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .flat_map(|line| line.split('['))
        .filter_map(|pair| {
            let (input, output) = pair.split_once(']')?.0.split_once(',')?;
            // auval shows -1 for "any"; such a pair can't be compared, so it's skipped.
            Some((input.trim().parse().ok()?, output.trim().parse().ok()?))
        })
        .collect()
}

/// How many presets auval lists under "HAS FACTORY PRESETS" (`ID:   0    Name: …`).
pub(crate) fn parse_auval_factory_presets(output: &str) -> usize {
    output
        .lines()
        .skip_while(|line| !line.contains("HAS FACTORY PRESETS"))
        .skip(1)
        .take_while(|line| line.trim_start().starts_with("ID:"))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auvals_meta_flag_failure_says_what_to_mark_in_plugin_toml() {
        let lines = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let failed = lines(
            "Testing that parameters retain value across reset and initialization\n\
             ERROR: Parameter values are different since last set - probable cause: a Meta Param Flag is NOT set on a parameter that will change values of other parameters.\n",
        );
        let hint = auval_hint(&failed).unwrap();
        assert!(hint.contains("`meta = true`"), "{hint}");
        assert!(auval_hint(&lines("AU VALIDATION SUCCEEDED.\n")).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_auval_run_carries_the_hint() {
        use std::os::unix::process::ExitStatusExt;
        let lines = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let failed = lines("ERROR: probable cause: a Meta Param Flag is NOT set\n");
        let hint = auval_hint(&failed).unwrap();
        let status = std::process::ExitStatus::from_raw(1 << 8);
        let error = with_auval_hint(CommandError::Failed {
            command: "auval -v aufx TstP ExCo".into(),
            status,
            lines: failed,
        })
        .to_string();
        assert!(error.starts_with("command failed"), "{error}");
        assert!(error.ends_with(hint), "{error}");
        let other = with_auval_hint(CommandError::Failed {
            command: "auval".into(),
            status,
            lines: lines("FATAL ERROR: OpenAComponent: result: -50\n"),
        })
        .to_string();
        assert!(!other.contains("meta"), "{other}");
    }

    #[test]
    fn counts_auval_factory_presets() {
        let output = "VERIFYING CUSTOM UI\n    PASS\n\nHAS FACTORY PRESETS\n    ID:   0    Name: Warm Pad\n    ID:   1    Name: Pluck\n\nVERIFYING CLASS INFO\n";
        assert_eq!(parse_auval_factory_presets(output), 2);
        assert_eq!(parse_auval_factory_presets("PASS\n"), 0);
    }

    #[test]
    fn parses_auval_channel_capabilities() {
        let output = "Reported Channel Capabilities (explicit):\n      [2, 2]  [1, 1]  [12, 12]  [0, 64]  [-1, -1]  \n      [13, 13]  \n\nInput/Output\n1-1   [9, 9]\n";
        // Every line of the list (auval wraps it at twelve), none after it.
        assert_eq!(
            parse_auval_channel_capabilities(output),
            vec![(2, 2), (1, 1), (12, 12), (0, 64), (13, 13)]
        );
        assert!(parse_auval_channel_capabilities("nothing").is_empty());
    }
}
