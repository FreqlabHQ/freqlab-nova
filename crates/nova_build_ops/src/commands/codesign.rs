//! macOS code signing: ad hoc for local builds, with a Developer ID for release bundles.
//!
//! A signature seals what is inside a bundle, so nested code is signed first and the
//! bundle last. [`sign_bundle`] finds every Mach-O file and every nested bundle
//! (`Contents/Helpers`, `Frameworks`, `PlugIns`, wherever they are) and signs them
//! inside out; notarization rejects a bundle in which any one of them is left ad hoc.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::build::HELPER_BINARY;
use super::plist::Dict;
use crate::Result;
use crate::process::run;

/// Who signs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signer<'a> {
    /// No identity: enough to load on the machine that built it.
    AdHoc,
    /// A "Developer ID Application: …" identity, with the hardened runtime and a secure
    /// timestamp, as notarization requires.
    DeveloperId(&'a str),
}

/// `codesign` for one file or bundle; `entitlements` is a property list file.
fn sign_command(path: &Path, signer: Signer<'_>, entitlements: Option<&Path>) -> Command {
    let mut command = Command::new("codesign");
    command.arg("--force");
    match signer {
        Signer::AdHoc => command.args(["--sign", "-", "--timestamp=none"]),
        Signer::DeveloperId(identity) => {
            command.args(["--options", "runtime", "--timestamp", "--sign", identity])
        }
    };
    if let Some(entitlements) = entitlements {
        command.arg("--entitlements").arg(entitlements);
    }
    command.arg(path);
    command
}

/// Signs one file or bundle as it is, without looking inside.
pub(crate) fn sign(path: &Path, signer: Signer<'_>, entitlements: Option<&Path>) -> Result<()> {
    Ok(run(&mut sign_command(path, signer, entitlements))?)
}

/// Signs `bundle` and all the code in it, inside out.
pub(crate) fn sign_bundle(bundle: &Path, signer: Signer<'_>) -> Result<()> {
    sign_nested(bundle, signer)?;
    sign(bundle, signer, None)
}

/// Signs the code inside `bundle`, inside out, leaving the bundle itself to the caller
/// (PACE's wraptool signs an AAX after wrapping it).
pub(crate) fn sign_nested(bundle: &Path, signer: Signer<'_>) -> Result<()> {
    // Under the hardened runtime the helper could load only libraries signed by its own
    // team, and the plugins it scans and runs are other vendors', so its Developer ID
    // signature lifts library validation.
    let helper_entitlements = match signer {
        Signer::DeveloperId(_) => Some(Entitlements::write(
            "hosting-helper",
            Dict::new().bool("com.apple.security.cs.disable-library-validation", true),
        )?),
        Signer::AdHoc => None,
    };
    for path in nested_code(bundle)? {
        let entitlements = helper_entitlements
            .as_ref()
            .filter(|_| path.file_name().is_some_and(|name| name == HELPER_BINARY))
            .map(|file| file.0.as_path());
        sign(&path, signer, entitlements)?;
    }
    Ok(())
}

/// Signs the app at `app` and the code in it. With `audio_input`, a Developer ID
/// signature carries the entitlement without which the hardened runtime gives the app
/// silence from every input, microphone permission or not, and `more` (plugin.toml
/// `[build] macos_entitlements`) besides.
pub(crate) fn sign_app(
    app: &Path,
    signer: Signer<'_>,
    audio_input: bool,
    more: &[String],
) -> Result<()> {
    sign_nested(app, signer)?;
    let entitlements = app_entitlements(signer, audio_input, more)
        .map(|entitlements| Entitlements::write("app", entitlements))
        .transpose()?;
    sign(
        app,
        signer,
        entitlements.as_ref().map(|file| file.0.as_path()),
    )
}

/// The entitlements an app's own signature carries: only a hardened-runtime signature
/// needs any.
fn app_entitlements(signer: Signer<'_>, audio_input: bool, more: &[String]) -> Option<Dict> {
    const AUDIO_INPUT: &str = "com.apple.security.device.audio-input";
    let keys: Vec<&str> = audio_input
        .then_some(AUDIO_INPUT)
        .into_iter()
        .chain(
            more.iter()
                .map(String::as_str)
                .filter(|key| *key != AUDIO_INPUT),
        )
        .collect();
    match signer {
        Signer::DeveloperId(_) if !keys.is_empty() => Some(
            keys.into_iter()
                .fold(Dict::new(), |dict, key| dict.bool(key.to_string(), true)),
        ),
        _ => None,
    }
}

/// Entitlements for a signature, in a file removed when dropped.
struct Entitlements(PathBuf);

/// How many names [`Entitlements::write`] tries.
const NAME_ATTEMPTS: u32 = 64;

impl Entitlements {
    /// Writes `entitlements` to a new file in the temp folder named for `what` is signed.
    fn write(what: &str, entitlements: Dict) -> Result<Self> {
        let document = entitlements.to_document();
        // The temp folder is shared, so the file is always a new one: creating it fails
        // on a name that exists (a link someone planted included) and the next is tried.
        for attempt in 0..NAME_ATTEMPTS {
            let path = std::env::temp_dir().join(format!(
                "nova-{what}-{}-{attempt}.entitlements",
                std::process::id()
            ));
            match File::options().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let entitlements = Self(path);
                    file.write_all(document.as_bytes())?;
                    return Ok(entitlements);
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(format!("no free name for the {what} entitlements file in the temp folder").into())
    }
}

impl Drop for Entitlements {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Everything inside `bundle` that needs a signature of its own before `bundle` is
/// signed: each Mach-O file and each nested bundle, the deepest first.
pub(crate) fn nested_code(bundle: &Path) -> Result<Vec<PathBuf>> {
    let mut code = Vec::new();
    collect_code(bundle, &mut code)?;
    Ok(code)
}

fn collect_code(directory: &Path, code: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    for path in entries {
        // A link (a framework's `Versions/Current`) names code that is signed where it is.
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            collect_code(&path, code)?;
            if is_bundle(&path) {
                code.push(path);
            }
        } else if is_mach_o(&path) {
            code.push(path);
        }
    }
    Ok(())
}

/// A folder `codesign` signs as one unit: it has an `Info.plist` where a bundle keeps it.
fn is_bundle(directory: &Path) -> bool {
    directory.join("Contents/Info.plist").is_file()
        || directory
            .extension()
            .is_some_and(|extension| extension == "framework" || extension == "appex")
}

/// Whether the file starts with a Mach-O or universal-binary magic number.
pub(crate) fn is_mach_o(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    let read = fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic));
    read.is_ok()
        && matches!(
            magic,
            [0xfe, 0xed, 0xfa, 0xce | 0xcf]
                | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
                | [0xca, 0xfe, 0xba, 0xbe | 0xbf]
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_entitlements_file_is_never_written_through_a_planted_link() {
        let victim = std::env::temp_dir().join(format!(
            "nova-entitlements-victim-{}.txt",
            std::process::id()
        ));
        fs::write(&victim, "untouched").unwrap();
        let planted = std::env::temp_dir().join(format!(
            "nova-hosting-helper-{}-0.entitlements",
            std::process::id()
        ));
        let _ = fs::remove_file(&planted);
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        let entitlements = Entitlements::write(
            "hosting-helper",
            Dict::new().bool("com.apple.security.cs.disable-library-validation", true),
        )
        .unwrap();
        assert_ne!(entitlements.0, planted);
        assert!(
            fs::read_to_string(&entitlements.0)
                .unwrap()
                .contains("disable-library-validation")
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "untouched");

        drop(entitlements);
        fs::remove_file(planted).unwrap();
        fs::remove_file(victim).unwrap();
    }

    #[test]
    fn only_a_developer_id_signature_of_an_app_that_listens_carries_the_audio_input_entitlement() {
        let identity = Signer::DeveloperId("Developer ID Application: Example (TEAM)");
        let listening = app_entitlements(identity, true, &[]).unwrap().to_document();
        assert!(
            listening.contains("<key>com.apple.security.device.audio-input</key>")
                && listening.contains("<true/>"),
            "{listening}"
        );
        assert!(app_entitlements(identity, false, &[]).is_none());
        assert!(app_entitlements(Signer::AdHoc, true, &[]).is_none());

        // plugin.toml's own, each once.
        let more = [
            "com.apple.security.device.camera".to_string(),
            "com.apple.security.device.audio-input".to_string(),
        ];
        let document = app_entitlements(identity, true, &more)
            .unwrap()
            .to_document();
        assert!(document.contains("<key>com.apple.security.device.camera</key>"));
        assert_eq!(document.matches("audio-input").count(), 1, "{document}");
        assert!(app_entitlements(identity, false, &more[..1]).is_some());
        assert!(app_entitlements(Signer::AdHoc, false, &more).is_none());
    }

    fn arguments(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_developer_id_signature_has_the_hardened_runtime_and_a_timestamp() {
        let command = sign_command(
            Path::new("Rack.vst3"),
            Signer::DeveloperId("Developer ID Application: Example (TEAM)"),
            Some(Path::new("helper.entitlements")),
        );
        assert_eq!(
            arguments(&command),
            [
                "--force",
                "--options",
                "runtime",
                "--timestamp",
                "--sign",
                "Developer ID Application: Example (TEAM)",
                "--entitlements",
                "helper.entitlements",
                "Rack.vst3",
            ]
        );
        let ad_hoc = sign_command(Path::new("Rack.vst3"), Signer::AdHoc, None);
        assert_eq!(
            arguments(&ad_hoc),
            ["--force", "--sign", "-", "--timestamp=none", "Rack.vst3"]
        );
    }

    /// A staged bundle as `nova bundle` signs it: a plugin-hosting VST3 with its helper,
    /// a framework and the CLAP nested in `PlugIns`. Mach-O files are stand-ins that start
    /// with the magic number.
    pub(crate) fn staged_bundle(root: &Path) -> PathBuf {
        let bundle = root.join("Rack.vst3");
        let mach_o = [0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0];
        for (file, bytes) in [
            ("Contents/Info.plist", &b"<plist/>"[..]),
            ("Contents/MacOS/Rack", &mach_o[..]),
            ("Contents/Helpers/nova-plugin-scanner", &mach_o[..]),
            (
                "Contents/Frameworks/Dsp.framework/Versions/A/Dsp",
                &mach_o[..],
            ),
            ("Contents/Frameworks/libextra.dylib", &mach_o[..]),
            (
                "Contents/PlugIns/Rack.clap/Contents/Info.plist",
                &b"<plist/>"[..],
            ),
            (
                "Contents/PlugIns/Rack.clap/Contents/MacOS/Rack",
                &mach_o[..],
            ),
            (
                "Contents/PlugIns/Rack.clap/Contents/Helpers/nova-plugin-scanner",
                &mach_o[..],
            ),
            ("Contents/Resources/moduleinfo.json", &b"{}"[..]),
        ] {
            let path = bundle.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        bundle
    }

    fn every_mach_o(directory: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(directory).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                every_mach_o(&path, found);
            } else if is_mach_o(&path) {
                found.push(path);
            }
        }
    }

    #[test]
    fn every_executable_in_a_staged_bundle_is_signed_before_what_contains_it() {
        let root = std::env::temp_dir().join(format!("nova-codesign-walk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bundle = staged_bundle(&root);
        let code = nested_code(&bundle).unwrap();

        let mut executables = Vec::new();
        every_mach_o(&bundle, &mut executables);
        assert_eq!(executables.len(), 6);
        for executable in &executables {
            assert!(
                code.contains(executable),
                "{} is never signed",
                executable.display()
            );
        }
        for nested in [
            "Contents/Frameworks/Dsp.framework",
            "Contents/PlugIns/Rack.clap",
        ] {
            assert!(code.contains(&bundle.join(nested)), "{nested}");
        }
        assert!(!code.iter().any(|path| path.ends_with("moduleinfo.json")));
        // Inside out: nothing is signed after a folder that contains it.
        for (index, path) in code.iter().enumerate() {
            for later in &code[index + 1..] {
                assert!(
                    !later.starts_with(path),
                    "{} is signed after {}",
                    later.display(),
                    path.display()
                );
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
