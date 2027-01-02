//! The Windows installer: an Inno Setup script installing each format, the standalone
//! apps under Program Files with a Start menu entry each, and, for a bundle with a web
//! editor, the WebView2 runtime when the machine lacks it, compiled with `iscc`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::signing::WindowsSigner;
use super::{Extras, InstallerReport, Staged, env};
use crate::Result;
use crate::context::BuildContext;
use crate::paths::file_name_problem;
use crate::process::Run;
use crate::targets::PluginFormat;

const BOOTSTRAPPER: &str = "MicrosoftEdgeWebview2Setup.exe";

/// Microsoft's evergreen WebView2 bootstrapper: a small downloader, so its bytes change
/// with every release and can't be pinned by hash. Its Authenticode signature is checked
/// instead ([`require_microsoft_signature`]).
const BOOTSTRAPPER_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

pub(super) fn build(
    ctx: &BuildContext,
    dir: &Path,
    staged: &[Staged],
    extras: &Extras,
) -> Result<InstallerReport> {
    // Only a web editor needs the runtime: a headless or native-editor bundle carries none.
    let have_bootstrapper = ctx.metadata.has_web_editor() && stage_bootstrapper(dir)?;
    let script = installer_script(
        &ctx.metadata.bundle_name,
        &ctx.metadata.version,
        &ctx.metadata.company_name,
        staged,
        extras,
        have_bootstrapper,
    )?;
    let script_path = dir.join("installer.iss");
    fs::write(&script_path, script)?;
    let compiled = Run::new(Command::new("iscc").arg(&script_path).current_dir(dir)).status();
    if let Err(error) = compiled {
        return Err(if error.is_not_found() {
            format!(
                "could not run iscc: install Inno Setup and put iscc on PATH, or pass --no-installer (the script is at {})",
                script_path.display()
            )
        } else {
            format!("{error}; the script is left in place")
        }
        .into());
    }
    // Signed like the binaries inside it: an unsigned installer is what SmartScreen stops.
    let path = installer_path(dir, &ctx.metadata.bundle_name, &ctx.metadata.version);
    let signer = WindowsSigner::from_env()?;
    if let Some(signer) = &signer {
        signer.sign_file(&path)?;
    }
    Ok(InstallerReport::Windows {
        path,
        script: script_path,
        signed: signer.is_some(),
        webview2_bootstrapper: have_bootstrapper,
    })
}

/// What `iscc` writes for the script's `OutputDir` and `OutputBaseFilename`.
fn installer_path(dir: &Path, name: &str, version: &str) -> PathBuf {
    dir.join(format!("{name}-{version}-setup.exe"))
}

/// Puts the WebView2 bootstrapper in `dir` for the installer to carry; `false` when it
/// is left out on purpose.
///
/// `NOVA_WEBVIEW2_BOOTSTRAPPER` names a local copy, or is `skip` (Windows 11 ships the
/// runtime). Otherwise it is downloaded from Microsoft: at bundle time, by this tool; the
/// plugin itself never touches the network. Either way the file must carry Microsoft's
/// signature, because the installer runs it elevated on users' machines. A missing or
/// unverified bootstrapper is an error: an installer that can leave the editor blank is
/// not a release.
fn stage_bootstrapper(dir: &Path) -> Result<bool> {
    let bootstrapper = dir.join(BOOTSTRAPPER);
    match env("NOVA_WEBVIEW2_BOOTSTRAPPER").as_deref() {
        Some("skip") => return Ok(false),
        Some(path) => {
            fs::copy(path, &bootstrapper).map_err(|error| {
                format!(
                    "NOVA_WEBVIEW2_BOOTSTRAPPER: could not copy {path}: {error} (set it to `skip` to build the installer without the WebView2 runtime)"
                )
            })?;
        }
        None => {
            let downloaded = Run::new(
                Command::new("curl")
                    // https only, including every redirect on the way.
                    .args(["--proto", "=https", "--proto-redir", "=https", "-fsSL"])
                    .arg(BOOTSTRAPPER_URL),
            )
            .output();
            let Ok(downloaded) = downloaded else {
                return Err("could not download the WebView2 bootstrapper (needs curl and the network). Set NOVA_WEBVIEW2_BOOTSTRAPPER to a local copy, to `skip` to leave it out, or pass --no-installer".into());
            };
            // Whole or not at all: an interrupted download is never taken for the file.
            nova_files::write_atomically(&bootstrapper, &downloaded.stdout)?;
        }
    }
    if let Err(error) = require_microsoft_signature(&bootstrapper) {
        let _ = fs::remove_file(&bootstrapper);
        return Err(error);
    }
    Ok(true)
}

/// Fails unless `file` has a valid Authenticode signature from Microsoft, as Windows
/// itself judges it (`Get-AuthenticodeSignature`). The path goes in through the
/// environment, never into the script text.
fn require_microsoft_signature(file: &Path) -> Result<()> {
    let output = Run::new(
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg("$s = Get-AuthenticodeSignature -LiteralPath $env:NOVA_VERIFY_FILE; $s.Status; $s.SignerCertificate.Subject")
            .env("NOVA_VERIFY_FILE", file),
    )
    .quiet()
    .output()
    .map_err(|error| {
        format!(
            "could not check the signature of {}: {error}",
            file.display()
        )
    })?;
    if is_valid_microsoft_signature(&String::from_utf8_lossy(&output.stdout)) {
        Ok(())
    } else {
        Err(format!(
            "{} is not signed by Microsoft, so it does not go into the installer. Set NOVA_WEBVIEW2_BOOTSTRAPPER to a copy from https://developer.microsoft.com/microsoft-edge/webview2/, or to `skip`",
            file.display()
        )
        .into())
    }
}

/// Reads `Get-AuthenticodeSignature`'s status and signer subject: valid, and issued to
/// Microsoft Corporation.
fn is_valid_microsoft_signature(output: &str) -> bool {
    let mut lines = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let (Some(status), Some(subject)) = (lines.next(), lines.next()) else {
        return false;
    };
    status == "Valid"
        && subject
            .split(',')
            .any(|part| part.trim() == "O=Microsoft Corporation")
}

/// Text for a value in an Inno Setup script: `{` starts a constant there, so it is
/// doubled; a quote would end a quoted parameter and a line break the entry, so text
/// with either is refused.
fn inno_text(key: &str, text: &str) -> Result<String> {
    if text.contains('"') || text.chars().any(char::is_control) {
        return Err(format!(
            "{key} {text:?} can't go into the installer script: it has a quote or a control character"
        )
        .into());
    }
    Ok(text.replace('{', "{{"))
}

/// The Inno Setup script for the staged bundles.
fn installer_script(
    name: &str,
    version: &str,
    company: &str,
    staged: &[Staged],
    extras: &Extras,
    with_bootstrapper: bool,
) -> Result<String> {
    // The company names a folder under Program Files.
    if let Some(problem) = file_name_problem(company) {
        return Err(format!(
            "the vendor {company:?} names the installer's folder, so it {problem}"
        )
        .into());
    }
    let name = inno_text("the bundle name", name)?;
    let version = inno_text("the version", version)?;
    let company = inno_text("the vendor", company)?;

    let mut files = String::new();
    for bundle in staged {
        let destination = match bundle.format {
            PluginFormat::Clap => "{commoncf64}\\CLAP",
            PluginFormat::Vst3 => "{commoncf64}\\VST3",
            PluginFormat::Aax => "{commoncf64}\\Avid\\Audio\\Plug-Ins",
            // LV2 isn't staged for installers yet (`bundle_package`).
            PluginFormat::Au | PluginFormat::Lv2 => continue,
        };
        let source = inno_text("a bundle path", &bundle.path.display().to_string())?;
        if bundle.path.is_dir() {
            let folder = inno_text(
                "a bundle name",
                &bundle
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
            )?;
            files.push_str(&format!(
                "Source: \"{source}\\*\"; DestDir: \"{destination}\\{folder}\"; Flags: ignoreversion recursesubdirs createallsubdirs\n"
            ));
        } else {
            files.push_str(&format!(
                "Source: \"{source}\"; DestDir: \"{destination}\"; Flags: ignoreversion\n"
            ));
        }
        // The helper of a plugin that hosts plugins sits beside a single-file CLAP, and so
        // do its bundled resources.
        if let Some(helper) = &bundle.helper {
            let helper = inno_text("the helper path", &helper.display().to_string())?;
            files.push_str(&format!(
                "Source: \"{helper}\"; DestDir: \"{destination}\"; Flags: ignoreversion\n"
            ));
        }
        if let Some(resources) = &bundle.resources {
            let source = inno_text("the resources path", &resources.display().to_string())?;
            let folder = inno_text(
                "the resources folder",
                &resources.file_name().unwrap_or_default().to_string_lossy(),
            )?;
            files.push_str(&format!(
                "Source: \"{source}\\*\"; DestDir: \"{destination}\\{folder}\"; Flags: ignoreversion recursesubdirs createallsubdirs\n"
            ));
        }
    }
    // The apps, each with what it has beside it, in `{app}`: Program Files'
    // `<vendor>\<name>`.
    let mut icons = String::new();
    for app in &extras.apps {
        let source = inno_text("an app path", &app.path.display().to_string())?;
        files.push_str(&format!(
            "Source: \"{source}\"; DestDir: \"{{app}}\"; Flags: ignoreversion\n"
        ));
        if let Some(helper) = &app.helper {
            let helper = inno_text("the helper path", &helper.display().to_string())?;
            files.push_str(&format!(
                "Source: \"{helper}\"; DestDir: \"{{app}}\"; Flags: ignoreversion\n"
            ));
        }
        if let Some(resources) = &app.resources {
            let source = inno_text("the resources path", &resources.display().to_string())?;
            let folder = inno_text(
                "the resources folder",
                &resources.file_name().unwrap_or_default().to_string_lossy(),
            )?;
            files.push_str(&format!(
                "Source: \"{source}\\*\"; DestDir: \"{{app}}\\{folder}\"; Flags: ignoreversion recursesubdirs createallsubdirs\n"
            ));
        }
        let name = inno_text("the standalone name", &app.name)?;
        let program = inno_text(
            "the app's file name",
            &app.path.file_name().unwrap_or_default().to_string_lossy(),
        )?;
        icons.push_str(&format!(
            "Name: \"{{autoprograms}}\\{name}\"; Filename: \"{{app}}\\{program}\"\n"
        ));
    }
    // VST3 presets, `<vendor>\<plugin>\` trees, into every user's VST3 preset folder.
    // Inno removes on uninstall only the files it installed: the user's own stay.
    if let Some(presets) = &extras.presets.vst3 {
        let source = inno_text("the presets path", &presets.display().to_string())?;
        files.push_str(&format!(
            "Source: \"{source}\\*\"; DestDir: \"{{commonappdata}}\\VST3 Presets\"; Flags: ignoreversion recursesubdirs createallsubdirs\n"
        ));
    }
    // The shared content, into `%PROGRAMDATA%\<vendor>\<name>`; uninstalling removes the
    // files it installed.
    if let Some((content, folder)) = &extras.content {
        let source = inno_text("the content path", &content.display().to_string())?;
        let folder = inno_text("the content folder", &folder.replace('/', "\\"))?;
        files.push_str(&format!(
            "Source: \"{source}\\*\"; DestDir: \"{{commonappdata}}\\{folder}\"; Flags: ignoreversion recursesubdirs createallsubdirs\n"
        ));
    }
    let run = if with_bootstrapper {
        files.push_str(&format!(
            "Source: \"{BOOTSTRAPPER}\"; DestDir: \"{{tmp}}\"; Flags: deleteafterinstall\n"
        ));
        "[Run]\nFilename: \"{tmp}\\MicrosoftEdgeWebview2Setup.exe\"; Parameters: \"/silent /install\"; StatusMsg: \"Installing the Microsoft Edge WebView2 runtime…\"; Check: NeedsWebView2\n\n[Code]\n// WebView2 is installed per machine or per user; its version key exists either way.\nfunction NeedsWebView2(): Boolean;\nvar Version: String;\nbegin\n  Result := not (RegQueryStringValue(HKLM, 'SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) or RegQueryStringValue(HKCU, 'Software\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version)) or (Version = '') or (Version = '0.0.0.0');\nend;\n"
    } else {
        ""
    };
    if !icons.is_empty() {
        icons = format!("[Icons]\n{icons}\n");
    }
    Ok(format!(
        "; Generated by nova bundle. Build with Inno Setup: iscc installer.iss\n[Setup]\nAppName={name}\nAppVersion={version}\nAppPublisher={company}\nDefaultDirName={{commonpf64}}\\{company}\\{name}\nDisableDirPage=yes\nDisableProgramGroupPage=yes\nArchitecturesAllowed=x64compatible\nArchitecturesInstallIn64BitMode=x64compatible\nOutputDir=.\nOutputBaseFilename={name}-{version}-setup\nLicenseFile=THIRD_PARTY_NOTICES.txt\n\n[Files]\n{files}\n{icons}{run}"
    ))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn clap() -> Staged {
        Staged {
            format: PluginFormat::Clap,
            path: PathBuf::from(r"C:\b\plugins\Nova Gain.clap"),
            helper: None,
            resources: None,
        }
    }

    #[test]
    fn the_script_installs_each_format_and_the_runtime_when_it_is_carried() {
        let script = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[clap()],
            &Extras::default(),
            true,
        )
        .unwrap();
        assert!(script.contains("AppName=Nova Gain\nAppVersion=1.2.0\nAppPublisher=Freqlab\n"));
        assert!(script.contains("DefaultDirName={commonpf64}\\Freqlab\\Nova Gain\n"));
        assert!(script.contains(
            "Source: \"C:\\b\\plugins\\Nova Gain.clap\"; DestDir: \"{commoncf64}\\CLAP\"; Flags: ignoreversion\n"
        ));
        assert!(script.contains("Check: NeedsWebView2"));
        let without = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[clap()],
            &Extras::default(),
            false,
        )
        .unwrap();
        assert!(!without.contains("WebView2"));
    }

    #[test]
    fn exported_vst3_presets_go_to_every_users_preset_folder() {
        let presets = PathBuf::from("C:\\b\\presets\\vst3");
        let script = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[clap()],
            &Extras {
                presets: super::super::Presets {
                    vst3: Some(presets),
                    au: None,
                },
                ..Extras::default()
            },
            false,
        )
        .unwrap();
        assert!(
            script.contains(
                "Source: \"C:\\b\\presets\\vst3\\*\"; DestDir: \"{commonappdata}\\VST3 Presets\"; Flags: ignoreversion recursesubdirs createallsubdirs\n"
            ),
            "{script}"
        );
        let without = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[clap()],
            &Extras::default(),
            false,
        )
        .unwrap();
        assert!(!without.contains("VST3 Presets"));
    }

    #[test]
    fn only_a_bundle_with_a_web_editor_carries_the_runtime() {
        let mut metadata = crate::metadata::tests::metadata();
        assert!(metadata.has_web_editor());
        metadata.plugins[0].web_editor = false;
        assert!(!metadata.has_web_editor());
        // Without the runtime the script has no step to install it.
        let headless = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[clap()],
            &Extras::default(),
            false,
        )
        .unwrap();
        assert!(!headless.contains("[Run]") && !headless.contains("WebView2"));
    }

    #[test]
    fn the_signed_file_is_the_one_the_script_tells_iscc_to_write() {
        let script = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[clap()],
            &Extras::default(),
            false,
        )
        .unwrap();
        assert!(script.contains("OutputDir=.\nOutputBaseFilename=Nova Gain-1.2.0-setup\n"));
        assert_eq!(
            installer_path(Path::new("bundle"), "Nova Gain", "1.2.0"),
            Path::new("bundle").join("Nova Gain-1.2.0-setup.exe")
        );
    }

    #[test]
    fn a_clap_has_its_resources_beside_it_and_shared_content_goes_to_program_data() {
        let mut bundle = clap();
        // A path of this machine's, so its last component is the folder's name here too.
        let resources = Path::new("b").join("plugins").join("Nova Gain Resources");
        bundle.resources = Some(resources.clone());
        let content = (
            PathBuf::from(r"C:\b\content"),
            "Freqlab/Nova Gain".to_string(),
        );
        let script = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[bundle],
            &Extras {
                content: Some(content),
                ..Extras::default()
            },
            false,
        )
        .unwrap();
        assert!(
            script.contains(&format!(
                "Source: \"{}\\*\"; DestDir: \"{{commoncf64}}\\CLAP\\Nova Gain Resources\"; Flags: ignoreversion recursesubdirs createallsubdirs\n",
                resources.display()
            )),
            "{script}"
        );
        assert!(
            script.contains(
                "Source: \"C:\\b\\content\\*\"; DestDir: \"{commonappdata}\\Freqlab\\Nova Gain\"; Flags: ignoreversion recursesubdirs createallsubdirs\n"
            ),
            "{script}"
        );
    }

    #[test]
    fn each_app_goes_in_program_files_with_a_start_menu_entry() {
        // Paths of this machine's, so their last components are the names here too.
        let apps = Path::new("b").join("apps");
        let extras = Extras {
            apps: vec![super::super::StagedApp {
                name: "Nova Gain Standalone".into(),
                plugin_id: "com.freqlab.gain".into(),
                path: apps.join("Nova Gain Standalone.exe"),
                helper: None,
                resources: Some(apps.join("Nova Gain Standalone Resources")),
                audio_input: true,
                icon: None,
                entitlements: Vec::new(),
            }],
            ..Extras::default()
        };
        let script =
            installer_script("Nova Gain", "1.2.0", "Freqlab", &[clap()], &extras, false).unwrap();
        for line in [
            format!(
                "Source: \"{}\"; DestDir: \"{{app}}\"; Flags: ignoreversion\n",
                apps.join("Nova Gain Standalone.exe").display()
            ),
            format!(
                "Source: \"{}\\*\"; DestDir: \"{{app}}\\Nova Gain Standalone Resources\"; Flags: ignoreversion recursesubdirs createallsubdirs\n",
                apps.join("Nova Gain Standalone Resources").display()
            ),
            "[Icons]\nName: \"{autoprograms}\\Nova Gain Standalone\"; Filename: \"{app}\\Nova Gain Standalone.exe\"\n".to_string(),
        ] {
            assert!(script.contains(&line), "{line} missing from\n{script}");
        }
        let without = installer_script(
            "Nova Gain",
            "1.2.0",
            "Freqlab",
            &[clap()],
            &Extras::default(),
            false,
        )
        .unwrap();
        assert!(!without.contains("[Icons]"));
    }

    #[test]
    fn a_brace_in_manifest_text_is_not_an_inno_constant() {
        let script = installer_script(
            "Gain {app}",
            "1.0.0",
            "Freq{tmp}lab",
            &[clap()],
            &Extras::default(),
            false,
        )
        .unwrap();
        assert!(script.contains("AppName=Gain {{app}\n"));
        assert!(script.contains("AppPublisher=Freq{{tmp}lab\n"));
        assert!(script.contains("DefaultDirName={commonpf64}\\Freq{{tmp}lab\\Gain {{app}\n"));
    }

    #[test]
    fn text_that_would_add_lines_or_leave_its_folder_is_refused() {
        for (name, company) in [
            ("Gain\n[Run]\nFilename: evil.exe", "Freqlab"),
            ("Gain", "Freq\nlab"),
            ("Gain \"quoted\"", "Freqlab"),
            ("Gain", "..\\..\\Windows"),
            ("Gain", "AC/DC"),
        ] {
            assert!(
                installer_script(name, "1.0.0", company, &[clap()], &Extras::default(), false)
                    .is_err(),
                "{name:?} {company:?}"
            );
        }
    }

    #[test]
    fn only_a_valid_signature_from_microsoft_is_accepted() {
        let subject =
            "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";
        assert!(is_valid_microsoft_signature(&format!(
            "Valid\r\n{subject}\r\n"
        )));
        assert!(!is_valid_microsoft_signature(&format!(
            "HashMismatch\n{subject}\n"
        )));
        assert!(!is_valid_microsoft_signature("NotSigned\n\n"));
        assert!(!is_valid_microsoft_signature(
            "Valid\nCN=Microsoft Corporation, O=Evil Corp, C=US\n"
        ));
        assert!(!is_valid_microsoft_signature(
            "Valid\nCN=Evil, O=Not O=Microsoft Corporation Ltd, C=US\n"
        ));
        assert!(!is_valid_microsoft_signature(""));
    }
}
