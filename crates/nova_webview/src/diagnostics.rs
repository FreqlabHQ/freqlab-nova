//! A plain-text report of what decides whether the editor's WebView can start, for support:
//! the runtime version, the data folder, and the machine settings known to break WebView2
//! (group policy, Edge Update policy, an Image File Execution Options entry that kills
//! `msedgewebview2.exe`, `WEBVIEW2_*` environment variables).
//!
//! It is written to the plugin's log when an editor can't be created and returned by the
//! `nova.webview.diagnostics` editor command. It never leaves the machine.

use std::fmt::Write;
use std::path::Path;

/// One registry key and its values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryKey {
    /// The key's full path, root included (`HKLM\SOFTWARE\...`).
    pub path: String,
    /// `None` when the key doesn't exist (the usual, healthy case for policies).
    pub values: Option<Vec<(String, String)>>,
}

/// Everything the report contains, gathered by [`Report::collect`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// OS and architecture (`windows x86_64`).
    pub platform: String,
    /// The WebView runtime's version; `None` when none was found.
    pub runtime: Option<String>,
    /// The editor's WebView data folder, when known.
    pub data_folder: Option<String>,
    /// The WebView2 policy and Image File Execution Options keys (empty off Windows).
    pub registry: Vec<RegistryKey>,
    /// The `WEBVIEW2_*` environment variables (name, value).
    pub environment: Vec<(String, String)>,
}

impl Report {
    /// Reads this machine's settings.
    pub fn collect(data_folder: Option<&Path>) -> Self {
        Self {
            platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            runtime: runtime_version(),
            data_folder: data_folder.map(|folder| folder.display().to_string()),
            registry: platform::registry_keys(),
            environment: std::env::vars()
                .filter(|(name, _)| name.to_ascii_uppercase().starts_with("WEBVIEW2_"))
                .collect(),
        }
    }

    /// The report as plain text, one setting per line.
    pub fn render(&self) -> String {
        let mut text = String::from("Nova editor WebView diagnostics\n");
        let _ = writeln!(text, "platform: {}", self.platform);
        let _ = writeln!(
            text,
            "runtime: {}",
            self.runtime.as_deref().unwrap_or("not found")
        );
        if let Some(folder) = &self.data_folder {
            let _ = writeln!(text, "data folder: {folder}");
        }
        for key in &self.registry {
            match &key.values {
                None => {
                    let _ = writeln!(text, "{}: (not set)", key.path);
                }
                Some(values) if values.is_empty() => {
                    let _ = writeln!(text, "{}: (no values)", key.path);
                }
                Some(values) => {
                    let _ = writeln!(text, "{}:", key.path);
                    for (name, value) in values {
                        let name = if name.is_empty() { "(default)" } else { name };
                        let _ = writeln!(text, "  {name} = {value}");
                    }
                }
            }
        }
        if self.environment.is_empty() {
            text.push_str("WEBVIEW2_* environment: (none)\n");
        } else {
            text.push_str("WEBVIEW2_* environment:\n");
            for (name, value) in &self.environment {
                let _ = writeln!(text, "  {name} = {value}");
            }
        }
        text
    }
}

#[cfg(windows)]
mod platform {
    use super::RegistryKey;
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_EXPAND_SZ,
        REG_MULTI_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    };

    /// The WebView2 Runtime's client ID in Edge Update.
    const WEBVIEW2_APP_ID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";

    /// The keys read, and whether their subkeys are read too (WebView2 policies are one
    /// subkey per policy, each with a value per app).
    fn keys() -> Vec<(HKEY, &'static str, String, bool)> {
        vec![
            (
                HKEY_LOCAL_MACHINE,
                "HKLM",
                r"SOFTWARE\Policies\Microsoft\Edge\WebView2".into(),
                true,
            ),
            (
                HKEY_CURRENT_USER,
                "HKCU",
                r"SOFTWARE\Policies\Microsoft\Edge\WebView2".into(),
                true,
            ),
            (
                HKEY_LOCAL_MACHINE,
                "HKLM",
                r"SOFTWARE\Policies\Microsoft\EdgeUpdate".into(),
                false,
            ),
            (
                HKEY_LOCAL_MACHINE,
                "HKLM",
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\msedgewebview2.exe".into(),
                false,
            ),
            (
                HKEY_LOCAL_MACHINE,
                "HKLM",
                format!(r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{WEBVIEW2_APP_ID}"),
                false,
            ),
            (
                HKEY_CURRENT_USER,
                "HKCU",
                format!(r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{WEBVIEW2_APP_ID}"),
                false,
            ),
        ]
    }

    pub(super) fn registry_keys() -> Vec<RegistryKey> {
        let mut found = Vec::new();
        for (root, root_name, path, with_subkeys) in keys() {
            let key = Key::open(root, &path);
            found.push(RegistryKey {
                path: format!(r"{root_name}\{path}"),
                values: key.as_ref().map(Key::values),
            });
            if let (Some(key), true) = (&key, with_subkeys) {
                for subkey in key.subkeys() {
                    let child = format!(r"{path}\{subkey}");
                    found.push(RegistryKey {
                        path: format!(r"{root_name}\{child}"),
                        values: Key::open(root, &child).as_ref().map(Key::values),
                    });
                }
            }
        }
        found
    }

    struct Key(HKEY);

    impl Key {
        fn open(root: HKEY, path: &str) -> Option<Self> {
            let path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let mut key: HKEY = std::ptr::null_mut();
            // SAFETY: `path` is NUL-terminated; `key` is a valid out-parameter.
            let status = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) };
            (status == ERROR_SUCCESS).then_some(Self(key))
        }

        fn subkeys(&self) -> Vec<String> {
            let mut names = Vec::new();
            for index in 0.. {
                let mut name = [0u16; 256];
                let mut length = name.len() as u32;
                // SAFETY: the buffers and their lengths match; the key is open.
                let status = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &mut length,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if status != ERROR_SUCCESS {
                    break;
                }
                names.push(String::from_utf16_lossy(&name[..length as usize]));
            }
            names
        }

        fn values(&self) -> Vec<(String, String)> {
            let mut values = Vec::new();
            for index in 0.. {
                let mut name = [0u16; 16_384];
                let mut name_length = name.len() as u32;
                let mut data = vec![0u8; 8_192];
                let mut data_length = data.len() as u32;
                let mut kind = 0u32;
                // SAFETY: the buffers and their lengths match; the key is open.
                let status = unsafe {
                    RegEnumValueW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &mut name_length,
                        std::ptr::null(),
                        &mut kind,
                        data.as_mut_ptr(),
                        &mut data_length,
                    )
                };
                if status == ERROR_NO_MORE_ITEMS {
                    break;
                }
                let name = String::from_utf16_lossy(&name[..name_length as usize]);
                if status != ERROR_SUCCESS {
                    values.push((name, format!("(unreadable, error {status})")));
                    continue;
                }
                data.truncate(data_length as usize);
                values.push((name, describe(kind, &data)));
            }
            values
        }
    }

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: opened by `Key::open`, closed only here.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn describe(kind: u32, data: &[u8]) -> String {
        match kind {
            REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ => {
                let wide: Vec<u16> = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&pair| u16::from_le_bytes(pair))
                    .collect();
                String::from_utf16_lossy(&wide)
                    .trim_end_matches('\0')
                    .replace('\0', "; ")
            }
            REG_DWORD if data.len() >= 4 => {
                u32::from_le_bytes([data[0], data[1], data[2], data[3]]).to_string()
            }
            _ => format!("(type {kind}, {} bytes)", data.len()),
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn runtime_version() -> Option<String> {
    wry::webview_version().ok()
}

/// The plugin's process doesn't load WebKitGTK; the helper does.
#[cfg(target_os = "linux")]
fn runtime_version() -> Option<String> {
    Some("WebKitGTK 4.1, in the editor helper process".to_string())
}

#[cfg(not(windows))]
mod platform {
    /// WebKit has no machine-wide settings comparable to WebView2's policies.
    pub(super) fn registry_keys() -> Vec<super::RegistryKey> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_names_what_breaks_webview2() {
        let report = Report {
            platform: "windows x86_64".into(),
            runtime: Some("131.0.2903.70".into()),
            data_folder: Some(r"C:\Users\a\AppData\Local\Vendor\Gain\webview\REAPER".into()),
            registry: vec![
                RegistryKey {
                    path: r"HKLM\SOFTWARE\Policies\Microsoft\Edge\WebView2\AdditionalBrowserArguments".into(),
                    values: Some(vec![("*".into(), "--disable-gpu".into())]),
                },
                RegistryKey {
                    path: r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\msedgewebview2.exe".into(),
                    values: Some(vec![("Debugger".into(), "taskkill.exe".into())]),
                },
                RegistryKey {
                    path: r"HKCU\SOFTWARE\Policies\Microsoft\Edge\WebView2".into(),
                    values: None,
                },
            ],
            environment: vec![("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS".into(), "--foo".into())],
        };
        let text = report.render();
        assert!(text.contains("runtime: 131.0.2903.70"));
        assert!(text.contains(r"data folder: C:\Users\a\AppData\Local\Vendor\Gain\webview\REAPER"));
        assert!(text.contains("AdditionalBrowserArguments:\n  * = --disable-gpu"));
        assert!(text.contains("Debugger = taskkill.exe"));
        assert!(text.contains(r"HKCU\SOFTWARE\Policies\Microsoft\Edge\WebView2: (not set)"));
        assert!(text.contains("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = --foo"));
    }

    #[test]
    fn a_machine_without_a_runtime_says_so() {
        let text = Report::default().render();
        assert!(text.contains("runtime: not found"));
        assert!(text.contains("WEBVIEW2_* environment: (none)"));
    }

    #[test]
    fn collecting_never_fails() {
        let report = Report::collect(Some(Path::new("/tmp/webview")));
        assert_eq!(report.data_folder.as_deref(), Some("/tmp/webview"));
        assert!(
            report
                .render()
                .starts_with("Nova editor WebView diagnostics")
        );
    }
}
