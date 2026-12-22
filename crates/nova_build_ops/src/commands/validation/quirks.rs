//! Quirks of the external validators: what one of them gets wrong and what Nova does
//! about it. Each entry names the tool and version, why, a source, what would remove it,
//! and its test.

/// **Avid AAX Validator 2024.6 on Windows quotes DTT's arguments for a POSIX shell.**
/// `Main.valconfig` passes `bundle_path` and `uniq_id` to the DTT process in single
/// quotes. `cmd.exe` hands those quotes on as part of the argument, so DTT never sees a
/// `bundle_path`, and its helper scripts fall back to the SDK's sample plug-ins
/// (`Trim.aaxplugin`): the validator then tests nothing of the plugin it was given.
///
/// The two arguments are rewritten with the escaped double quotes the same file's other
/// Windows process definitions use. Only the copy extracted under `target/` is touched,
/// never the developer's archive.
///
/// Source: `DigiShell/AAXValidatorResources/Main.valconfig` in Avid's AAX Validator
/// 2024.6 package for Windows (a developer-account download; it has no public URL).
/// Remove once the oldest validator Nova supports ships the file with double quotes: the
/// rewrite then changes nothing. Test:
/// `tests::dtt_arguments_are_requoted_and_nothing_else_is_touched`.
pub(super) fn dtt_arguments_in_double_quotes(config: &str) -> String {
    [
        "bundle_path=$AAXVAL_PARAM_AAXPLUGIN$",
        "uniq_id=$AAXVAL_PARAM_UNIQ_ID$",
    ]
    .iter()
    .fold(config.to_owned(), |config, argument| {
        config.replace(
            &format!(r#"elem: "\'{argument}\'""#),
            &format!(r#"elem: "\"{argument}\"""#),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dtt_arguments_are_requoted_and_nothing_else_is_touched() {
        let shipped = concat!(
            "process: {\n",
            "  elem: \"run_test.bat\"\n",
            "  elem: \"\\'bundle_path=$AAXVAL_PARAM_AAXPLUGIN$\\'\"\n",
            "  elem: \"\\'uniq_id=$AAXVAL_PARAM_UNIQ_ID$\\'\"\n",
            "  elem: \"\\'other=$AAXVAL_PARAM_OTHER$\\'\"\n",
            "}\n",
        );
        let fixed = concat!(
            "process: {\n",
            "  elem: \"run_test.bat\"\n",
            "  elem: \"\\\"bundle_path=$AAXVAL_PARAM_AAXPLUGIN$\\\"\"\n",
            "  elem: \"\\\"uniq_id=$AAXVAL_PARAM_UNIQ_ID$\\\"\"\n",
            "  elem: \"\\'other=$AAXVAL_PARAM_OTHER$\\'\"\n",
            "}\n",
        );
        assert_eq!(dtt_arguments_in_double_quotes(shipped), fixed);
        // A file that already has them is left as it is.
        assert_eq!(dtt_arguments_in_double_quotes(fixed), fixed);
    }
}
