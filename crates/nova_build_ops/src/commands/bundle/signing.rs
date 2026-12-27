//! Signing the staged release bundles: a Developer ID on macOS, PACE's wraptool for
//! AAX, and the developer's own signing command on Windows.

use std::path::Path;
use std::process::Command;

use super::{Staged, StagedApp, env};
use crate::Result;
use crate::commands::codesign::{Signer, sign_app as sign_macos_app, sign_bundle, sign_nested};
use crate::paths::files_in;
use crate::process::Run;
use crate::process::split_command_line;
use crate::targets::{Platform, PluginFormat};

const PACE_HINT: &str = "Pro Tools release builds load only PACE-signed AAX (set NOVA_PACE_WRAPTOOL, NOVA_PACE_ACCOUNT, NOVA_PACE_WCGUID, and on Windows NOVA_PACE_KEYFILE and NOVA_PACE_KEYPASSWORD)";

/// The macOS identities and notary profile set in the environment.
pub(crate) struct MacosCredentials {
    /// `NOVA_MACOS_SIGN_IDENTITY`: signs the bundles.
    pub(crate) sign_identity: Option<String>,
    /// `NOVA_MACOS_INSTALLER_IDENTITY`: signs the .pkg.
    pub(crate) installer_identity: Option<String>,
    /// `NOVA_NOTARY_PROFILE`: notarizes the .pkg.
    pub(crate) notary_profile: Option<String>,
}

impl MacosCredentials {
    pub(crate) fn from_env() -> Self {
        Self {
            sign_identity: env("NOVA_MACOS_SIGN_IDENTITY"),
            installer_identity: env("NOVA_MACOS_INSTALLER_IDENTITY"),
            notary_profile: env("NOVA_NOTARY_PROFILE"),
        }
    }

    /// Whether the .pkg will be sent for notarization.
    pub(crate) fn notarizes(&self) -> bool {
        self.notary_profile.is_some() && self.installer_identity.is_some()
    }

    /// Notarization rejects a package in which any executable lacks a Developer ID
    /// signature, so asking for it without the identity that signs the bundles is an
    /// error here rather than a rejection after the upload.
    pub(crate) fn check_notarization(&self) -> Result<()> {
        if self.notarizes() && self.sign_identity.is_none() {
            return Err("NOVA_NOTARY_PROFILE is set but NOVA_MACOS_SIGN_IDENTITY is not: the bundles would be ad-hoc signed, which notarization rejects. Set NOVA_MACOS_SIGN_IDENTITY to your \"Developer ID Application: …\" identity, or unset NOVA_NOTARY_PROFILE".into());
        }
        Ok(())
    }
}

/// Signs one staged bundle for `platform` and says how, for the report.
pub(crate) fn sign_staged(
    platform: Platform,
    bundle: &Staged,
    credentials: &MacosCredentials,
) -> Result<String> {
    let identity = credentials.sign_identity.as_deref();
    match (platform, bundle.format) {
        (Platform::Macos, PluginFormat::Aax) => sign_macos_aax(&bundle.path, identity),
        (Platform::Macos, _) => match identity {
            Some(identity) => {
                sign_bundle(&bundle.path, Signer::DeveloperId(identity))?;
                Ok("signed".into())
            }
            // The build already ad-hoc signed it.
            None => Ok("ad-hoc (set NOVA_MACOS_SIGN_IDENTITY to sign)".into()),
        },
        (Platform::Windows, PluginFormat::Aax) => sign_windows_aax(&bundle.path),
        (Platform::Windows, _) => match WindowsSigner::from_env()? {
            Some(signer) => {
                for beside in [&bundle.helper, &bundle.resources].into_iter().flatten() {
                    signer.sign_code_in(beside)?;
                }
                signer.sign_code_in(&bundle.path)?;
                Ok("signed".into())
            }
            None => Ok(format!("unsigned (set {WINDOWS_SIGN_COMMAND} to sign)")),
        },
        (Platform::Linux, _) => Ok("unsigned".into()),
    }
}

/// Signs one staged standalone app for `platform` and says how, for the report. On macOS
/// an app that opens the audio input is signed with the entitlement for it, and every app
/// with plugin.toml's `macos_entitlements`.
pub(crate) fn sign_app(
    platform: Platform,
    app: &StagedApp,
    credentials: &MacosCredentials,
) -> Result<String> {
    match platform {
        Platform::Macos => match credentials.sign_identity.as_deref() {
            Some(identity) => {
                sign_macos_app(
                    &app.path,
                    Signer::DeveloperId(identity),
                    app.audio_input,
                    &app.entitlements,
                )?;
                let mut entitlements: Vec<&str> = app
                    .audio_input
                    .then_some("com.apple.security.device.audio-input")
                    .into_iter()
                    .collect();
                for key in &app.entitlements {
                    if !entitlements.contains(&key.as_str()) {
                        entitlements.push(key);
                    }
                }
                Ok(if entitlements.is_empty() {
                    "signed".into()
                } else {
                    format!("signed, with entitlements {}", entitlements.join(", "))
                })
            }
            // The build already ad-hoc signed it.
            None => Ok("ad-hoc (set NOVA_MACOS_SIGN_IDENTITY to sign)".into()),
        },
        Platform::Windows => match WindowsSigner::from_env()? {
            Some(signer) => {
                for beside in [&app.helper, &app.resources].into_iter().flatten() {
                    signer.sign_code_in(beside)?;
                }
                signer.sign_code_in(&app.path)?;
                Ok("signed".into())
            }
            None => Ok(format!("unsigned (set {WINDOWS_SIGN_COMMAND} to sign)")),
        },
        Platform::Linux => Ok("unsigned".into()),
    }
}

/// An AAX on macOS. With PACE configured, wraptool wraps and signs the plug-in, after the
/// code nested in it is signed. Without, it still gets the Developer ID signature the
/// other formats get, so the installer that carries it can be notarized.
fn sign_macos_aax(path: &Path, identity: Option<&str>) -> Result<String> {
    match (PaceTool::from_env(), identity) {
        (Some(pace), identity) => {
            if let Some(identity) = identity {
                sign_nested(path, Signer::DeveloperId(identity))?;
            }
            pace.sign(path, &Key::Macos(identity))
        }
        (None, Some(identity)) => {
            sign_bundle(path, Signer::DeveloperId(identity))?;
            Ok(format!("signed, not PACE-wrapped: {PACE_HINT}"))
        }
        (None, None) => Ok(format!("unsigned: {PACE_HINT}")),
    }
}

/// An AAX on Windows. With PACE configured, wraptool wraps it and signs it with the
/// Authenticode certificate in `NOVA_PACE_KEYFILE`. Without, it still gets the signature
/// the other formats get from `NOVA_WINDOWS_SIGN_COMMAND`.
fn sign_windows_aax(path: &Path) -> Result<String> {
    if let Some(pace) = PaceTool::from_env() {
        let key = WindowsKey::from_env().ok_or(
            "NOVA_PACE_WRAPTOOL is set, but wraptool signs an AAX on Windows with an Authenticode certificate: set NOVA_PACE_KEYFILE to its .pfx and NOVA_PACE_KEYPASSWORD to its password",
        )?;
        return pace.sign(path, &Key::Windows(key));
    }
    match WindowsSigner::from_env()? {
        Some(signer) => {
            signer.sign_code_in(path)?;
            Ok(format!("signed, not PACE-wrapped: {PACE_HINT}"))
        }
        None => Ok(format!("unsigned: {PACE_HINT}")),
    }
}

/// PACE's wraptool and the account it signs with.
struct PaceTool {
    wraptool: String,
    account: String,
    wcguid: String,
}

/// The Authenticode certificate wraptool signs a Windows AAX with.
struct WindowsKey {
    /// `NOVA_PACE_KEYFILE`: the certificate's .pfx.
    keyfile: String,
    /// `NOVA_PACE_KEYPASSWORD`.
    password: String,
}

impl WindowsKey {
    fn from_env() -> Option<Self> {
        Some(Self {
            keyfile: env("NOVA_PACE_KEYFILE")?,
            password: env("NOVA_PACE_KEYPASSWORD")?,
        })
    }
}

/// What wraptool signs the code with, per platform.
enum Key<'a> {
    /// A Developer ID identity, or none (wraps without one).
    Macos(Option<&'a str>),
    Windows(WindowsKey),
}

impl PaceTool {
    fn from_env() -> Option<Self> {
        Some(Self {
            wraptool: env("NOVA_PACE_WRAPTOOL")?,
            account: env("NOVA_PACE_ACCOUNT")?,
            wcguid: env("NOVA_PACE_WCGUID")?,
        })
    }

    /// `wraptool sign` for `path` in place.
    fn command(&self, path: &Path, key: &Key<'_>) -> Command {
        let mut command = Command::new(&self.wraptool);
        command
            .args(["sign", "--verbose", "--account", &self.account])
            .args(["--wcguid", &self.wcguid]);
        match key {
            Key::Macos(Some(identity)) => {
                command.args(["--signid", identity]);
            }
            Key::Macos(None) => {}
            Key::Windows(key) => {
                command
                    .args(["--keyfile", &key.keyfile])
                    .args(["--keypassword", &key.password]);
            }
        }
        command.arg("--in").arg(path).arg("--out").arg(path);
        command
    }

    fn sign(&self, path: &Path, key: &Key<'_>) -> Result<String> {
        // Account, wrap-config GUID, key file and password stay out of the log.
        Run::new(&mut self.command(path, key))
            .shown_as(format!(
                "$NOVA_PACE_WRAPTOOL sign --account … --wcguid … --in {}",
                path.display()
            ))
            .status()?;
        Ok("signed with wraptool".into())
    }
}

const WINDOWS_SIGN_COMMAND: &str = "NOVA_WINDOWS_SIGN_COMMAND";

/// The developer's own signing command (`NOVA_WINDOWS_SIGN_COMMAND`, split like a shell
/// command line), run once per file with the file as its last argument. It signs the
/// plugin binaries and the installer that carries them.
#[derive(Debug)]
pub(crate) struct WindowsSigner {
    program: String,
    arguments: Vec<String>,
}

impl WindowsSigner {
    /// The signer the environment names, `None` when it names none.
    pub(crate) fn from_env() -> Result<Option<Self>> {
        env(WINDOWS_SIGN_COMMAND)
            .map(|command_line| Self::parse(&command_line))
            .transpose()
    }

    fn parse(command_line: &str) -> Result<Self> {
        let mut words = split_command_line(command_line)
            .map_err(|error| format!("{WINDOWS_SIGN_COMMAND}: {error}"))?
            .into_iter();
        let program = words
            .next()
            .ok_or_else(|| format!("{WINDOWS_SIGN_COMMAND} is empty"))?;
        Ok(Self {
            program,
            arguments: words.collect(),
        })
    }

    fn command(&self, file: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.arguments).arg(file);
        command
    }

    pub(crate) fn sign_file(&self, file: &Path) -> Result<()> {
        // The command line may carry a password (signtool /p): never echo it.
        Run::new(&mut self.command(file))
            .shown_as(format!("${WINDOWS_SIGN_COMMAND} {}", file.display()))
            .status()?;
        Ok(())
    }

    /// Signs `path`, or every file Authenticode signs inside it when it is a folder.
    fn sign_code_in(&self, path: &Path) -> Result<()> {
        for file in files_in(path)?.iter().filter(|file| is_windows_code(file)) {
            self.sign_file(file)?;
        }
        Ok(())
    }
}

/// The files Authenticode signs: the plugin binaries, the helper a plugin that hosts
/// plugins carries, and any library or program among its bundled resources.
fn is_windows_code(file: &Path) -> bool {
    file.extension().is_some_and(|extension| {
        matches!(
            extension.to_str(),
            Some("vst3" | "clap" | "dll" | "aaxplugin" | "exe")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(sign: bool, installer: bool, notary: bool) -> MacosCredentials {
        let set = |on: bool| on.then(|| "set".to_string());
        MacosCredentials {
            sign_identity: set(sign),
            installer_identity: set(installer),
            notary_profile: set(notary),
        }
    }

    #[test]
    fn notarization_without_a_signing_identity_is_refused_before_the_build() {
        let error = credentials(false, true, true)
            .check_notarization()
            .unwrap_err()
            .to_string();
        assert!(error.contains("NOVA_MACOS_SIGN_IDENTITY"), "{error}");
        assert!(credentials(true, true, true).check_notarization().is_ok());
        // Nothing is notarized without both the profile and the installer identity.
        assert!(credentials(false, false, true).check_notarization().is_ok());
        assert!(credentials(false, true, false).check_notarization().is_ok());
    }

    #[test]
    fn the_windows_signer_runs_the_developers_command_on_one_file() {
        let signer = WindowsSigner::parse(
            r#"signtool sign /fd SHA256 /f "C:\\certs\\my cert.pfx" /tr http://timestamp.example"#,
        )
        .unwrap();
        let command = signer.command(Path::new(r"C:\b\Nova Gain-1.2.0-setup.exe"));
        assert_eq!(command.get_program(), "signtool");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "sign",
                "/fd",
                "SHA256",
                "/f",
                r"C:\certs\my cert.pfx",
                "/tr",
                "http://timestamp.example",
                r"C:\b\Nova Gain-1.2.0-setup.exe",
            ]
        );
    }

    #[test]
    fn wraptool_signs_a_windows_aax_with_the_key_file_and_a_mac_one_with_the_identity() {
        let pace = PaceTool {
            wraptool: "wraptool".into(),
            account: "account".into(),
            wcguid: "guid".into(),
        };
        let path = Path::new("Nova Gain.aaxplugin");
        let args = |key: &Key<'_>| {
            pace.command(path, key)
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let common = [
            "sign",
            "--verbose",
            "--account",
            "account",
            "--wcguid",
            "guid",
        ];
        let inout = [
            "--in",
            "Nova Gain.aaxplugin",
            "--out",
            "Nova Gain.aaxplugin",
        ];
        let windows = Key::Windows(WindowsKey {
            keyfile: r"C:\certs\code.pfx".into(),
            password: "secret".into(),
        });
        let keyed = [
            &common[..],
            &["--keyfile", r"C:\certs\code.pfx", "--keypassword", "secret"],
            &inout,
        ]
        .concat();
        assert_eq!(args(&windows), keyed);
        let mac = [
            &common[..],
            &["--signid", "Developer ID Application: X"],
            &inout,
        ]
        .concat();
        assert_eq!(args(&Key::Macos(Some("Developer ID Application: X"))), mac);
        assert_eq!(args(&Key::Macos(None)), [&common[..], &inout].concat());
    }

    #[test]
    fn a_signing_command_with_no_program_is_refused() {
        let error = WindowsSigner::parse("  ").unwrap_err().to_string();
        assert_eq!(error, "NOVA_WINDOWS_SIGN_COMMAND: empty command line");
        assert!(WindowsSigner::parse("signtool \"unclosed").is_err());
    }

    #[test]
    fn the_hosting_helper_is_among_the_windows_files_that_are_signed() {
        for name in [
            "Rack.vst3",
            "Rack.clap",
            "nova-plugin-scanner.exe",
            "Rack.aaxplugin",
        ] {
            assert!(is_windows_code(Path::new(name)), "{name}");
        }
        assert!(!is_windows_code(Path::new("moduleinfo.json")));
    }
}
