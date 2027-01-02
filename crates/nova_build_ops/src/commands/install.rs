//! Installing built bundles where DAWs find them, and removing them again.

use std::fs;
use std::path::{Path, PathBuf};

use super::build::{artifact_helper, artifact_resources};
use crate::console::{print_detail, print_warning};
use crate::context::BuildContext;
use crate::paths::{copy_path, ensure_exists, remove_inside, replace_inside};
use crate::targets::{Platform, PluginFormat, PluginTarget};
use crate::{BuildProfile, InstallScope, OpsError, Result, UninstallScope};

mod au_shape;

/// Copies `target`'s `profile` build into its plug-in folder for `scope`, replacing an
/// installed bundle of the same name whole (a failed copy leaves the old one in place). A
/// single-file CLAP gets its bundled resources beside it, and the helper when the plugin
/// hosts plugins.
///
/// On Windows the default scope is the system's folders, the only ones some hosts scan.
/// Without the rights to write there, it installs to the user's folders instead and says
/// so. An AU install warns when the plugin's buses or parameters changed since the last
/// install but its version didn't.
///
/// # Errors
///
/// - `scope` has no folder for the format: a user install of AAX on macOS or Windows, or
///   a format that isn't supported on this platform.
/// - `HOME` (macOS, Linux), `LOCALAPPDATA` or `CommonProgramFiles` (Windows) isn't set
///   where the folder is under it.
/// - The bundle hasn't been built, or copying it fails.
pub fn install_plugin_target(
    ctx: &BuildContext,
    profile: BuildProfile,
    scope: InstallScope,
    target: PluginTarget,
) -> Result<()> {
    let format = target.format();
    let install = |install_dir: &Path| -> Result<()> {
        match target {
            PluginTarget::Clap => {
                let clap = ctx.clap_bundle(profile);
                install_artifact(&clap, install_dir)?;
                // A single-file CLAP (Windows, Linux) finds its plugin-hosting helper and
                // its resources beside it.
                if ctx.hosts_plugins() && clap.is_file() {
                    install_artifact(&artifact_helper(ctx, &clap)?, install_dir)?;
                }
                if clap.is_file() {
                    install_resources(&artifact_resources(&clap)?, install_dir)?;
                }
                Ok(())
            }
            PluginTarget::Vst3 => install_artifact(&ctx.vst3_bundle(profile), install_dir),
            PluginTarget::Aax => install_artifact(&ctx.aax_bundle(profile), install_dir),
            PluginTarget::Au => install_artifact(&ctx.au_bundle(profile), install_dir),
            PluginTarget::Lv2 => install_artifact(&ctx.lv2_bundle(profile), install_dir),
        }
    };
    let install_dir = destination(ctx, scope, format)?;
    match install(&install_dir) {
        Err(error)
            if falls_back_to_user(
                ctx.platform,
                scope,
                format,
                custom_dir(ctx, format).is_some(),
                &error,
            ) =>
        {
            let user_dir = install_dir_for(ctx, Place::User, format)?;
            print_warning(&user_fallback_warning(&install_dir, &user_dir));
            install(&user_dir)?;
        }
        result => {
            result?;
            if ctx.platform == Platform::Windows
                && scope == InstallScope::Default
                && custom_dir(ctx, format).is_none()
                && format != PluginFormat::Aax
            {
                let user_dir = install_dir_for(ctx, Place::User, format)?;
                if let Some(copy) = other_copy(&user_dir, &bundle_name(ctx, target)) {
                    print_warning(&format!(
                        "an earlier install is still in {}; hosts that scan both folders may \
                         load it instead. Remove it with `nova uninstall --scope=user`",
                        copy.display()
                    ));
                }
            }
        }
    }
    if target == PluginTarget::Au {
        refresh_au_registry();
        au_shape::note_install(ctx);
    }
    Ok(())
}

/// Whether an install that failed with `error` goes to the user's folder instead: a
/// Windows install to the system folder that the default scope chose, refused for want of
/// administrator rights. An explicit `--scope=system`, a custom folder, or AAX (Pro Tools
/// scans only the system folder) fails instead.
fn falls_back_to_user(
    platform: Platform,
    scope: InstallScope,
    format: PluginFormat,
    custom_folder: bool,
    error: &OpsError,
) -> bool {
    platform == Platform::Windows
        && scope == InstallScope::Default
        && !custom_folder
        && format != PluginFormat::Aax
        && place(platform, scope, format) == Place::System
        && is_permission_denied(error)
}

/// The bundle called `name` in `folder`, if there is one.
fn other_copy(folder: &Path, name: &str) -> Option<PathBuf> {
    let path = folder.join(name);
    fs::symlink_metadata(&path).is_ok().then_some(path)
}

/// Whether `error` is the system refusing a write, at any depth.
fn is_permission_denied(error: &OpsError) -> bool {
    match error {
        OpsError::Io(error) => error.kind() == std::io::ErrorKind::PermissionDenied,
        OpsError::Kind { source, .. } => is_permission_denied(source),
        _ => false,
    }
}

fn user_fallback_warning(system_dir: &Path, user_dir: &Path) -> String {
    format!(
        "no permission to write {}: installed to {} instead, which FL Studio and some \
         Cubase versions don't scan. Run `nova install` from a terminal opened as \
         administrator to install for every host, or pass --scope=user to choose the user \
         folder",
        system_dir.display(),
        user_dir.display()
    )
}

/// Restarts macOS's Audio Unit registry, which caches what each component is: a build
/// installed over another (a backend changed, say) otherwise fails to open in hosts until
/// the registry notices. Best effort: it restarts on demand, and hosts find the component
/// once it does.
fn refresh_au_registry() {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("killall")
        .args(["-9", "AudioComponentRegistrar"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// What [`uninstall_plugin_target`] found in the plug-in folders it looked in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Uninstalled {
    /// Bundles removed (or, for a dry run, that would be).
    pub removed: usize,
    /// Folders with no bundle of this plugin in them.
    pub missing: usize,
}

/// Removes `target`'s bundle from each plug-in folder `scope` covers (only the system's
/// for AAX on macOS and Windows), or with `dry_run` lists what would go.
///
/// # Errors
///
/// - `scope` has no folder for the format: a user uninstall of AAX on macOS or Windows, or
///   a format that isn't supported on this platform.
/// - `HOME` (macOS, Linux), `LOCALAPPDATA` or `CommonProgramFiles` (Windows) isn't set
///   where the folder is under it.
/// - Removing a bundle fails; those found before it are already removed.
pub fn uninstall_plugin_target(
    ctx: &BuildContext,
    scope: UninstallScope,
    target: PluginTarget,
    dry_run: bool,
) -> Result<Uninstalled> {
    let mut found = Uninstalled::default();
    for (folder, path) in installed_artifacts(ctx, scope, target)? {
        if uninstall_artifact(&folder, &path, dry_run)? {
            found.removed += 1;
        } else {
            found.missing += 1;
        }
        // A one-file CLAP's resources and plugin-hosting helper, beside it.
        if target == PluginTarget::Clap && ctx.platform != Platform::Macos {
            let resources = artifact_resources(&path)?;
            if resources.is_dir() {
                uninstall_artifact(&folder, &resources, dry_run)?;
            }
            let helper = artifact_helper(ctx, &path)?;
            if helper.is_file() {
                uninstall_artifact(&folder, &helper, dry_run)?;
            }
        }
    }
    Ok(found)
}

/// Removes the bundle at `path` from the plug-in folder `folder` (or says it would, for a
/// dry run); `false` when nothing is there.
fn uninstall_artifact(folder: &Path, path: &Path, dry_run: bool) -> Result<bool> {
    // Not `exists()`: a dangling symlink is still an installed entry to remove.
    if std::fs::symlink_metadata(path).is_err() {
        print_detail(&format!("Not found: {}", path.display()));
        return Ok(false);
    }
    if dry_run {
        print_detail(&format!("Would remove: {}", path.display()));
    } else {
        print_detail(&format!("Removing: {}", path.display()));
        remove_inside(folder, path)?;
    }
    Ok(true)
}

/// Checks that `scope` has a plug-in folder for `format` here, before anything is built.
///
/// # Errors
///
/// - `scope` has no folder for the format: a user install of AAX on macOS or Windows, or
///   a format that isn't supported on this platform.
/// - `HOME` (macOS, Linux), `LOCALAPPDATA` or `CommonProgramFiles` (Windows) isn't set
///   where the folder is under it.
pub fn check_install_dir(
    ctx: &BuildContext,
    scope: InstallScope,
    format: PluginFormat,
) -> Result<()> {
    destination(ctx, scope, format).map(|_| ())
}

/// One of the two places a format's plug-in folder can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    User,
    System,
}

/// Where `scope` puts `format` on `platform`. Left to the default, AAX goes system-wide
/// (the only place Pro Tools looks), as does everything on Windows: FL Studio scans CLAP
/// only in the system folder, and Steinberg calls the per-user VST3 folder one for
/// development. Elsewhere the default is the user's own folders.
fn place(platform: Platform, scope: InstallScope, format: PluginFormat) -> Place {
    match (scope, format) {
        (InstallScope::User, _) => Place::User,
        (InstallScope::System, _) | (InstallScope::Default, PluginFormat::Aax) => Place::System,
        (InstallScope::Default, _) if platform == Platform::Windows => Place::System,
        (InstallScope::Default, _) => Place::User,
    }
}

/// Where macOS hosts look for `format` system-wide.
pub(crate) fn macos_system_dir(format: PluginFormat) -> &'static str {
    match format {
        PluginFormat::Clap => "/Library/Audio/Plug-Ins/CLAP",
        PluginFormat::Vst3 => "/Library/Audio/Plug-Ins/VST3",
        PluginFormat::Au => "/Library/Audio/Plug-Ins/Components",
        PluginFormat::Aax => "/Library/Application Support/Avid/Audio/Plug-Ins",
        PluginFormat::Lv2 => "/Library/Audio/Plug-Ins/LV2",
    }
}

/// The folder `NOVA_<FORMAT>_DIR` names (`NOVA_VST3_DIR`; environment or `.env`), where
/// `nova install` puts the format when `--scope` is left to the default.
fn custom_dir(ctx: &BuildContext, format: PluginFormat) -> Option<PathBuf> {
    let key = match format {
        PluginFormat::Clap => "NOVA_CLAP_DIR",
        PluginFormat::Vst3 => "NOVA_VST3_DIR",
        PluginFormat::Au => "NOVA_AU_DIR",
        PluginFormat::Aax => "NOVA_AAX_DIR",
        PluginFormat::Lv2 => "NOVA_LV2_DIR",
    };
    ctx.settings.path(key, &ctx.root)
}

/// Where an install in `scope` puts `format`: the custom folder for the default scope when
/// one is set, else the plug-in folder of [`place`].
fn destination(ctx: &BuildContext, scope: InstallScope, format: PluginFormat) -> Result<PathBuf> {
    match custom_dir(ctx, format) {
        Some(dir) if scope == InstallScope::Default => Ok(dir),
        _ => install_dir_for(ctx, place(ctx.platform, scope, format), format),
    }
}

fn install_dir_for(ctx: &BuildContext, place: Place, format: PluginFormat) -> Result<PathBuf> {
    let dir = match (ctx.platform, place, format) {
        (Platform::Macos, Place::User, PluginFormat::Aax) => {
            return Err(
                "AAX plugins install to the system-wide Avid folder on macOS; use --scope=system"
                    .into(),
            );
        }
        // The user's own folders are the system's, under the home folder.
        (Platform::Macos, Place::User, format) => {
            home_dir()?.join(macos_system_dir(format).trim_start_matches('/'))
        }
        (Platform::Macos, Place::System, format) => PathBuf::from(macos_system_dir(format)),
        (Platform::Windows, Place::User, PluginFormat::Clap) => local_app_data()?
            .join("Programs")
            .join("Common")
            .join("CLAP"),
        (Platform::Windows, Place::User, PluginFormat::Vst3) => local_app_data()?
            .join("Programs")
            .join("Common")
            .join("VST3"),
        // The folders LV2 hosts search by default (lilv's): the user's roaming application
        // data, and the common files folder.
        (Platform::Windows, Place::User, PluginFormat::Lv2) => app_data()?.join("LV2"),
        (Platform::Windows, Place::System, PluginFormat::Lv2) => {
            common_program_files()?.join("LV2")
        }
        (Platform::Windows, Place::User, PluginFormat::Aax) => {
            return Err(
                "AAX plugins install to the system-wide Avid folder on Windows; use --scope=system"
                    .into(),
            );
        }
        (Platform::Windows, Place::System, PluginFormat::Clap) => {
            common_program_files()?.join("CLAP")
        }
        (Platform::Windows, Place::System, PluginFormat::Vst3) => {
            common_program_files()?.join("VST3")
        }
        (Platform::Windows, Place::System, PluginFormat::Aax) => common_program_files()?
            .join("Avid")
            .join("Audio")
            .join("Plug-Ins"),
        (Platform::Windows, _, PluginFormat::Au) => {
            return Err("AU is not supported on Windows".into());
        }
        (Platform::Linux, Place::User, PluginFormat::Clap) => home_dir()?.join(".clap"),
        (Platform::Linux, Place::User, PluginFormat::Vst3) => home_dir()?.join(".vst3"),
        (Platform::Linux, Place::User, PluginFormat::Lv2) => home_dir()?.join(".lv2"),
        (Platform::Linux, Place::System, PluginFormat::Lv2) => PathBuf::from("/usr/lib/lv2"),
        (Platform::Linux, _, PluginFormat::Aax) => {
            return Err("AAX is not supported on Linux".into());
        }
        (Platform::Linux, Place::System, PluginFormat::Clap) => PathBuf::from("/usr/lib/clap"),
        (Platform::Linux, Place::System, PluginFormat::Vst3) => PathBuf::from("/usr/lib/vst3"),
        (Platform::Linux, _, PluginFormat::Au) => {
            return Err("AU is not supported on Linux".into());
        }
    };
    Ok(dir)
}

/// Installs the bundled `resources` built beside a one-file plugin into `destination_dir`,
/// or removes an installed copy when the build has none.
fn install_resources(resources: &Path, destination_dir: &Path) -> Result<()> {
    if resources.is_dir() {
        return install_artifact(resources, destination_dir);
    }
    let name = resources
        .file_name()
        .ok_or_else(|| format!("{} has no file name", resources.display()))?;
    remove_inside(destination_dir, &destination_dir.join(name))
}

/// Puts `artifact` in `destination_dir` under its own name, replacing a bundle of that
/// name whole: nothing of the old one stays, and it is only removed once the new copy is
/// complete, so a failed copy leaves it installed and a host scanning the folder never
/// loads half a bundle.
fn install_artifact(artifact: &Path, destination_dir: &Path) -> Result<()> {
    ensure_exists(artifact, "install artifact")?;
    let name = artifact
        .file_name()
        .ok_or_else(|| format!("artifact has no file name: {}", artifact.display()))?;
    fs::create_dir_all(destination_dir)?;
    let destination = destination_dir.join(name);
    replace_inside(destination_dir, &destination, |staged| {
        copy_path(artifact, staged)
    })?;
    print_detail(&format!("Installed: {}", destination.display()));
    Ok(())
}

/// Where `target` may be installed in `scope`: each plug-in folder with the bundle's path
/// in it.
fn installed_artifacts(
    ctx: &BuildContext,
    scope: UninstallScope,
    target: PluginTarget,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let format = target.format();
    let bundle_name = bundle_name(ctx, target);
    let mut artifacts = Vec::new();
    // `all` also covers the custom folder an install without `--scope` used.
    if let Some(folder) = custom_dir(ctx, format).filter(|_| scope == UninstallScope::All) {
        let path = folder.join(&bundle_name);
        artifacts.push((folder, path));
    }
    for place in uninstall_places(ctx.platform, scope, format) {
        let folder = install_dir_for(ctx, *place, format)?;
        let path = folder.join(&bundle_name);
        artifacts.push((folder, path));
    }
    Ok(artifacts)
}

/// The installed bundle's name for `target`.
fn bundle_name(ctx: &BuildContext, target: PluginTarget) -> String {
    match target {
        PluginTarget::Clap => ctx.metadata.clap_bundle_name(),
        PluginTarget::Vst3 => ctx.metadata.vst3_bundle_name(),
        PluginTarget::Aax => ctx.metadata.aax_bundle_name(),
        PluginTarget::Au => ctx.metadata.au_bundle_name(),
        PluginTarget::Lv2 => ctx.metadata.lv2_bundle_name(),
    }
}

fn uninstall_places(
    platform: Platform,
    scope: UninstallScope,
    format: PluginFormat,
) -> &'static [Place] {
    match scope {
        // AAX has no user folder on macOS or Windows; asking for it would fail before the
        // system-wide bundle was removed.
        UninstallScope::All
            if matches!(
                (platform, format),
                (Platform::Macos | Platform::Windows, PluginFormat::Aax)
            ) =>
        {
            &[Place::System]
        }
        UninstallScope::All => &[Place::User, Place::System],
        UninstallScope::User => &[Place::User],
        UninstallScope::System => &[Place::System],
    }
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".into())
}

fn local_app_data() -> Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is not set".into())
}

fn app_data() -> Result<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "APPDATA is not set".into())
}

fn common_program_files() -> Result<PathBuf> {
    std::env::var_os("CommonProgramFiles")
        .map(PathBuf::from)
        .ok_or_else(|| "CommonProgramFiles is not set".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder with `plugins/` (a plug-in folder or build output) and, beside it,
    /// `victim/keep`: what a name like `../victim` would reach.
    fn folder_with_a_victim(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("nova-contained-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let plugins = base.join("plugins");
        let victim = base.join("victim");
        fs::create_dir_all(&plugins).unwrap();
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("keep"), "").unwrap();
        (base, plugins, victim)
    }

    #[test]
    fn a_custom_folder_takes_the_default_scope_and_uninstall_looks_there_too() {
        let root = std::env::temp_dir().join(format!("nova-custom-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(".env"), "NOVA_VST3_DIR=plugins/vst3\n").unwrap();
        let mut ctx = BuildContext::for_tests(&root, Platform::Macos);
        ctx.settings = crate::settings::Settings::load(&root).unwrap();
        let custom = root.join("plugins/vst3");
        let vst3 = PluginFormat::Vst3;
        assert_eq!(
            destination(&ctx, InstallScope::Default, vst3).unwrap(),
            custom
        );
        assert_eq!(
            destination(&ctx, InstallScope::System, vst3).unwrap(),
            Path::new("/Library/Audio/Plug-Ins/VST3")
        );
        assert_ne!(
            destination(&ctx, InstallScope::Default, PluginFormat::Clap).unwrap(),
            root.join("plugins/vst3")
        );
        let folders = |scope| {
            installed_artifacts(&ctx, scope, PluginTarget::Vst3)
                .unwrap()
                .into_iter()
                .map(|(folder, _)| folder)
                .collect::<Vec<_>>()
        };
        assert_eq!(folders(UninstallScope::All)[0], custom);
        assert_eq!(folders(UninstallScope::All).len(), 3);
        assert!(!folders(UninstallScope::System).contains(&custom));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_a_default_windows_install_refused_by_the_system_folder_falls_back_to_the_user_one() {
        let denied = OpsError::wrap(
            crate::ErrorKind::Build,
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        );
        let other: OpsError = std::io::Error::from(std::io::ErrorKind::NotFound).into();
        let falls_back = |platform, scope, format, custom, error: &OpsError| {
            falls_back_to_user(platform, scope, format, custom, error)
        };
        let (windows, default, vst3) =
            (Platform::Windows, InstallScope::Default, PluginFormat::Vst3);
        assert!(falls_back(windows, default, vst3, false, &denied));
        assert!(falls_back(
            windows,
            default,
            PluginFormat::Clap,
            false,
            &denied
        ));
        // Any other failure is the install's own.
        assert!(!falls_back(windows, default, vst3, false, &other));
        // Asked for the system folder, a custom folder, or AAX: the failure stands.
        assert!(!falls_back(
            windows,
            InstallScope::System,
            vst3,
            false,
            &denied
        ));
        assert!(!falls_back(windows, default, vst3, true, &denied));
        assert!(!falls_back(
            windows,
            default,
            PluginFormat::Aax,
            false,
            &denied
        ));
        // macOS and Linux default to the user's folders already.
        assert!(!falls_back(Platform::Macos, default, vst3, false, &denied));
        assert!(!falls_back(Platform::Linux, default, vst3, false, &denied));

        let warning = user_fallback_warning(
            Path::new(r"C:\Program Files\Common Files\VST3"),
            Path::new(r"C:\Users\me\AppData\Local\Programs\Common\VST3"),
        );
        assert!(warning.contains("administrator"), "{warning}");
        assert!(warning.contains("--scope=user"), "{warning}");
    }

    #[test]
    fn an_earlier_copy_in_the_other_folder_is_found() {
        let (base, plugins, _) = folder_with_a_victim("other-copy");
        assert_eq!(other_copy(&plugins, "Gain.vst3"), None);
        fs::create_dir_all(plugins.join("Gain.vst3")).unwrap();
        assert_eq!(
            other_copy(&plugins, "Gain.vst3"),
            Some(plugins.join("Gain.vst3"))
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn macos_user_folders_are_the_system_ones_under_the_home_folder() {
        let ctx = BuildContext::for_tests(Path::new("/project"), Platform::Macos);
        let dir = |place, format| install_dir_for(&ctx, place, format);
        let home = home_dir().unwrap();
        assert_eq!(
            dir(Place::User, PluginFormat::Au).unwrap(),
            home.join("Library/Audio/Plug-Ins/Components")
        );
        assert_eq!(
            dir(Place::User, PluginFormat::Clap).unwrap(),
            home.join("Library/Audio/Plug-Ins/CLAP")
        );
        assert_eq!(
            dir(Place::System, PluginFormat::Vst3).unwrap(),
            Path::new("/Library/Audio/Plug-Ins/VST3")
        );
        assert_eq!(
            dir(Place::System, PluginFormat::Aax).unwrap(),
            Path::new("/Library/Application Support/Avid/Audio/Plug-Ins")
        );
        // Pro Tools looks in the system-wide folder only.
        assert!(dir(Place::User, PluginFormat::Aax).is_err());
        assert_eq!(
            dir(Place::User, PluginFormat::Lv2).unwrap(),
            home.join("Library/Audio/Plug-Ins/LV2")
        );
    }

    #[test]
    fn lv2_goes_where_lv2_hosts_search() {
        let linux = BuildContext::for_tests(Path::new("/project"), Platform::Linux);
        assert_eq!(
            install_dir_for(&linux, Place::User, PluginFormat::Lv2).unwrap(),
            home_dir().unwrap().join(".lv2")
        );
        assert_eq!(
            install_dir_for(&linux, Place::System, PluginFormat::Lv2).unwrap(),
            Path::new("/usr/lib/lv2")
        );
        assert_eq!(
            bundle_name(&linux, PluginTarget::Lv2),
            "test-plugin.lv2",
            "the slug, not the name"
        );
    }

    #[test]
    fn uninstall_removes_the_bundle_and_nothing_outside_the_plug_in_folder() {
        let (base, plugins, victim) = folder_with_a_victim("uninstall");
        let bundle = plugins.join("Test Plugin.clap");
        fs::create_dir_all(bundle.join("Contents")).unwrap();

        assert!(uninstall_artifact(&plugins, &bundle, true).unwrap());
        assert!(bundle.exists(), "a dry run removes nothing");
        assert!(uninstall_artifact(&plugins, &bundle, false).unwrap());
        assert!(!bundle.exists());
        assert!(!uninstall_artifact(&plugins, &bundle, false).unwrap());

        for hostile in ["../victim", "../victim/keep", ".."] {
            let path = plugins.join(hostile);
            assert!(
                uninstall_artifact(&plugins, &path, false).is_err(),
                "{hostile}"
            );
        }
        assert!(victim.join("keep").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn install_replaces_only_the_bundle_of_the_same_name() {
        let (base, plugins, victim) = folder_with_a_victim("install");
        let built = base.join("built").join("Test Plugin.clap");
        fs::create_dir_all(&built).unwrap();
        fs::write(built.join("binary"), "new").unwrap();
        fs::create_dir_all(plugins.join("Test Plugin.clap")).unwrap();
        fs::write(plugins.join("Test Plugin.clap").join("stale"), "").unwrap();

        install_artifact(&built, &plugins).unwrap();
        assert!(plugins.join("Test Plugin.clap/binary").exists());
        assert!(!plugins.join("Test Plugin.clap/stale").exists());

        // An artifact path with no name of its own installs nothing.
        assert!(install_artifact(&base.join("built").join(".."), &plugins).is_err());
        assert!(victim.join("keep").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_install_that_fails_part_way_keeps_the_installed_bundle() {
        use std::os::unix::fs::PermissionsExt;
        let (base, plugins, _) = folder_with_a_victim("install-fails");
        let built = base.join("built").join("Test Plugin.clap");
        fs::create_dir_all(&built).unwrap();
        fs::write(built.join("a-readable"), "new").unwrap();
        let unreadable = built.join("b-unreadable");
        fs::write(&unreadable, "new").unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&unreadable).is_ok() {
            // Root reads anything, so this copy can't be made to fail.
            fs::remove_dir_all(base).unwrap();
            return;
        }
        let installed = plugins.join("Test Plugin.clap");
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("binary"), "old").unwrap();

        assert!(install_artifact(&built, &plugins).is_err());

        assert_eq!(fs::read_to_string(installed.join("binary")).unwrap(), "old");
        let left: Vec<_> = fs::read_dir(&plugins)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["Test Plugin.clap"], "no part-copied sibling stays");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn the_default_scope_is_the_user_folder_except_for_aax_and_on_windows() {
        let place = |platform, scope, format| place(platform, scope, format);
        for platform in [Platform::Macos, Platform::Linux] {
            assert_eq!(
                place(platform, InstallScope::Default, PluginFormat::Clap),
                Place::User
            );
            assert_eq!(
                place(platform, InstallScope::Default, PluginFormat::Aax),
                Place::System
            );
        }
        // FL Studio scans CLAP only in the system folder, and Cubase may skip the user's
        // VST3 folder.
        for format in [PluginFormat::Clap, PluginFormat::Vst3, PluginFormat::Aax] {
            assert_eq!(
                place(Platform::Windows, InstallScope::Default, format),
                Place::System
            );
        }
        // Explicit scopes stay as asked.
        assert_eq!(
            place(Platform::Windows, InstallScope::User, PluginFormat::Vst3),
            Place::User
        );
        assert_eq!(
            place(Platform::Macos, InstallScope::System, PluginFormat::Vst3),
            Place::System
        );
        assert_eq!(
            place(Platform::Macos, InstallScope::User, PluginFormat::Aax),
            Place::User
        );
        assert_eq!(
            uninstall_places(Platform::Macos, UninstallScope::All, PluginFormat::Aax),
            [Place::System]
        );
        assert_eq!(
            uninstall_places(Platform::Linux, UninstallScope::All, PluginFormat::Clap),
            [Place::User, Place::System]
        );
    }
}
