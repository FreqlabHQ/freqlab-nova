//! The layout every macOS bundle Nova writes shares: the executable in `Contents/MacOS`,
//! `Contents/Info.plist` and `Contents/PkgInfo`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::commands::plist::Dict;
use crate::context::BuildContext;
use crate::process::run;

pub(crate) struct MacBundle<'a> {
    pub(crate) path: &'a Path,
    /// The executable's file name, which `info` names as `CFBundleExecutable`.
    pub(crate) executable: &'a str,
    pub(crate) info: Dict,
    /// The package type and creator code, eight characters (`BNDL????`).
    pub(crate) pkg_info: &'a str,
}

impl MacBundle<'_> {
    /// Writes the bundle with a copy of `binary` as its executable, and plugin.toml's
    /// `macos_info_plist` merged into its `Info.plist`, and returns where that copy is.
    pub(crate) fn write(&self, ctx: &BuildContext, binary: &Path) -> Result<PathBuf> {
        let contents = self.path.join("Contents");
        let executable = contents.join("MacOS").join(self.executable);
        fs::create_dir_all(contents.join("MacOS"))?;
        fs::copy(binary, &executable)?;
        fs::write(contents.join("Info.plist"), self.info.to_document())?;
        fs::write(contents.join("PkgInfo"), self.pkg_info)?;
        merge_info_plist(ctx, self.path)?;
        Ok(executable)
    }
}

/// The keys Nova writes from plugin.toml and Cargo.toml, which `macos_info_plist` can't
/// replace, with where each comes from.
const OWN_KEYS: [(&str, &str); 6] = [
    ("CFBundleIdentifier", "[plugin] id"),
    ("CFBundleExecutable", "[plugin] name"),
    ("CFBundlePackageType", "the format"),
    ("CFBundleShortVersionString", "the Cargo.toml version"),
    ("LSMinimumSystemVersion", "[build] macos_minimum"),
    ("AudioComponents", "[plugin] and [ids]"),
];

/// plugin.toml `[build] macos_info_plist`: adds its top-level keys to `bundle`'s
/// `Info.plist`, or replaces the ones there (`CFBundleVersion` for a build number, usage
/// descriptions for permissions). Before signing.
///
/// # Errors
///
/// Either file isn't a property list dictionary, or the plugin's sets a key Nova writes.
pub(crate) fn merge_info_plist(ctx: &BuildContext, bundle: &Path) -> Result<()> {
    let Some(file) = &ctx.metadata.macos.info_plist else {
        return Ok(());
    };
    let source = ctx
        .manifest_path
        .parent()
        .ok_or("plugin.toml has no folder")?
        .join(file);
    let additions = read_dictionary(&source)?;
    if let Some((key, from)) = OWN_KEYS.iter().find(|(key, _)| additions.contains_key(key)) {
        return Err(crate::error::manifest(format!(
            "[build] macos_info_plist {} sets {key}, which Nova writes from {from}",
            source.display()
        )));
    }
    let path = bundle.join("Contents/Info.plist");
    let mut info = read_dictionary(&path)?;
    for (key, value) in additions {
        info.insert(key, value);
    }
    plist::Value::Dictionary(info)
        .to_file_xml(&path)
        .map_err(|error| format!("{}: {error}", path.display()).into())
}

fn read_dictionary(path: &Path) -> Result<plist::Dictionary> {
    plist::Value::from_file(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .into_dictionary()
        .ok_or_else(|| format!("{} isn't a property list dictionary", path.display()).into())
}

/// The executable of the macOS bundle at `bundle`, as its `Info.plist` names it
/// (`CFBundleExecutable`).
///
/// # Errors
///
/// The `Info.plist` is missing or names no executable, or the named file isn't there.
pub(crate) fn bundle_executable(bundle: &Path) -> Result<PathBuf> {
    let plist = bundle.join("Contents/Info.plist");
    let output = Command::new("plutil")
        .args(["-extract", "CFBundleExecutable", "raw", "-o", "-"])
        .arg(&plist)
        .output()?;
    let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || name.is_empty() {
        return Err(format!("{} names no CFBundleExecutable", plist.display()).into());
    }
    let executable = bundle.join("Contents/MacOS").join(name);
    if !executable.is_file() {
        return Err(format!("{} is missing", executable.display()).into());
    }
    Ok(executable)
}

/// Gives a plugin library an install name relative to whatever loads it, so the bundle
/// loads from any folder it is installed in.
pub(crate) fn set_loader_relative_id(ctx: &BuildContext, library: &Path) -> Result<()> {
    let name = library.file_name().ok_or("the library has no file name")?;
    let mut id = std::ffi::OsString::from("@loader_path/");
    id.push(name);
    run(Command::new("install_name_tool")
        .arg("-id")
        .arg(id)
        .arg(library)
        .current_dir(&ctx.root))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::plist::Dict;
    use crate::targets::Platform;

    #[test]
    fn the_plugins_plist_adds_and_replaces_keys_but_not_novas_own() {
        let root = std::env::temp_dir().join(format!("nova-merge-plist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bundle = root.join("Gain.app");
        fs::create_dir_all(bundle.join("Contents")).unwrap();
        let info = Dict::new()
            .string("CFBundleIdentifier", "com.example.gain.standalone")
            .string("CFBundleVersion", "1.0.0")
            .string("NSMicrophoneUsageDescription", "Nova's text");
        fs::write(bundle.join("Contents/Info.plist"), info.to_document()).unwrap();
        let mut ctx = BuildContext::for_tests(&root, Platform::Macos);
        // Without one, nothing changes.
        merge_info_plist(&ctx, &bundle).unwrap();

        ctx.metadata.macos.info_plist = Some("Extra.plist".into());
        let extra = Dict::new()
            .string("CFBundleVersion", "42")
            .string("NSMicrophoneUsageDescription", "Gain hears your guitar.")
            .string("NSCameraUsageDescription", "Gain watches.")
            .strings("CFBundleURLSchemes", ["gain"]);
        fs::write(root.join("Extra.plist"), extra.to_document()).unwrap();
        merge_info_plist(&ctx, &bundle).unwrap();
        let merged = read_dictionary(&bundle.join("Contents/Info.plist")).unwrap();
        let text = |key: &str| merged.get(key).and_then(plist::Value::as_string);
        assert_eq!(
            text("CFBundleIdentifier"),
            Some("com.example.gain.standalone")
        );
        assert_eq!(text("CFBundleVersion"), Some("42"));
        assert_eq!(
            text("NSMicrophoneUsageDescription"),
            Some("Gain hears your guitar.")
        );
        assert_eq!(text("NSCameraUsageDescription"), Some("Gain watches."));
        assert!(
            merged
                .get("CFBundleURLSchemes")
                .and_then(plist::Value::as_array)
                .is_some()
        );

        let own = extra.string("CFBundleIdentifier", "com.example.other");
        fs::write(root.join("Extra.plist"), own.to_document()).unwrap();
        let error = merge_info_plist(&ctx, &bundle).unwrap_err();
        assert!(error.to_string().contains("[plugin] id"), "{error}");
        assert_eq!(error.kinds(), [crate::ErrorKind::Manifest]);
        fs::write(root.join("Extra.plist"), "not a plist").unwrap();
        assert!(merge_info_plist(&ctx, &bundle).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
