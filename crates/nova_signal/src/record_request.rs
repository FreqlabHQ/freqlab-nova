//! Where `nova record` asks a running debug build to record its signals for browser
//! replay ([`OfflineAnalysis`](crate::OfflineAnalysis) makes the frames). The CLI writes
//! the request and the plugin looks for it, so the path lives here, in the one crate both
//! use. A plain file in the user's data directory: no sockets, and nothing a release
//! build looks at.

use std::path::{Path, PathBuf};

/// `NOVA_RECORD_DIR` when set (tests); else
/// `~/Library/Application Support/Freqlab Nova/record` on macOS,
/// `%LOCALAPPDATA%\Freqlab Nova\record` on Windows, `$XDG_DATA_HOME/freqlab-nova/record`
/// (or `~/.local/share/...`) elsewhere.
pub fn record_request_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NOVA_RECORD_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/Freqlab Nova/record"))
    } else if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(local).join("Freqlab Nova").join("record"))
    } else {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })?;
        Some(data.join("freqlab-nova").join("record"))
    }
}

/// The request for one plugin: JSON `{"out": "<path>", "seconds": 10}`.
pub fn record_request_file(dir: &Path, plugin_id: &str) -> PathBuf {
    dir.join(format!("{plugin_id}.request.json"))
}
