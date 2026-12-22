//! Where the WebView keeps its data: one folder per plugin ID under the plugin's local data
//! folder (or a private one in the temporary folder), split per host process and DPI
//! awareness on Windows.

use std::path::{Path, PathBuf};

use nova_plugin_api::{PluginError, PluginResult};

pub(super) fn webview_data_dir(plugin_id: &str) -> PluginResult<PathBuf> {
    let plugin_dir = sanitize_plugin_data_dir(plugin_id);
    // One folder per plugin ID: two plugins never share cookies, cache or storage.
    let data_dir = match plugin_local_data_dir(plugin_id) {
        Some(dir) => dir.join("webview").join(plugin_dir),
        None => fallback_data_root()?
            .join(plugin_dir)
            .join("webview")
            .join("data"),
    };

    // WebView2 runs one browser process per data folder, owned by one host process, so two
    // hosts using this plugin at once (REAPER and Live) need separate folders: one per host
    // executable. Two copies of one host share it; the vendored wry falls back to a
    // PID-suffixed sibling when the folder is held by another process.
    #[cfg(windows)]
    let data_dir = data_dir.join(host_process_folder(std::env::current_exe().ok().as_deref()));

    // Hosts with different DPI awareness cannot join one browser process
    // (ERROR_INVALID_STATE). Partition by the creating thread's awareness, not PID: editor
    // reopenings and compatible hosts can reuse persistent storage without unbounded caches.
    // WebView2 switches the thread to the process's awareness while it creates a
    // WebView; the vendored wry puts the host's awareness back after each step
    // (`ThreadDpiAwareness`), so the next editor on this thread lands in the same folder.
    #[cfg(windows)]
    let data_dir = data_dir.join(webview_dpi_directory()?);

    Ok(data_dir)
}

/// Where WebView data goes when the plugin has no local data folder (an ID with fewer than
/// three parts, or a user with no home directory): the temporary folder. macOS and Windows
/// give each user a temporary folder of their own; elsewhere it is shared (`/tmp`), where
/// another user could prepare the path a profile is about to be opened from, so the data
/// goes in a folder inside it that only this user can enter.
fn fallback_data_root() -> PluginResult<PathBuf> {
    let temp = std::env::temp_dir();
    #[cfg(all(unix, not(target_os = "macos")))]
    let temp = private_folder_in(&temp)?;
    Ok(temp)
}

/// `shared/nova-webview-<uid>`, made for the owner alone, or an error when something else
/// is already there: a link, a folder owned by another user, or one others can enter.
#[cfg(unix)]
#[cfg_attr(
    target_os = "macos",
    allow(
        dead_code,
        reason = "macOS has a temporary folder per user; only the tests call this there"
    )
)]
pub(super) fn private_folder_in(shared: &Path) -> PluginResult<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    // SAFETY: `geteuid` takes no arguments, touches no memory and cannot fail.
    let user = unsafe { libc::geteuid() };
    let folder = shared.join(format!("nova-webview-{user}"));
    let refused = |why: &str| {
        PluginError::Message(
            format!(
                "the WebView data folder {} can't be used: {why}",
                folder.display()
            )
            .into(),
        )
    };
    match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(refused(&error.to_string())),
    }
    // Not following a link: whoever made one chose where it points.
    let metadata =
        std::fs::symlink_metadata(&folder).map_err(|error| refused(&error.to_string()))?;
    if !metadata.is_dir() {
        return Err(refused("it is not a folder"));
    }
    if metadata.uid() != user {
        return Err(refused("another user owns it"));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(refused("other users can open it"));
    }
    Ok(folder)
}

/// The data folder's per-host part: the host executable's name, made path-safe.
#[cfg_attr(
    not(windows),
    allow(
        dead_code,
        reason = "only WebView2 needs a folder per host; elsewhere only the tests call this"
    )
)]
pub(super) fn host_process_folder(executable: Option<&Path>) -> String {
    let stem = executable
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stem.is_empty() {
        "host".to_string()
    } else {
        sanitize_plugin_data_dir(&stem)
    }
}

#[cfg(windows)]
fn webview_dpi_directory() -> PluginResult<&'static str> {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE,
        GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext,
    };

    // SAFETY: both functions take and return plain handle values, read only the calling
    // thread's DPI context and are defined for every context value.
    let awareness = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
    match awareness {
        DPI_AWARENESS_UNAWARE => Ok("dpi-unaware"),
        DPI_AWARENESS_SYSTEM_AWARE => Ok("dpi-system-aware"),
        DPI_AWARENESS_PER_MONITOR_AWARE => Ok("dpi-per-monitor-aware"),
        _ => Err(PluginError::Message(
            "failed to query WebView DPI awareness".into(),
        )),
    }
}

/// The plugin's local (non-roaming) data folder, derived from its reverse-DNS ID
/// (`com.vendor.my-plugin`): `~/Library/Application Support/com.vendor.my-plugin` on macOS,
/// `%LOCALAPPDATA%\vendor\my-plugin\data` on Windows. These are the folders the `directories`
/// crate's `ProjectDirs::data_local_dir` gave, kept so existing WebView storage stays put.
pub(super) fn plugin_local_data_dir(plugin_id: &str) -> Option<PathBuf> {
    let (qualifier, organization, application) = plugin_id_parts(plugin_id)?;
    let local = dirs::data_local_dir()?;
    if cfg!(target_os = "macos") {
        let bundle_id = [
            qualifier.to_string(),
            organization.replace(' ', "-"),
            application.replace(' ', "-"),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(".");
        Some(local.join(bundle_id))
    } else if cfg!(windows) {
        Some(local.join(organization).join(application).join("data"))
    } else {
        Some(local.join(application.to_lowercase().replace(' ', "")))
    }
}

/// `(qualifier, organization, application)`; the application joins the remaining parts with
/// `-`. `None` for IDs with fewer than three parts.
fn plugin_id_parts(plugin_id: &str) -> Option<(&str, &str, String)> {
    let mut parts = plugin_id.split('.');
    let qualifier = parts.next()?;
    let organization = parts.next()?;
    let application = parts.collect::<Vec<_>>().join("-");
    if application.is_empty() {
        return None;
    }
    Some((qualifier, organization, application))
}

fn sanitize_plugin_data_dir(plugin_id: &str) -> String {
    plugin_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect()
}
