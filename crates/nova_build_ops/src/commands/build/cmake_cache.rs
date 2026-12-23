//! The CMake configure cache for wrapper builds: a stamp of the configure inputs so an
//! unchanged configuration is not rerun, and removal of caches from another source tree.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::console::print_detail;
use crate::paths::remove_inside;

fn cmake_configure_stamp_path(build_dir: &Path) -> PathBuf {
    build_dir.join(".nova-configure-args")
}

fn cmake_configure_stamp(args: &[OsString], wrapper_dir: &Path) -> Result<String> {
    let mut lines = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for relative_path in [
        "CMakeLists.txt",
        "clap-wrapper/cmake/make_clapfirst.cmake",
        "clap-wrapper/cmake/wrap_auv2.cmake",
    ] {
        let path = wrapper_dir.join(relative_path);
        let modified = fs::metadata(&path)?
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| format!("{}: {error}", path.display()))?
            .as_nanos();
        lines.push(format!("cmake-input:{relative_path}:{modified}"));
    }
    Ok(lines.join("\n"))
}

/// CMake refuses to reuse a build directory configured from another source
/// directory (after the checkout moved, for one). Removes such a directory, which must be
/// inside `root`, so the configure below starts clean.
pub(super) fn remove_stale_cmake_cache(
    root: &Path,
    build_dir: &Path,
    wrapper_dir: &Path,
) -> Result<()> {
    let Ok(cache) = fs::read_to_string(build_dir.join("CMakeCache.txt")) else {
        return Ok(());
    };
    let Some(recorded) = cache
        .lines()
        .find_map(|line| line.strip_prefix("CMAKE_HOME_DIRECTORY:INTERNAL="))
    else {
        return Ok(());
    };
    let same = match (fs::canonicalize(recorded), fs::canonicalize(wrapper_dir)) {
        (Ok(recorded), Ok(current)) => recorded == current,
        _ => Path::new(recorded) == wrapper_dir,
    };
    if !same {
        print_detail(&format!(
            "CMake cache in {} was configured from {recorded}; removing it to reconfigure",
            build_dir.display()
        ));
        remove_inside(root, build_dir)?;
    }
    Ok(())
}

pub(super) fn cmake_configure_is_current(
    build_dir: &Path,
    args: &[OsString],
    wrapper_dir: &Path,
) -> Result<bool> {
    let cache = build_dir.join("CMakeCache.txt");
    let stamp_path = cmake_configure_stamp_path(build_dir);
    if !cache.exists() || !stamp_path.exists() {
        return Ok(false);
    }

    // Running CMake configure on every build rewrites generated wrapper entry files, which
    // then forces Xcode/MSBuild to relink even when the selected CMake target is unchanged.
    // The stamp tracks the configure arguments plus the wrapper CMake files that define
    // the generated target graph.
    Ok(fs::read_to_string(stamp_path)? == cmake_configure_stamp(args, wrapper_dir)?)
}

pub(super) fn write_cmake_configure_stamp(
    build_dir: &Path,
    args: &[OsString],
    wrapper_dir: &Path,
) -> Result<()> {
    fs::write(
        cmake_configure_stamp_path(build_dir),
        cmake_configure_stamp(args, wrapper_dir)?,
    )?;
    Ok(())
}
