//! The validator policy `validate` runs with: strictness and the required AAX tests. The
//! validator releases themselves are pinned in `nova_build_ops`.

use nova_build_ops::{
    AaxValidatorConfig, ClapValidatorConfig, ExternalValidatorConfig, PluginvalConfig,
    PluginvalRtcheck, SkippedValidatorTest,
};

use super::{RtcheckArg, ValidateArgs};

pub(super) fn external_validator_config(args: &ValidateArgs) -> ExternalValidatorConfig {
    ExternalValidatorConfig {
        pluginval: (!args.no_pluginval).then(|| PluginvalConfig {
            strictness: args.pluginval_strictness.clone(),
            rtcheck: match args.pluginval_rtcheck {
                RtcheckArg::Disabled => PluginvalRtcheck::Disabled,
                RtcheckArg::Enabled => PluginvalRtcheck::Enabled,
                RtcheckArg::Relaxed => PluginvalRtcheck::Relaxed,
            },
            random_seed: "0x4e6f7661".to_string(),
            skip_gui_tests: args.skip_gui_tests,
        }),
        clap: ClapValidatorConfig {
            // Plugin-specific exclusions (preset containers, read-only outputs) are added
            // by the validation step from each plugin's metadata.
            test_exclusions: Vec::new(),
        },
        aax: AaxValidatorConfig {
            required_tests: [
                "info.productids",
                "info.support.audiosuite",
                "info.support.general",
                "info.support.s6_feature",
                "test.data_model",
                "test.describe_validation",
                "test.load_unload",
                "test.page_table.automation_list",
                "test.parameter_traversal.linear",
                "test.parameter_traversal.random",
                "test.parameter_traversal.random.fast",
                "test.parameters",
            ]
            .map(str::to_string)
            .to_vec(),
            skipped_tests: vec![
                SkippedValidatorTest {
                    id: "test.cycle_counts".to_string(),
                    reason: "targets DSP/HDX cycle-count validation, which is outside this native local build target".to_string(),
                },
                SkippedValidatorTest {
                    id: "test.page_table.load".to_string(),
                    reason: "requires page-table XML resources, which the build does not generate".to_string(),
                },
            ],
            timeout_secs: 15 * 60,
        },
    }
}
