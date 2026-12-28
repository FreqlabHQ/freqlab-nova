//! Where the files a plugin ships go when the plugin is one file: its resources and its
//! plugin-hosting helper.

use std::path::{Path, PathBuf};

/// Extensions taken off a file's name to name its resource folder; any other dot is part
/// of the name (`v1.2 Beta Standalone`).
const EXTENSIONS: [&str; 4] = ["clap", "exe", "so", "dll"];

/// The folder of files that ships beside a plugin or program that is one file, the CLAP and
/// the standalone app on Windows and Linux: `<name> Resources` in the same folder, `<name>`
/// being the file's name without a `.clap`, `.exe`, `.so` or `.dll` extension. A bundle
/// keeps its files inside, in `Contents/Resources`. `None` for a path with no file name.
pub fn resources_beside(file: &Path) -> Option<PathBuf> {
    Some(file.with_file_name(format!("{} Resources", stem(file)?)))
}

/// The plugin-hosting helper that ships beside a plugin or program that is one file:
/// `<name> Plugin Scanner` in the same folder, then `extension` (`.exe` on Windows, else
/// empty), `<name>` as for [`resources_beside`]. Named after the file, so plugins sharing a
/// plug-in folder each keep their own, of their own version. A bundle keeps its helper
/// inside, in `Contents/Helpers`. `None` for a path with no file name.
pub fn helper_beside(file: &Path, extension: &str) -> Option<PathBuf> {
    Some(file.with_file_name(format!("{} Plugin Scanner{extension}", stem(file)?)))
}

/// The file's name without a known extension ([`EXTENSIONS`]).
fn stem(file: &Path) -> Option<String> {
    let name = file.file_name()?.to_string_lossy();
    let stem = match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && EXTENSIONS
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known)) =>
        {
            stem
        }
        _ => &name,
    };
    Some(stem.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_named_after_the_file_without_its_extension() {
        for (file, folder) in [
            ("/usr/lib/clap/Gain.clap", "/usr/lib/clap/Gain Resources"),
            (
                "/apps/Gain Standalone.exe",
                "/apps/Gain Standalone Resources",
            ),
            ("/apps/Gain.EXE", "/apps/Gain Resources"),
            (
                "/bin/v1.2 Beta Standalone",
                "/bin/v1.2 Beta Standalone Resources",
            ),
            ("/clap/v1.2 Beta.clap", "/clap/v1.2 Beta Resources"),
            ("/clap/.clap", "/clap/.clap Resources"),
        ] {
            assert_eq!(
                resources_beside(Path::new(file)),
                Some(PathBuf::from(folder))
            );
        }
        assert_eq!(resources_beside(Path::new("/")), None);
    }

    #[test]
    fn the_helper_is_named_after_the_file_it_serves() {
        assert_eq!(
            helper_beside(Path::new("/clap/Rack.clap"), ".exe"),
            Some(PathBuf::from("/clap/Rack Plugin Scanner.exe"))
        );
        assert_eq!(
            helper_beside(Path::new("/apps/Rack Standalone"), ""),
            Some(PathBuf::from("/apps/Rack Standalone Plugin Scanner"))
        );
        assert_eq!(helper_beside(Path::new("/"), ""), None);
    }
}
