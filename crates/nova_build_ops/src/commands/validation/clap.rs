//! clap-validator, with the test exclusions a plugin's features call for.

use std::path::Path;
use std::process::Command;

use super::tools::ensure_clap_validator;
use super::{ClapValidatorConfig, ClapValidatorTestExclusion};
use crate::Result;
use crate::commands::pinned::CLAP_VALIDATOR;
use crate::console::print_detail;
use crate::context::BuildContext;
use crate::paths::ensure_exists;
use crate::process::run;
use crate::profile::BuildProfile;

pub(super) fn validate_clap(
    ctx: &BuildContext,
    profile: BuildProfile,
    config: &ClapValidatorConfig,
) -> Result<()> {
    let clap = ctx.clap_bundle(profile);
    ensure_exists(&clap, "CLAP artifact")?;
    let validator = ensure_clap_validator(ctx)?;
    for exclusion in &config.test_exclusions {
        print_detail(&format!(
            "CLAP validator test exclusion: {} ({})",
            exclusion.filter, exclusion.reason
        ));
    }
    // clap-validator's wrong-namespace test compares every parameter
    // before and after one block of white noise, read-only outputs included, so a meter
    // that moves (as it should) fails it. It still runs for plugins without outputs,
    // which covers the shared namespace check.
    let mut clap_config = config.clone();
    if ctx
        .metadata
        .plugins
        .iter()
        .any(|plugin| plugin.output_params)
    {
        let exclusion = ClapValidatorTestExclusion {
            filter: "^param-set-wrong-namespace$".to_string(),
            reason: "read-only output parameters (meters) legitimately change while processing"
                .to_string(),
        };
        print_detail(&format!(
            "CLAP validator test exclusion: {} ({})",
            exclusion.filter, exclusion.reason
        ));
        clap_config.test_exclusions.push(exclusion);
    }
    // clap-validator 0.4.1 deadlocks when one get_metadata call reports
    // several presets in a container (begin_preset holds its result lock while
    // flush_preset takes it again), which is how factory presets are reported. Only
    // plugins with factory presets skip those tests; Nova's CLAP host tests cover
    // their discovery and loading.
    if ctx
        .metadata
        .plugins
        .iter()
        .any(|plugin| plugin.factory_presets > 0)
    {
        let exclusion = ClapValidatorTestExclusion {
            filter: "^preset-discovery-(crawl|load)$".to_string(),
            reason: "clap-validator 0.4.1 deadlocks on a preset container with several presets (begin_preset holds its result lock while flush_preset takes it); Nova's CLAP host tests cover factory preset discovery and loading".to_string(),
        };
        print_detail(&format!(
            "CLAP validator test exclusion: {} ({})",
            exclusion.filter, exclusion.reason
        ));
        clap_config.test_exclusions.push(exclusion);
    }
    let mut command = clap_validator_command(&validator, &clap, &clap_config);
    let excluded: Vec<_> = clap_config
        .test_exclusions
        .iter()
        .map(|exclusion| {
            serde_json::json!({ "filter": exclusion.filter, "reason": exclusion.reason })
        })
        .collect();
    crate::commands::report::timed(
        ctx,
        "clap-validator",
        "clap",
        serde_json::json!({ "version": CLAP_VALIDATOR.version, "excluded": excluded }),
        || Ok(run(command.current_dir(&ctx.root))?),
    )?;
    Ok(())
}

fn clap_validator_command(validator: &Path, clap: &Path, config: &ClapValidatorConfig) -> Command {
    let mut command = Command::new(validator);
    command
        .env("NOVA_PLUGIN_VALIDATOR", "1")
        .arg("validate")
        .arg(clap)
        .arg("--only-failed");
    for exclusion in &config.test_exclusions {
        // clap-validator 0.4.1 accepts repeatable regular expressions through --exclude.
        command.arg("--exclude").arg(&exclusion.filter);
    }
    command
}

#[cfg(test)]
mod tests;
