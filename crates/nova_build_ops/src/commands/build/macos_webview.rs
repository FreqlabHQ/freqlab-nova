//! Whether a plugin library has the WebView editor, judged by what it links on macOS.

use std::path::Path;
use std::process::Command;

/// Whether the plugin library at `dylib` (cargo's dynamic library, built
/// alongside the static one the wrappers link) has the WebView editor: it links AppKit or
/// WebKit. Plugin libraries are linked with `-dead_strip_dylibs`, and nothing names a
/// WebKit symbol (the editor loads WebKit when it first opens), so an editor build lists
/// AppKit but no WebKit; one without nova_plugin's `editor` feature links neither.
/// Anything uncertain (no dylib, `otool` failing) counts as having it, which only costs
/// frameworks the linker then drops again.
pub(crate) fn macos_library_links_webview(dylib: &Path) -> bool {
    let Ok(output) = Command::new("otool").arg("-L").arg(dylib).output() else {
        return true;
    };
    !output.status.success() || loads_editor_frameworks(&String::from_utf8_lossy(&output.stdout))
}

/// Whether `otool -L` output lists AppKit or WebKit.
fn loads_editor_frameworks(otool: &str) -> bool {
    otool
        .lines()
        .skip(1)
        .any(|line| line.contains("/WebKit.framework/") || line.contains("/AppKit.framework/"))
}

/// Whether the binary at `path` loads WebKit when it loads (`otool -L` lists it). `false`
/// when `otool` can't say.
pub(crate) fn macos_binary_loads_webkit(path: &Path) -> bool {
    Command::new("otool")
        .arg("-L")
        .arg(path)
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && loads_webkit_at_launch(&String::from_utf8_lossy(&output.stdout))
        })
}

/// Whether `otool -L` output lists WebKit: loaded when the binary loads.
fn loads_webkit_at_launch(otool: &str) -> bool {
    otool
        .lines()
        .skip(1)
        .any(|line| line.contains("/WebKit.framework/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appkit_or_webkit_in_otool_output_means_an_editor() {
        let with = "/x/libp.dylib:\n\t/System/Library/Frameworks/WebKit.framework/Versions/A/WebKit (compatibility version 1.0.0)\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\n";
        let lazy = "/x/libp.dylib:\n\t/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit (compatibility version 45.0.0)\n";
        let without = "/x/libp.dylib:\n\t/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation (compatibility version 150.0.0)\n";
        assert!(loads_editor_frameworks(with));
        assert!(loads_editor_frameworks(lazy));
        assert!(!loads_editor_frameworks(without));
        assert!(loads_webkit_at_launch(with));
        assert!(!loads_webkit_at_launch(lazy));
        // The first line is the library's own path, whatever it is called.
        assert!(!loads_editor_frameworks("/WebKit.framework/libp.dylib:\n"));
        // No library: assume an editor (an unused framework costs nothing worse).
        assert!(macos_library_links_webview(Path::new(
            "/nonexistent/libnope.dylib"
        )));
    }
}
