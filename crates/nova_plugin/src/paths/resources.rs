//! The files a plugin ships besides its code: plugin.toml `[resources]`.

use std::path::{Path, PathBuf};

/// Where this plugin's shipped files are: the generated `nova_generated::RESOURCES`.
///
/// - [`bundled`](Self::bundled): plugin.toml `[resources] bundled`, copied into every
///   format the plugin is built as: its bundle's `Contents/Resources/Bundled`, or the
///   `<Name> Resources` folder beside a plugin that is one file (the CLAP and the standalone
///   app on Windows and Linux).
/// - [`shared`](Self::shared): `[resources] shared`, which the installer places once for
///   every format: `/Library/Application Support/<vendor>/<name>` (macOS),
///   `%PROGRAMDATA%\<vendor>\<name>` (Windows), and on Linux `<vendor>/<name>` in
///   `$XDG_DATA_HOME` (`~/.local/share`, a per-user install) or a folder of
///   `$XDG_DATA_DIRS` (`/usr/local/share`, `/usr/share`).
///
/// A debug build also looks in the project's own folders, so DSP hot reload and tests find
/// the files, and shared content needs no install while developing. A release build never
/// does: it carries no path of the machine it was built on.
///
/// Every lookup reads the file system: call it from `Dsp::prepare_data`, `Dsp::run_task` or
/// a `MainThread`, never from `process`.
#[derive(Debug, Clone, Copy)]
pub struct Resources {
    vendor: &'static str,
    name: &'static str,
    dev_bundled: Option<&'static str>,
    dev_shared: Option<&'static str>,
}

impl Resources {
    /// Generated code's constructor: the vendor and the name the shared folder is under,
    /// and in debug builds the project's `bundled` and `shared` folders.
    #[doc(hidden)]
    pub const fn new(
        vendor: &'static str,
        name: &'static str,
        dev_bundled: Option<&'static str>,
        dev_shared: Option<&'static str>,
    ) -> Self {
        Self {
            vendor,
            name,
            dev_bundled,
            dev_shared,
        }
    }

    /// The folder the plugin's bundled files are in, when it exists: the one built into the
    /// plugin, else (debug builds) the project's.
    pub fn bundled_dir(&self) -> Option<PathBuf> {
        let built = super::plugin_binary().and_then(|binary| resource_folder(&binary));
        built
            .into_iter()
            .chain(self.dev_bundled.map(PathBuf::from))
            .find(|folder| folder.is_dir())
    }

    /// The bundled file or folder at `path`, relative to the bundled folder
    /// (`"ir/hall.wav"`), when it exists.
    pub fn bundled(&self, path: impl AsRef<Path>) -> Option<PathBuf> {
        let path = path.as_ref();
        let built = super::plugin_binary().and_then(|binary| resource_folder(&binary));
        built
            .into_iter()
            .chain(self.dev_bundled.map(PathBuf::from))
            .map(|folder| folder.join(path))
            .find(|file| file.exists())
    }

    /// The shared content folder, when it exists: the first of the places it is installed
    /// to that holds it, else (debug builds) the project's.
    pub fn shared_dir(&self) -> Option<PathBuf> {
        self.shared_folders().find(|folder| folder.is_dir())
    }

    /// The shared file or folder at `path`, relative to the shared folder
    /// (`"pianos/grand/C4.flac"`), when it exists.
    pub fn shared(&self, path: impl AsRef<Path>) -> Option<PathBuf> {
        let path = path.as_ref();
        self.shared_folders()
            .map(|folder| folder.join(path))
            .find(|file| file.exists())
    }

    /// Where the installer may have put the shared folder, in the order looked in.
    fn shared_folders(&self) -> impl Iterator<Item = PathBuf> + '_ {
        installed_roots()
            .into_iter()
            .map(|root| root.join(self.vendor).join(self.name))
            .chain(self.dev_shared.map(PathBuf::from))
    }
}

/// The bundled resources of the plugin whose binary is `binary`: `Contents/Resources/Bundled`
/// in the innermost bundle around it (`Bundled` at the top of an iOS bundle, which has no
/// `Contents`), else the folder beside a one-file plugin. The path only; it may not exist.
fn resource_folder(binary: &Path) -> Option<PathBuf> {
    const BUNDLES: [&str; 6] = ["clap", "vst3", "component", "aaxplugin", "app", "appex"];
    let bundle = binary.ancestors().skip(1).find(|folder| {
        folder
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                BUNDLES
                    .iter()
                    .any(|bundle| extension.eq_ignore_ascii_case(bundle))
            })
    });
    match bundle {
        Some(bundle) if binary.starts_with(bundle.join("Contents")) => {
            Some(bundle.join("Contents").join("Resources").join("Bundled"))
        }
        Some(bundle) => Some(bundle.join("Bundled")),
        None => nova_files::resources_beside(binary),
    }
}

/// The folders the installer puts shared content under, `<vendor>/<name>` in each.
fn installed_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from("/Library/Application Support")]
    }
    #[cfg(windows)]
    {
        let data = std::env::var_os("PROGRAMDATA")
            .filter(|folder| !folder.is_empty())
            .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
        vec![data]
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let user = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .or_else(|| dirs::home_dir().map(|home| home.join(".local/share")));
        let system = std::env::var_os("XDG_DATA_DIRS")
            .filter(|folders| !folders.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        user.into_iter()
            .chain(std::env::split_paths(&system).filter(|folder| folder.is_absolute()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_format_layout_has_its_resource_folder() {
        let cases = [
            (
                "/Library/Audio/Plug-Ins/CLAP/Gain.clap/Contents/MacOS/Gain",
                "/Library/Audio/Plug-Ins/CLAP/Gain.clap/Contents/Resources/Bundled",
            ),
            (
                "/Library/Audio/Plug-Ins/Components/Gain.component/Contents/MacOS/Gain",
                "/Library/Audio/Plug-Ins/Components/Gain.component/Contents/Resources/Bundled",
            ),
            // The VST3 binary on Windows has the bundle's extension: the folder around it
            // is the bundle.
            (
                "/vst3/Gain.vst3/Contents/x86_64-win/Gain.vst3",
                "/vst3/Gain.vst3/Contents/Resources/Bundled",
            ),
            (
                "/usr/lib/vst3/Gain.vst3/Contents/x86_64-linux/Gain.so",
                "/usr/lib/vst3/Gain.vst3/Contents/Resources/Bundled",
            ),
            // An AUv3 extension has its own, inside its container app.
            (
                "/Applications/Gain.app/Contents/PlugIns/Gain.appex/Contents/MacOS/Gain",
                "/Applications/Gain.app/Contents/PlugIns/Gain.appex/Contents/Resources/Bundled",
            ),
            (
                "/Gain.app/PlugIns/Gain.appex/Gain",
                "/Gain.app/PlugIns/Gain.appex/Bundled",
            ),
            // One-file plugins and programs.
            ("/usr/lib/clap/Gain.clap", "/usr/lib/clap/Gain Resources"),
            (
                "/apps/Gain Standalone.exe",
                "/apps/Gain Standalone Resources",
            ),
        ];
        for (binary, folder) in cases {
            assert_eq!(
                resource_folder(Path::new(binary)),
                Some(PathBuf::from(folder)),
                "{binary}"
            );
        }
    }

    #[test]
    fn a_debug_build_finds_the_projects_folders() {
        let root = std::env::temp_dir().join(format!("nova-resources-{}", std::process::id()));
        let bundled = root.join("resources");
        let shared = root.join("content");
        std::fs::create_dir_all(bundled.join("ir")).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(bundled.join("ir/hall.wav"), b"").unwrap();
        std::fs::write(shared.join("piano.flac"), b"").unwrap();
        let bundled_text: &'static str = Box::leak(bundled.display().to_string().into_boxed_str());
        let shared_text: &'static str = Box::leak(shared.display().to_string().into_boxed_str());
        let resources = Resources::new(
            "Nova Test Vendor",
            "Nova Test Plugin",
            Some(bundled_text),
            Some(shared_text),
        );

        assert_eq!(resources.bundled_dir(), Some(bundled.clone()));
        assert_eq!(
            resources.bundled("ir/hall.wav"),
            Some(bundled.join("ir/hall.wav"))
        );
        assert_eq!(resources.bundled("ir/missing.wav"), None);
        assert_eq!(resources.shared_dir(), Some(shared.clone()));
        assert_eq!(
            resources.shared("piano.flac"),
            Some(shared.join("piano.flac"))
        );

        let release = Resources::new("Nova Test Vendor", "Nova Test Plugin", None, None);
        assert_eq!(release.bundled("ir/hall.wav"), None);
        assert_eq!(release.shared_dir(), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn shared_content_is_looked_for_where_installers_put_it() {
        let roots = installed_roots();
        assert!(!roots.is_empty());
        assert!(roots.iter().all(|root| root.is_absolute()), "{roots:?}");
        #[cfg(target_os = "macos")]
        assert_eq!(roots, [PathBuf::from("/Library/Application Support")]);
    }
}
