//! VST3 `moduleinfo.json`: written into each bundle from its own factory, so hosts can
//! list the plugin without loading it.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::Result;
use crate::context::BuildContext;
use crate::targets::Platform;

/// Writes `Contents/Resources/moduleinfo.json` into a VST3 bundle with the SDK's
/// moduleinfotool. Without it hosts load every bundle to scan, and some rescan each launch.
/// Plugins with `vst3_replaces` get its Compatibility section. Skipped on Windows, where
/// loading the bundle in the tool has hung CI. A failure warns: the file is optional for
/// hosts, and `nova validate` checks it when it's there.
pub(super) fn write_vst3_moduleinfo(ctx: &BuildContext, bundle: &Path) -> bool {
    if ctx.platform == Platform::Windows {
        return false;
    }
    let result = (|| -> Result<()> {
        let tool = crate::commands::validation::tools::ensure_vst3_moduleinfotool(ctx)?;
        let resources = bundle.join("Contents").join("Resources");
        fs::create_dir_all(&resources)?;
        let output = resources.join("moduleinfo.json");
        let mut command = Command::new(&tool);
        command
            .arg("-create")
            .arg("-version")
            .arg(&ctx.metadata.version)
            .arg("-path")
            .arg(bundle)
            .arg("-output")
            .arg(&output);
        let compat = vst3_compatibility(ctx.metadata.plugins.iter().map(|plugin| {
            (
                plugin.vst3_component_id.as_str(),
                plugin.vst3_replaces.as_slice(),
            )
        }));
        let compat_file = ctx.target_dir.join("nova-vst3-compat.json");
        if let Some(compat) = &compat {
            fs::write(&compat_file, compat)?;
            command.arg("-compat").arg(&compat_file);
        }
        let status = command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if compat.is_some() {
            let _ = fs::remove_file(&compat_file);
        }
        let written = fs::metadata(&output).map(|meta| meta.len()).unwrap_or(0);
        if !status.success() || written == 0 {
            // Never leave an empty file: hosts would read it as a broken bundle.
            let _ = fs::remove_file(&output);
            return Err(format!("moduleinfotool exited with {status}").into());
        }
        Ok(())
    })();
    match result {
        Ok(()) => true,
        Err(error) => {
            eprintln!(
                "  warning: no moduleinfo.json in {} ({error})",
                bundle.display()
            );
            false
        }
    }
}

/// The VST3 Compatibility list for moduleinfo.json (the same entries the factory serves
/// through IPluginCompatibility), or `None` when no plugin replaces another.
fn vst3_compatibility<'a>(
    plugins: impl Iterator<Item = (&'a str, &'a [String])>,
) -> Option<String> {
    let entries: Vec<String> = plugins
        .filter(|(_, replaces)| !replaces.is_empty())
        .map(|(component_id, replaces)| {
            let new = component_id.replace('-', "").to_ascii_uppercase();
            let old: Vec<String> = replaces
                .iter()
                .map(|id| format!("\"{}\"", id.replace('-', "").to_ascii_uppercase()))
                .collect();
            format!("{{ \"New\": \"{new}\", \"Old\": [ {} ] }}", old.join(", "))
        })
        .collect();
    (!entries.is_empty()).then(|| format!("[ {} ]", entries.join(", ")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_compatibility_list_names_new_and_old_class_ids() {
        let replaces = vec!["00000000-1111-2222-3333-444444444444".to_string()];
        let none: Vec<String> = Vec::new();
        assert_eq!(
            super::vst3_compatibility(
                [
                    ("a0297b03-8a5d-4e8f-b5fa-75b21148386f", replaces.as_slice()),
                    ("5c65bb45-6f84-527b-915a-a51a30ea5854", none.as_slice()),
                ]
                .into_iter()
            ),
            Some(
                r#"[ { "New": "A0297B038A5D4E8FB5FA75B21148386F", "Old": [ "00000000111122223333444444444444" ] } ]"#
                    .to_string()
            )
        );
        assert_eq!(
            super::vst3_compatibility([("x", none.as_slice())].into_iter()),
            None
        );
    }
}
