//! File dialogs on Linux, where the app links no toolkit: the desktop's own chooser program
//! (`kdialog` on KDE, `zenity` elsewhere, whichever is installed), run as a child process
//! the app polls, so audio, the editor and the menus carry on while it is open.

#![cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "Linux's; compiled elsewhere for its tests")
)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// A chooser program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chooser {
    Zenity,
    Kdialog,
}

impl Chooser {
    fn program(self) -> &'static str {
        match self {
            Self::Zenity => "zenity",
            Self::Kdialog => "kdialog",
        }
    }

    /// The one to use: on KDE `kdialog` first, elsewhere `zenity` first; `None` when
    /// neither is on `path` (`PATH`'s folders).
    pub(crate) fn find(path: Option<&std::ffi::OsStr>, desktop: Option<&str>) -> Option<Self> {
        let kde = desktop.is_some_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("kde"))
        });
        let order = if kde {
            [Self::Kdialog, Self::Zenity]
        } else {
            [Self::Zenity, Self::Kdialog]
        };
        let folders: Vec<PathBuf> = path
            .map(std::env::split_paths)
            .into_iter()
            .flatten()
            .collect();
        order.into_iter().find(|chooser| {
            folders
                .iter()
                .any(|folder| is_program(&folder.join(chooser.program())))
        })
    }
}

fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// What to ask the user for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FileRequest {
    pub(crate) title: String,
    /// A file to save to, suggesting this name; else one to open.
    pub(crate) save_as: Option<String>,
    /// Where the dialog starts.
    pub(crate) folder: Option<PathBuf>,
    /// The files offered ("Plugin state").
    pub(crate) label: &'static str,
    pub(crate) extension: &'static str,
    /// The window the dialog belongs to (an X11 window ID).
    pub(crate) parent: Option<u64>,
}

/// The program's arguments for `request`.
pub(crate) fn arguments(chooser: Chooser, request: &FileRequest) -> Vec<OsString> {
    let start: PathBuf = match (&request.folder, &request.save_as) {
        (Some(folder), Some(name)) => folder.join(name),
        (Some(folder), None) => folder.join(""),
        (None, Some(name)) => PathBuf::from(name),
        (None, None) => PathBuf::new(),
    };
    let filter_pattern = format!("*.{}", request.extension);
    let mut arguments: Vec<OsString> = Vec::new();
    match chooser {
        Chooser::Zenity => {
            arguments.push("--file-selection".into());
            arguments.push(format!("--title={}", request.title).into());
            if request.save_as.is_some() {
                // Zenity 4 asks before overwriting anyway and ignores the flag.
                arguments.extend(["--save".into(), "--confirm-overwrite".into()]);
            }
            if !start.as_os_str().is_empty() {
                let mut filename = OsString::from("--filename=");
                filename.push(start.as_os_str());
                arguments.push(filename);
            }
            arguments.push(format!("--file-filter={} | {filter_pattern}", request.label).into());
            if let Some(parent) = request.parent {
                arguments.push(format!("--attach={parent}").into());
            }
        }
        Chooser::Kdialog => {
            arguments.push("--title".into());
            arguments.push(request.title.clone().into());
            if let Some(parent) = request.parent {
                arguments.push("--attach".into());
                arguments.push(parent.to_string().into());
            }
            arguments.push(if request.save_as.is_some() {
                "--getsavefilename".into()
            } else {
                "--getopenfilename".into()
            });
            arguments.push(if start.as_os_str().is_empty() {
                ".".into()
            } else {
                start.into_os_string()
            });
            arguments.push(format!("{filter_pattern}|{}", request.label).into());
        }
    }
    arguments
}

/// The file the program answered (its first line on stdout), with `extension` added to a
/// saved file's name that lacks it; `None` when the user cancelled.
pub(crate) fn answer(success: bool, stdout: &[u8], request: &FileRequest) -> Option<PathBuf> {
    if !success {
        return None;
    }
    let text = String::from_utf8_lossy(stdout);
    let line = text.lines().next()?.trim_end_matches('\r');
    if line.is_empty() {
        return None;
    }
    let mut path = PathBuf::from(line);
    let has_extension = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(request.extension));
    if request.save_as.is_some() && !has_extension {
        let mut name = path.file_name().map(OsString::from).unwrap_or_default();
        name.push(".");
        name.push(request.extension);
        path.set_file_name(name);
    }
    Some(path)
}

/// A dialog open in its program.
#[derive(Debug)]
pub(crate) struct OpenDialog {
    child: Child,
    request: FileRequest,
}

impl OpenDialog {
    /// Starts the program for `request`.
    ///
    /// # Errors
    ///
    /// When no chooser program is installed or it won't start; the text says so.
    pub(crate) fn start(request: FileRequest) -> Result<Self, String> {
        let chooser = Chooser::find(
            std::env::var_os("PATH").as_deref(),
            std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
        )
        .ok_or("choosing a file needs zenity or kdialog; install one of them")?;
        let child = Command::new(chooser.program())
            .args(arguments(chooser, &request))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("{} didn't start: {error}", chooser.program()))?;
        Ok(Self { child, request })
    }

    /// `None` while it is open; then the file chosen, if any.
    pub(crate) fn poll(&mut self) -> Option<Option<PathBuf>> {
        match self.child.try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => {
                let mut stdout = Vec::new();
                if let Some(mut pipe) = self.child.stdout.take() {
                    use std::io::Read;
                    // The program has ended: this reads what it wrote and the end.
                    let _ = pipe.read_to_end(&mut stdout);
                }
                Some(answer(status.success(), &stdout, &self.request))
            }
            Err(error) => {
                log::warn!("the file dialog was lost: {error}");
                Some(None)
            }
        }
    }
}

impl Drop for OpenDialog {
    fn drop(&mut self) {
        // A dialog still open as the app quits goes with it.
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save_request() -> FileRequest {
        FileRequest {
            title: "Save Preset As".into(),
            save_as: Some("Preset.novapreset".into()),
            folder: Some(PathBuf::from("/home/u/Presets")),
            label: "Preset",
            extension: "novapreset",
            parent: Some(0x3a0_0007),
        }
    }

    fn strings(arguments: Vec<OsString>) -> Vec<String> {
        arguments
            .into_iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn zenity_saves_in_the_folder_with_the_name_and_filter() {
        assert_eq!(
            strings(arguments(Chooser::Zenity, &save_request())),
            [
                "--file-selection",
                "--title=Save Preset As",
                "--save",
                "--confirm-overwrite",
                "--filename=/home/u/Presets/Preset.novapreset",
                "--file-filter=Preset | *.novapreset",
                "--attach=60817415",
            ]
        );
    }

    #[test]
    fn kdialog_opens_a_file_from_the_current_folder_without_one_given() {
        let request = FileRequest {
            title: "Load State".into(),
            save_as: None,
            folder: None,
            label: "Plugin state",
            extension: "novastate",
            parent: None,
        };
        assert_eq!(
            strings(arguments(Chooser::Kdialog, &request)),
            [
                "--title",
                "Load State",
                "--getopenfilename",
                ".",
                "*.novastate|Plugin state",
            ]
        );
        assert_eq!(
            strings(arguments(Chooser::Kdialog, &save_request()))[2..6],
            [
                "--attach",
                "60817415",
                "--getsavefilename",
                "/home/u/Presets/Preset.novapreset"
            ]
        );
    }

    #[test]
    fn the_answer_is_the_first_line_and_a_saved_file_gets_its_extension() {
        let request = save_request();
        assert_eq!(
            answer(true, b"/tmp/My Sound\n", &request),
            Some(PathBuf::from("/tmp/My Sound.novapreset"))
        );
        assert_eq!(
            answer(true, b"/tmp/a.NOVAPRESET\n", &request),
            Some(PathBuf::from("/tmp/a.NOVAPRESET"))
        );
        assert_eq!(answer(false, b"", &request), None);
        assert_eq!(answer(true, b"\n", &request), None);
        let open = FileRequest {
            save_as: None,
            ..request
        };
        assert_eq!(
            answer(true, b"/tmp/state.bin\n", &open),
            Some(PathBuf::from("/tmp/state.bin"))
        );
    }

    #[test]
    fn the_chooser_is_the_desktops_where_both_are_installed() {
        let folder = std::env::temp_dir().join(format!("nova-chooser-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.as_os_str();
        assert_eq!(Chooser::find(Some(path), None), None);
        for program in ["zenity", "kdialog"] {
            let file = folder.join(program);
            std::fs::write(&file, "#!/bin/sh\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(
            Chooser::find(Some(path), Some("GNOME")),
            Some(Chooser::Zenity)
        );
        assert_eq!(
            Chooser::find(Some(path), Some("KDE")),
            Some(Chooser::Kdialog)
        );
        std::fs::remove_file(folder.join("kdialog")).unwrap();
        assert_eq!(
            Chooser::find(Some(path), Some("KDE")),
            Some(Chooser::Zenity)
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_dialog_is_polled_until_its_program_ends() {
        // `sh` stands in for the chooser: it answers a path and ends.
        let request = FileRequest {
            save_as: None,
            ..save_request()
        };
        let child = Command::new("sh")
            .args(["-c", "echo /tmp/chosen.novapreset"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut dialog = OpenDialog { child, request };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let answer = loop {
            if let Some(answer) = dialog.poll() {
                break answer;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(answer, Some(PathBuf::from("/tmp/chosen.novapreset")));
    }
}
