use super::*;

#[test]
fn clap_validator_command_uses_supported_exclusion_arguments() {
    let config = ClapValidatorConfig {
        test_exclusions: vec![ClapValidatorTestExclusion {
            filter: "^param-conversions$".to_string(),
            reason: "upstream validator defect".to_string(),
        }],
    };

    let command = clap_validator_command(
        Path::new("clap-validator"),
        Path::new("Example.clap"),
        &config,
    );
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

    assert_eq!(
        args,
        [
            "validate",
            "Example.clap",
            "--only-failed",
            "--exclude",
            "^param-conversions$",
        ]
    );
}
