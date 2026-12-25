//! VST3 `moduleinfo.json`: written into each bundle from its own factory, so hosts can
//! list the plugin without loading it.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde::Serialize;

use crate::Result;
use crate::console::print_warning;
use crate::context::BuildContext;
use crate::metadata::PluginMetadata;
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
        let compat = compatibility(&ctx.metadata);
        let compat_file = ctx.target_dir.join("nova-vst3-compat.json");
        if !compat.is_empty() {
            fs::write(&compat_file, serde_json::to_string(&compat)?)?;
            command.arg("-compat").arg(&compat_file);
        }
        let status = command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if !compat.is_empty() {
            // A leftover file in the build directory is harmless.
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
            print_warning(&format!(
                "no moduleinfo.json in {} ({error})",
                bundle.display()
            ));
            false
        }
    }
}

/// One entry of moduleinfo.json's Compatibility list: a plugin's class and the classes it
/// replaces.
#[derive(Debug, Serialize)]
pub(super) struct Compatibility<'a> {
    #[serde(rename = "New")]
    new: &'a str,
    #[serde(rename = "Old")]
    old: &'a [String],
}

/// The Compatibility list (the same entries the factory serves through
/// IPluginCompatibility); empty when no plugin replaces another.
pub(super) fn compatibility(metadata: &PluginMetadata) -> Vec<Compatibility<'_>> {
    metadata
        .plugins
        .iter()
        .filter(|plugin| !plugin.vst3_replaces.is_empty())
        .map(|plugin| Compatibility {
            new: &plugin.vst3_class_id,
            old: &plugin.vst3_replaces,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_compatibility_list_names_new_and_old_class_ids() {
        let mut metadata = crate::metadata::tests::metadata();
        assert!(super::compatibility(&metadata).is_empty());
        metadata.plugins[0].vst3_replaces = vec!["00000000111122223333444444444444".into()];
        assert_eq!(
            serde_json::to_string(&super::compatibility(&metadata)).unwrap(),
            r#"[{"New":"5C65BB456F84527B915AA51A30EA5854","Old":["00000000111122223333444444444444"]}]"#
        );
    }
}
