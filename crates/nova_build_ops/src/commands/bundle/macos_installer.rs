//! The macOS installer: a .pkg installing each format into `/Library`, signed and
//! notarized when the identities are set.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::signing::MacosCredentials;
use super::{InstallerReport, Staged};
use crate::Result;
use crate::commands::install::macos_system_dir;
use crate::context::BuildContext;
use crate::paths::{copy_path, remove_inside};
use crate::process::{Run, run};

pub(super) fn build(
    ctx: &BuildContext,
    dir: &Path,
    staged: &[Staged],
    credentials: &MacosCredentials,
) -> Result<InstallerReport> {
    let work = dir.join("pkg-work");
    fs::create_dir_all(&work)?;
    let identifier = &ctx.metadata.bundle_identifier;
    let version = &ctx.metadata.version;
    let mut components = Vec::new();
    for bundle in staged {
        let format = bundle.format.key();
        let location = macos_system_dir(bundle.format);
        let root = work.join(format!("root-{format}"));
        remove_inside(&work, &root)?;
        fs::create_dir_all(&root)?;
        let name = bundle
            .path
            .file_name()
            .ok_or_else(|| format!("{} has no file name", bundle.path.display()))?;
        copy_path(&bundle.path, &root.join(name))?;
        let plist = work.join(format!("{format}.plist"));
        run(Command::new("pkgbuild")
            .arg("--analyze")
            .arg("--root")
            .arg(&root)
            .arg(&plist))?;
        fs::write(&plist, not_relocatable(&fs::read_to_string(&plist)?)?)?;
        let component = work.join(format!("{}-{format}.pkg", ctx.package_name));
        run(Command::new("pkgbuild")
            .arg("--root")
            .arg(&root)
            .arg("--component-plist")
            .arg(&plist)
            .args(["--identifier", &format!("{identifier}.{format}")])
            .args(["--version", version])
            .args(["--install-location", location])
            .arg(&component))?;
        components.push(component);
    }
    let pkg = dir.join(format!("{}-{version}.pkg", ctx.metadata.bundle_name));
    let mut product = Command::new("productbuild");
    for component in &components {
        product.arg("--package").arg(component);
    }
    if let Some(identity) = &credentials.installer_identity {
        product.args(["--sign", identity, "--timestamp"]);
    }
    product.arg(&pkg);
    run(&mut product)?;
    remove_inside(dir, &work)?;

    let notarization = match (&credentials.notary_profile, &credentials.installer_identity) {
        (Some(profile), Some(_)) => {
            let submitted = Run::new(
                Command::new("xcrun")
                    .args(["notarytool", "submit"])
                    .arg(&pkg)
                    .args(["--keychain-profile", profile, "--wait"])
                    .args(["--output-format", "json"]),
            )
            .output()?;
            check_notarized(&String::from_utf8_lossy(&submitted.stdout))?;
            run(Command::new("xcrun").args(["stapler", "staple"]).arg(&pkg))?;
            "notarized and stapled"
        }
        (Some(_), None) => "skipped: notarization needs NOVA_MACOS_INSTALLER_IDENTITY too",
        _ => "skipped (set NOVA_NOTARY_PROFILE)",
    };
    Ok(InstallerReport::Macos {
        path: pkg,
        signed: credentials.installer_identity.is_some(),
        notarization: notarization.to_string(),
    })
}

/// The component plist `pkgbuild --analyze` wrote, with every bundle marked not
/// relocatable: a plug-in must install where it is put, not be "relocated" onto a copy
/// the installer finds elsewhere on disk (a build folder, say).
///
/// Fails when the plist has no relocatable bundle to change: pkgbuild's output has then
/// changed shape, and an installer built from it would relocate silently.
fn not_relocatable(plist: &str) -> Result<String> {
    const KEY: &str = "<key>BundleIsRelocatable</key>";
    let mut patched = String::with_capacity(plist.len());
    let mut rest = plist;
    let mut changed = 0;
    while let Some(at) = rest.find(KEY) {
        let (before, after) = rest.split_at(at + KEY.len());
        patched.push_str(before);
        let value = after.trim_start();
        let space = &after[..after.len() - value.len()];
        patched.push_str(space);
        rest = match value.strip_prefix("<true/>") {
            Some(after_value) => {
                patched.push_str("<false/>");
                changed += 1;
                after_value
            }
            None => value,
        };
    }
    patched.push_str(rest);
    if changed == 0 {
        return Err(
            "pkgbuild --analyze listed no relocatable bundle (no `BundleIsRelocatable` set to true), so the installer can't be told to install the plug-ins in place"
                .into(),
        );
    }
    Ok(patched)
}

/// Fails unless `notarytool submit --wait --output-format json` printed an accepted
/// submission. The tool exits successfully for a rejected one too, and stapling would
/// then fail without saying why.
fn check_notarized(output: &str) -> Result<()> {
    let submission: serde_json::Value = serde_json::from_str(output.trim())
        .map_err(|error| format!("notarytool's answer was not JSON ({error}): {output}"))?;
    let status = submission["status"].as_str().unwrap_or("unknown");
    if status == "Accepted" {
        return Ok(());
    }
    let id = submission["id"].as_str().unwrap_or("<submission id>");
    Err(format!(
        "notarization ended as {status}, not Accepted. See why with `xcrun notarytool log {id} --keychain-profile <profile>`"
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundle_in_the_component_plist_is_made_not_relocatable() {
        // pkgbuild's layout, and the same keys with different whitespace.
        let plist = "<dict>\n\t\t<key>BundleIsRelocatable</key>\n\t\t<true/>\n\t\t<key>BundleIsVersionChecked</key>\n\t\t<true/>\n</dict>\n<dict><key>BundleIsRelocatable</key> <true/></dict>\n";
        assert_eq!(
            not_relocatable(plist).unwrap(),
            "<dict>\n\t\t<key>BundleIsRelocatable</key>\n\t\t<false/>\n\t\t<key>BundleIsVersionChecked</key>\n\t\t<true/>\n</dict>\n<dict><key>BundleIsRelocatable</key> <false/></dict>\n"
        );
    }

    #[test]
    fn a_component_plist_with_nothing_to_change_is_an_error() {
        for plist in [
            "<dict><key>RootRelativeBundlePath</key><string>A.clap</string></dict>",
            "<dict><key>BundleIsRelocatable</key><false/></dict>",
        ] {
            let error = not_relocatable(plist).unwrap_err().to_string();
            assert!(error.contains("BundleIsRelocatable"), "{error}");
        }
    }

    #[test]
    fn only_an_accepted_submission_counts_as_notarized() {
        check_notarized(r#"{"id":"1f2e","status":"Accepted","message":"Processing complete"}"#)
            .unwrap();
        let rejected = check_notarized(r#"{"id":"1f2e","status":"Invalid"}"#).unwrap_err();
        assert_eq!(
            rejected.to_string(),
            "notarization ended as Invalid, not Accepted. See why with `xcrun notarytool log 1f2e --keychain-profile <profile>`"
        );
        assert!(check_notarized("Conducting pre-submission checks").is_err());
    }
}
