//! The Linux installer: `install.sh` beside the plugins and apps, and the whole folder as
//! `<package>-<version>-linux-<arch>.tar.gz` next to it. Linux plugins aren't signed, and
//! there are no package-manager formats.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::{Extras, InstallerReport, Staged};
use crate::Result;
use crate::context::BuildContext;
use crate::paths::{file_name_problem, remove_inside};
use crate::process::run;
use crate::targets::PluginFormat;

pub(super) fn build(
    ctx: &BuildContext,
    dir: &Path,
    staged: &[Staged],
    extras: &Extras,
) -> Result<InstallerReport> {
    // install.sh replaces the apps' `<vendor>/<name>` folder whole, as root with --system.
    if !extras.apps.is_empty()
        && let Some(problem) = file_name_problem(&ctx.metadata.company_name)
    {
        return Err(format!(
            "the vendor {:?} names the apps' folder, so it {problem}",
            ctx.metadata.company_name
        )
        .into());
    }
    let script = dir.join("install.sh");
    fs::write(
        &script,
        install_script(
            &ctx.metadata.bundle_name,
            &ctx.metadata.version,
            &ctx.metadata.company_name,
            staged,
            extras,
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
/// The helper of a plugin that hosts plugins goes beside its CLAP, under a name of its own,
/// and goes on uninstall with it. With `vst3_presets`, the files under
/// `presets/vst3` go to `~/.vst3/presets` (or `/usr/share/vst3/presets`) file by file, and
/// uninstalling removes those files only: presets the user saved beside them stay. A
/// CLAP's bundled resources go beside it. The shared content (`content`, its
/// `<vendor>/<name>` folder) goes to `$XDG_DATA_HOME` (`~/.local/share`), or `/usr/share`,
/// file by file like the presets, since the per-user folder is also the plugin's own data
/// folder. The standalone apps, with what they have beside them, go to
/// `/opt/<vendor>/<name>` (or `~/.local/lib/<vendor>/<name>`), each with a desktop entry
/// that puts it in the applications menu.
fn install_script(
    name: &str,
    version: &str,
    company: &str,
    staged: &[Staged],
    extras: &Extras,
) -> String {
    let mut entries = String::new();
    for bundle in staged {
        let folder = match bundle.format {
            PluginFormat::Clap => "$clap_dir",
            PluginFormat::Vst3 => "$vst3_dir",
            // LV2 isn't staged for installers yet (`bundle_package`).
            PluginFormat::Au | PluginFormat::Aax | PluginFormat::Lv2 => continue,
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
    if !extras.apps.is_empty() {
        entries.push_str("  apps\n");
    }
    let last = |path: &Path| {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    for app in &extras.apps {
        entries.push_str(&format!(
            "  desktop_entry {} {} {} {}\n",
            shell_quote(&last(&app.path)),
            shell_quote(&app.plugin_id),
            shell_quote(&app.name),
            shell_quote(&app.icon.as_deref().map(last).unwrap_or_default()),
        ));
    }
    if extras.presets.vst3.is_some() {
        entries.push_str("  presets vst3 \"$vst3_presets_dir\"\n");
    }
    if let Some((_, folder)) = &extras.content {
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
  apps_dir=/opt/{apps_folder}
  applications_dir=/usr/share/applications
else
  clap_dir="${{HOME:?}}/.clap"
  vst3_dir="${{HOME:?}}/.vst3"
  vst3_presets_dir="${{HOME:?}}/.vst3/presets"
  content_root="${{XDG_DATA_HOME:-${{HOME:?}}/.local/share}}"
  apps_dir="${{HOME:?}}/.local/lib"/{apps_folder}
  applications_dir="${{XDG_DATA_HOME:-${{HOME:?}}/.local/share}}/applications"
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
  else
    rm -f "$2/$1"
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
apps() {{
  rm -rf "$apps_dir"
  if [ "$action" = install ]; then
    mkdir -p "$apps_dir"
    cp -R "$here/apps/." "$apps_dir"
    echo "installed the apps in $apps_dir"
  else
    echo "removed $apps_dir"
    # The vendor's folder too, once nothing else of the vendor's is in it.
    rmdir "$(dirname "$apps_dir")" 2>/dev/null || true
  fi
}}
desktop_entry() {{
  entry="$applications_dir/$2.desktop"
  if [ "$action" = install ]; then
    mkdir -p "$applications_dir"
    # Exec quotes the path: a backslash, quote, backquote or dollar sign in it gets a
    # backslash before it, and every backslash is then doubled once more.
    program=$(printf '%s' "$apps_dir/$1" | sed -e 's/\\/\\\\\\\\/g' -e 's/["`$]/\\\\&/g')
    printf '[Desktop Entry]\nType=Application\nName=%s\nExec="%s"\n' "$3" "$program" > "$entry"
    # The icon beside the program, its backslashes doubled.
    if [ -n "$4" ]; then
      printf 'Icon=%s\n' "$(printf '%s' "$apps_dir/$4" | sed -e 's/\\/\\\\/g')" >> "$entry"
    fi
    printf 'Categories=AudioVideo;Audio;\nTerminal=false\n' >> "$entry"
  else
    rm -f "$entry"
  fi
}}
{entries}"#,
        name = comment_text(name),
        version = comment_text(version),
        apps_folder = shell_quote(&format!("{company}/{name}")),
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
        let script = install_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &bundles,
            &Extras::default(),
        );
        assert!(script.starts_with("#!/bin/sh\n# Installs Nova Gain 1.2.0"));
        assert!(script.contains("  each 'Nova Gain.clap' \"$clap_dir\"\n"));
        assert!(script.contains("  each 'Nova Gain.vst3' \"$vst3_dir\"\n"));
        assert!(!script.contains("aaxplugin"), "no AAX on Linux");
        assert!(script.contains("clap_dir=/usr/lib/clap"));
    }

    #[test]
    fn a_hosting_plugins_helper_is_installed_beside_its_clap() {
        let mut clap = staged(PluginFormat::Clap, "/b/plugins/Rack.clap");
        clap.helper = Some(PathBuf::from("/b/plugins/Rack Plugin Scanner"));
        let script = install_script("Rack", "1.0.0", "Freqlab", &[clap], &Extras::default());
        assert!(script.contains("  helper 'Rack Plugin Scanner' \"$clap_dir\"\n"));
    }

    #[test]
    fn manifest_text_cannot_add_lines_or_commands_to_the_script() {
        let bundles = [staged(
            PluginFormat::Clap,
            "/b/plugins/It's $(rm -rf ~).clap",
        )];
        let script = install_script(
            "Gain\nrm -rf /",
            "1.0\n0",
            "Freqlab",
            &bundles,
            &Extras::default(),
        );
        assert!(script.contains("# Installs Gain rm -rf / 1.0 0 (CLAP, VST3)"));
        assert!(script.contains("each 'It'\\''s $(rm -rf ~).clap' \"$clap_dir\"\n"));
        assert_eq!(
            script.matches("rm -rf").count(),
            6,
            "the script's own two, the comment's, and three quoted: the file's and the apps folders'"
        );
        assert!(script.contains("  apps_dir=/opt/'Freqlab/Gain\nrm -rf /'\n"));
    }

    #[test]
    fn resources_go_beside_the_clap_and_shared_content_file_by_file() {
        let mut clap = staged(PluginFormat::Clap, "/b/plugins/Nova Gain.clap");
        clap.resources = Some(PathBuf::from("/b/plugins/Nova Gain Resources"));
        let extras = Extras {
            content: Some((PathBuf::from("/b/content"), "Freqlab/Nova Gain".into())),
            ..Extras::default()
        };
        let script = install_script("Nova Gain", "1.2.0", "Freqlab", &[clap], &extras);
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
        let without = install_script("Nova Gain", "1.2.0", "Freqlab", &[], &Extras::default());
        assert!(!without.contains("  content \""));
    }

    #[test]
    fn exported_vst3_presets_are_copied_and_removed_file_by_file() {
        let bundles = [staged(PluginFormat::Vst3, "/b/plugins/Nova Gain.vst3")];
        let presets = Extras {
            presets: super::super::Presets {
                vst3: Some(PathBuf::from("/b/presets/vst3")),
                au: None,
            },
            ..Extras::default()
        };
        let script = install_script("Nova Gain", "1.2.0", "Freqlab", &bundles, &presets);
        assert!(
            script.contains("  presets vst3 \"$vst3_presets_dir\"\n"),
            "{script}"
        );
        assert!(script.contains("vst3_presets_dir=/usr/share/vst3/presets\n"));
        assert!(script.contains("vst3_presets_dir=\"${HOME:?}/.vst3/presets\"\n"));
        // Uninstalling removes each shipped file, never the folder the user saves into.
        assert!(script.contains("      rm -f \"$2/$file\"\n"));
        assert!(
            !install_script(
                "Nova Gain",
                "1.2.0",
                "Freqlab",
                &bundles,
                &Extras::default()
            )
            .contains("presets vst3")
        );
    }

    fn app(name: &str) -> super::super::StagedApp {
        super::super::StagedApp {
            name: name.into(),
            plugin_id: "com.freqlab.gain".into(),
            path: PathBuf::from(format!("/b/apps/{name}")),
            helper: None,
            resources: None,
            audio_input: true,
            icon: None,
            entitlements: Vec::new(),
        }
    }

    #[test]
    fn each_app_goes_to_the_vendors_folder_with_a_menu_entry() {
        let extras = Extras {
            apps: vec![app("Nova Gain Standalone")],
            ..Extras::default()
        };
        let script = install_script("Nova Gain", "1.2.0", "Freqlab", &[], &extras);
        assert!(
            script.contains("  apps_dir=/opt/'Freqlab/Nova Gain'\n"),
            "{script}"
        );
        assert!(script.contains("  apps_dir=\"${HOME:?}/.local/lib\"/'Freqlab/Nova Gain'\n"));
        assert!(
            script.contains(
                "  apps\n  desktop_entry 'Nova Gain Standalone' 'com.freqlab.gain' 'Nova Gain Standalone' ''\n"
            ),
            "{script}"
        );
        let without = install_script("Nova Gain", "1.2.0", "Freqlab", &[], &Extras::default());
        assert!(!without.contains("  apps\n"));
    }

    /// Runs the script on a staged app into a temporary home, and back out.
    #[cfg(unix)]
    #[test]
    fn the_script_installs_an_app_with_a_desktop_entry_and_removes_both() {
        let root = std::env::temp_dir().join(format!("nova-linux-apps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bundle = root.join("bundle");
        let home = root.join("home with $pace");
        fs::create_dir_all(bundle.join("apps/Gain Standalone Resources")).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(bundle.join("apps/Gain Standalone"), "#!/bin/sh\n").unwrap();
        fs::write(bundle.join("apps/Gain Standalone Resources/ir.wav"), "ir").unwrap();
        fs::write(bundle.join("apps/Gain Standalone.png"), "png").unwrap();
        let mut app = app("Gain Standalone");
        app.icon = Some(bundle.join("apps/Gain Standalone.png"));
        let extras = Extras {
            apps: vec![app],
            ..Extras::default()
        };
        let script = bundle.join("install.sh");
        fs::write(
            &script,
            install_script("Gain", "1.0.0", "Freqlab", &[], &extras),
        )
        .unwrap();
        let run = |arguments: &[&str]| {
            let status = Command::new("sh")
                .arg(&script)
                .args(arguments)
                .env("HOME", &home)
                .env_remove("XDG_DATA_HOME")
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "install.sh {arguments:?}");
        };
        run(&[]);
        let installed = home.join(".local/lib/Freqlab/Gain");
        assert!(installed.join("Gain Standalone").is_file());
        assert!(installed.join("Gain Standalone Resources/ir.wav").is_file());
        let entry = home.join(".local/share/applications/com.freqlab.gain.desktop");
        let text = fs::read_to_string(&entry).unwrap();
        assert!(text.contains("Name=Gain Standalone\n"), "{text}");
        let exec = format!(
            "Exec=\"{}\"\n",
            installed
                .join("Gain Standalone")
                .display()
                .to_string()
                .replace('$', "\\\\$")
        );
        assert!(text.contains(&exec), "{exec} missing from\n{text}");
        let icon = format!("Icon={}\n", installed.join("Gain Standalone.png").display());
        assert!(text.contains(&icon), "{icon} missing from\n{text}");
        assert!(text.ends_with("Terminal=false\n"), "{text}");
        run(&["--uninstall"]);
        assert!(!installed.exists() && !entry.exists());
        assert!(
            !home.join(".local/lib/Freqlab").exists(),
            "the empty vendor folder"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
