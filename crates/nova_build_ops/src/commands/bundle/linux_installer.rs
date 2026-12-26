//! The Linux installer: `install.sh` beside the plugins, and the whole folder as
//! `<package>-<version>-linux-<arch>.tar.gz` next to it. Linux plugins aren't signed, and
//! there are no package-manager formats.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::{Extras, InstallerReport, Staged};
use crate::Result;
use crate::context::BuildContext;
use crate::paths::remove_inside;
use crate::process::run;
use crate::targets::PluginFormat;

pub(super) fn build(
    ctx: &BuildContext,
    dir: &Path,
    staged: &[Staged],
    extras: &Extras,
) -> Result<InstallerReport> {
    let script = dir.join("install.sh");
    fs::write(
        &script,
        install_script(
            &ctx.metadata.bundle_name,
            &ctx.metadata.version,
            staged,
            extras.presets.vst3.is_some(),
            extras.content.as_ref().map(|(_, folder)| folder.as_str()),
        ),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    }
    let parent = dir.parent().ok_or("the bundle folder has no parent")?;
    let folder = dir
        .file_name()
        .ok_or("the bundle folder has no name")?
        .to_string_lossy()
        .into_owned();
    let archive = parent.join(format!("{folder}-linux-{}.tar.gz", std::env::consts::ARCH));
    remove_inside(parent, &archive)?;
    run(Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(parent)
        .arg(&folder))?;
    Ok(InstallerReport::Linux {
        path: archive,
        script,
    })
}

/// A word for `sh`: single-quoted, so nothing in it is expanded.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Text for a `#` comment: one line whatever it holds.
fn comment_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The installer script: copies each plugin to the user's folders (`~/.clap`, `~/.vst3`),
/// or with `--system` to `/usr/lib/clap` and `/usr/lib/vst3`; `--uninstall` removes them.
/// The helper of a plugin that hosts plugins goes beside its CLAP and stays on uninstall,
/// since other plugins in the folder may run it. With `vst3_presets`, the files under
/// `presets/vst3` go to `~/.vst3/presets` (or `/usr/share/vst3/presets`) file by file, and
/// uninstalling removes those files only: presets the user saved beside them stay. A
/// CLAP's bundled resources go beside it. The shared content (`content`, its
/// `<vendor>/<name>` folder) goes to `$XDG_DATA_HOME` (`~/.local/share`), or `/usr/share`,
/// file by file like the presets, since the per-user folder is also the plugin's own data
/// folder.
fn install_script(
    name: &str,
    version: &str,
    staged: &[Staged],
    vst3_presets: bool,
    content: Option<&str>,
) -> String {
    let mut entries = String::new();
    for bundle in staged {
        let folder = match bundle.format {
            PluginFormat::Clap => "$clap_dir",
            PluginFormat::Vst3 => "$vst3_dir",
            PluginFormat::Au | PluginFormat::Aax => continue,
        };
        let file_name =
            |path: &Path| shell_quote(&path.file_name().unwrap_or_default().to_string_lossy());
        entries.push_str(&format!(
            "  each {} \"{folder}\"\n",
            file_name(&bundle.path)
        ));
        if let Some(helper) = &bundle.helper {
            entries.push_str(&format!("  helper {} \"{folder}\"\n", file_name(helper)));
        }
        if let Some(resources) = &bundle.resources {
            entries.push_str(&format!("  each {} \"{folder}\"\n", file_name(resources)));
        }
    }
    if vst3_presets {
        entries.push_str("  presets vst3 \"$vst3_presets_dir\"\n");
    }
    if let Some(folder) = content {
        entries.push_str(&format!(
            "  content \"$content_root\"/{}\n",
            shell_quote(folder)
        ));
    }
    format!(
        r#"#!/bin/sh
# Installs {name} {version} (CLAP, VST3) for this user, or for everyone with --system.
#   ./install.sh [--system] [--uninstall]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
scope=user
action=install
for argument in "$@"; do
  case "$argument" in
    --system) scope=system ;;
    --uninstall) action=uninstall ;;
    -h|--help) sed -n '2,3p' "$0"; exit 0 ;;
    *) echo "install.sh: unknown option $argument" >&2; exit 2 ;;
  esac
done
if [ "$scope" = system ]; then
  clap_dir=/usr/lib/clap
  vst3_dir=/usr/lib/vst3
  vst3_presets_dir=/usr/share/vst3/presets
  content_root=/usr/share
else
  clap_dir="${{HOME:?}}/.clap"
  vst3_dir="${{HOME:?}}/.vst3"
  vst3_presets_dir="${{HOME:?}}/.vst3/presets"
  content_root="${{XDG_DATA_HOME:-${{HOME:?}}/.local/share}}"
fi
each() {{
  target="$2/$1"
  rm -rf "$target"
  if [ "$action" = install ]; then
    mkdir -p "$2"
    cp -R "$here/plugins/$1" "$target"
    echo "installed $target"
  else
    echo "removed $target"
  fi
}}
helper() {{
  if [ "$action" = install ]; then
    cp "$here/plugins/$1" "$2/$1"
  fi
}}
presets() {{
  (cd "$here/presets/$1" && find . -type f) | while IFS= read -r file; do
    if [ "$action" = install ]; then
      mkdir -p "$(dirname "$2/$file")"
      cp "$here/presets/$1/$file" "$2/$file"
    else
      rm -f "$2/$file"
    fi
  done
  echo "${{action}}ed $1 presets in $2"
}}
content() {{
  (cd "$here/content" && find . -type f) | while IFS= read -r file; do
    if [ "$action" = install ]; then
      mkdir -p "$(dirname "$1/$file")"
      cp "$here/content/$file" "$1/$file"
    else
      rm -f "$1/$file"
    fi
  done
  echo "${{action}}ed shared content in $1"
}}
{entries}"#,
        name = comment_text(name),
        version = comment_text(version),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn staged(format: PluginFormat, path: &str) -> Staged {
        Staged {
            format,
            path: PathBuf::from(path),
            helper: None,
            resources: None,
        }
    }

    #[test]
    fn the_install_script_copies_each_format_to_its_folder() {
        let bundles = [
            staged(PluginFormat::Clap, "/b/plugins/Nova Gain.clap"),
            staged(PluginFormat::Vst3, "/b/plugins/Nova Gain.vst3"),
            staged(PluginFormat::Aax, "/b/plugins/Nova Gain.aaxplugin"),
        ];
        let script = install_script("Nova Gain", "1.2.0", &bundles, false, None);
        assert!(script.starts_with("#!/bin/sh\n# Installs Nova Gain 1.2.0"));
        assert!(script.contains("  each 'Nova Gain.clap' \"$clap_dir\"\n"));
        assert!(script.contains("  each 'Nova Gain.vst3' \"$vst3_dir\"\n"));
        assert!(!script.contains("aaxplugin"), "no AAX on Linux");
        assert!(script.contains("clap_dir=/usr/lib/clap"));
    }

    #[test]
    fn a_hosting_plugins_helper_is_installed_beside_its_clap() {
        let mut clap = staged(PluginFormat::Clap, "/b/plugins/Rack.clap");
        clap.helper = Some(PathBuf::from("/b/plugins/nova-plugin-scanner"));
        let script = install_script("Rack", "1.0.0", &[clap], false, None);
        assert!(script.contains("  helper 'nova-plugin-scanner' \"$clap_dir\"\n"));
    }

    #[test]
    fn manifest_text_cannot_add_lines_or_commands_to_the_script() {
        let bundles = [staged(
            PluginFormat::Clap,
            "/b/plugins/It's $(rm -rf ~).clap",
        )];
        let script = install_script("Gain\nrm -rf /", "1.0\n0", &bundles, false, None);
        assert!(script.contains("# Installs Gain rm -rf / 1.0 0 (CLAP, VST3)"));
        assert!(script.contains("each 'It'\\''s $(rm -rf ~).clap' \"$clap_dir\"\n"));
        assert_eq!(
            script.matches("rm -rf").count(),
            3,
            "the script's own, and the two quoted"
        );
    }

    #[test]
    fn resources_go_beside_the_clap_and_shared_content_file_by_file() {
        let mut clap = staged(PluginFormat::Clap, "/b/plugins/Nova Gain.clap");
        clap.resources = Some(PathBuf::from("/b/plugins/Nova Gain Resources"));
        let script = install_script(
            "Nova Gain",
            "1.2.0",
            &[clap],
            false,
            Some("Freqlab/Nova Gain"),
        );
        assert!(
            script.contains("  each 'Nova Gain Resources' \"$clap_dir\"\n"),
            "{script}"
        );
        assert!(
            script.contains("  content \"$content_root\"/'Freqlab/Nova Gain'\n"),
            "{script}"
        );
        assert!(script.contains("  content_root=/usr/share\n"));
        assert!(script.contains("  content_root=\"${XDG_DATA_HOME:-${HOME:?}/.local/share}\"\n"));
        let without = install_script("Nova Gain", "1.2.0", &[], false, None);
        assert!(!without.contains("  content \""));
    }

    #[test]
    fn exported_vst3_presets_are_copied_and_removed_file_by_file() {
        let bundles = [staged(PluginFormat::Vst3, "/b/plugins/Nova Gain.vst3")];
        let script = install_script("Nova Gain", "1.2.0", &bundles, true, None);
        assert!(
            script.contains("  presets vst3 \"$vst3_presets_dir\"\n"),
            "{script}"
        );
        assert!(script.contains("vst3_presets_dir=/usr/share/vst3/presets\n"));
        assert!(script.contains("vst3_presets_dir=\"${HOME:?}/.vst3/presets\"\n"));
        // Uninstalling removes each shipped file, never the folder the user saves into.
        assert!(script.contains("      rm -f \"$2/$file\"\n"));
        assert!(
            !install_script("Nova Gain", "1.2.0", &bundles, false, None).contains("presets vst3")
        );
    }
}
