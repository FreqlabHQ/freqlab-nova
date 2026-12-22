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
    /// Writes the bundle with a copy of `binary` as its executable, and returns where
    /// that copy is.
    pub(crate) fn write(&self, binary: &Path) -> Result<PathBuf> {
        let contents = self.path.join("Contents");
        let executable = contents.join("MacOS").join(self.executable);
        fs::create_dir_all(contents.join("MacOS"))?;
        fs::copy(binary, &executable)?;
        fs::write(contents.join("Info.plist"), self.info.to_document())?;
        fs::write(contents.join("PkgInfo"), self.pkg_info)?;
        Ok(executable)
    }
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
