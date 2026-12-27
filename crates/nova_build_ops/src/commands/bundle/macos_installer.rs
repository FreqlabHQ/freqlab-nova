//! The macOS installer: a .pkg installing each format into `/Library`, the standalone
//! apps into `/Applications`, the exported VST3 and AU presets into
//! `/Library/Audio/Presets` and the shared content into
//! `/Library/Application Support/<vendor>/<name>`, signed and notarized when the identities
//! are set.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::signing::MacosCredentials;
use super::{Extras, InstallerReport, Staged};
use crate::Result;
use crate::commands::install::macos_system_dir;
use crate::context::BuildContext;
use crate::paths::{copy_path, remove_inside};
use crate::process::{Run, run};

pub(super) fn build(
    ctx: &BuildContext,
    dir: &Path,
    staged: &[Staged],
    extras: &Extras,
    credentials: &MacosCredentials,
) -> Result<InstallerReport> {
    let work = dir.join("pkg-work");
    fs::create_dir_all(&work)?;
    let identifier = &ctx.metadata.bundle_identifier;
    let version = &ctx.metadata.version;
    let mut components = Vec::new();
    for bundle in staged {
        components.push(bundles_component(
            ctx,
            &work,
            bundle.format.key(),
            &[&bundle.path],
            macos_system_dir(bundle.format),
        )?);
    }
    // Every plugin's app, as one component.
    if !extras.apps.is_empty() {
        let apps: Vec<&Path> = extras.apps.iter().map(|app| app.path.as_path()).collect();
        components.push(bundles_component(
            ctx,
            &work,
            "apps",
            &apps,
            APPLICATIONS_DIR,
        )?);
    }
    // Each kind's `<vendor>/<plugin>/` tree goes into the folder VST3 and AU hosts both
    // read for every user, as its own component. Installing adds files: presets the user
    // saved beside them stay.
    let presets = &extras.presets;
    for (kind, folder) in [("vst3", &presets.vst3), ("au", &presets.au)] {
        let Some(folder) = folder else { continue };
        let root = work.join(format!("root-presets-{kind}"));
        remove_inside(&work, &root)?;
        copy_path(folder, &root)?;
        let component = work.join(format!("{}-presets-{kind}.pkg", ctx.package_name));
        run(Command::new("pkgbuild")
            .arg("--root")
            .arg(&root)
            .args(["--identifier", &format!("{identifier}.presets-{kind}")])
            .args(["--version", version])
            .args(["--install-location", PRESETS_DIR])
            .arg(&component))?;
        components.push(component);
    }
    // The shared content, as its own component in `/Library/Application Support`.
    if let Some((content, folder)) = &extras.content {
        let component = work.join(format!("{}-content.pkg", ctx.package_name));
        run(Command::new("pkgbuild")
            .arg("--root")
            .arg(content)
            .args(["--identifier", &format!("{identifier}.content")])
            .args(["--version", version])
            .args(["--install-location", &content_location(folder)])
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

/// A component package installing `bundles` into `location`, each where it is put: the
/// component plist marks every bundle not relocatable ([`make_not_relocatable`]). `key`
/// names the component (`<identifier>.<key>`).
fn bundles_component(
    ctx: &BuildContext,
    work: &Path,
    key: &str,
    bundles: &[&Path],
    location: &str,
) -> Result<PathBuf> {
    let root = work.join(format!("root-{key}"));
    remove_inside(work, &root)?;
    fs::create_dir_all(&root)?;
    for bundle in bundles {
        let name = bundle
            .file_name()
            .ok_or_else(|| format!("{} has no file name", bundle.display()))?;
        copy_path(bundle, &root.join(name))?;
    }
    let plist = work.join(format!("{key}.plist"));
    run(Command::new("pkgbuild")
        .arg("--analyze")
        .arg("--root")
        .arg(&root)
        .arg(&plist))?;
    make_not_relocatable(&plist)?;
    let component = work.join(format!("{}-{key}.pkg", ctx.package_name));
    run(Command::new("pkgbuild")
        .arg("--root")
        .arg(&root)
        .arg("--component-plist")
        .arg(&plist)
        .args([
            "--identifier",
            &format!("{}.{key}", ctx.metadata.bundle_identifier),
        ])
        .args(["--version", &ctx.metadata.version])
        .args(["--install-location", location])
        .arg(&component))?;
    Ok(component)
}

/// Where the standalone apps go.
const APPLICATIONS_DIR: &str = "/Applications";

/// Where VST3 and AU hosts look for every user's presets, `<vendor>/<plugin>/` below it.
const PRESETS_DIR: &str = "/Library/Audio/Presets";

/// Where the shared content's `<vendor>/<name>` folder goes.
fn content_location(folder: &str) -> String {
    format!("/Library/Application Support/{folder}")
}

/// Rewrites the component plist `pkgbuild --analyze` wrote with every bundle, child
/// bundles too, marked not relocatable: a plug-in must install where it is put, not be
/// "relocated" onto a copy the installer finds elsewhere on disk (a build folder, say).
/// pkgbuild writes the key as `true`, or (macOS 26) leaves it out, which says nothing of
/// what the installer does: either way it ends up `false`.
fn make_not_relocatable(plist: &Path) -> Result<()> {
    let json = Run::new(
        Command::new("plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(plist),
    )
    .output()?;
    let mut components: serde_json::Value = serde_json::from_slice(&json.stdout)
        .map_err(|error| format!("{} isn't a plist plutil can read: {error}", plist.display()))?;
    not_relocatable(&mut components)?;
    fs::write(plist, serde_json::to_vec(&components)?)?;
    run(Command::new("plutil").args(["-convert", "xml1"]).arg(plist))?;
    Ok(())
}

/// Sets `BundleIsRelocatable` to `false` in every bundle of a component plist (an array
/// of bundle dictionaries, each with its `ChildBundles`).
///
/// Fails when the plist lists no bundle: pkgbuild's output has then changed shape, and an
/// installer built from it could relocate silently.
fn not_relocatable(components: &mut serde_json::Value) -> Result<()> {
    fn mark(bundles: &mut [serde_json::Value]) -> usize {
        let mut marked = 0;
        for bundle in bundles {
            let Some(bundle) = bundle.as_object_mut() else {
                continue;
            };
            if !bundle.contains_key("RootRelativeBundlePath") {
                continue;
            }
            bundle.insert("BundleIsRelocatable".into(), false.into());
            marked += 1;
            if let Some(children) = bundle
                .get_mut("ChildBundles")
                .and_then(serde_json::Value::as_array_mut)
            {
                marked += mark(children);
            }
        }
        marked
    }
    let marked = components.as_array_mut().map_or(0, |bundles| mark(bundles));
    if marked == 0 {
        return Err(
            "pkgbuild --analyze listed no bundle (no `RootRelativeBundlePath`), so the installer can't be told to install the plug-ins in place (`BundleIsRelocatable`)"
                .into(),
        );
    }
    Ok(())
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
    fn every_bundle_and_child_bundle_is_made_not_relocatable() {
        // pkgbuild's shapes: the key set to true (older macOS), left out (macOS 26), and a
        // bundle holding another.
        let mut components = serde_json::json!([
            { "RootRelativeBundlePath": "A.vst3", "BundleIsRelocatable": true,
              "BundleIsVersionChecked": true },
            { "RootRelativeBundlePath": "B.clap", "BundleOverwriteAction": "upgrade",
              "ChildBundles": [{ "RootRelativeBundlePath": "B.clap/Contents/PlugIns/C.clap" }] },
        ]);
        not_relocatable(&mut components).unwrap();
        assert_eq!(
            components,
            serde_json::json!([
                { "RootRelativeBundlePath": "A.vst3", "BundleIsRelocatable": false,
                  "BundleIsVersionChecked": true },
                { "RootRelativeBundlePath": "B.clap", "BundleOverwriteAction": "upgrade",
                  "BundleIsRelocatable": false,
                  "ChildBundles": [{ "RootRelativeBundlePath": "B.clap/Contents/PlugIns/C.clap",
                                     "BundleIsRelocatable": false }] },
            ])
        );
    }

    #[test]
    fn a_component_plist_without_a_bundle_is_an_error() {
        for mut components in [
            serde_json::json!([]),
            serde_json::json!([{ "BundleIsRelocatable": true }]),
            serde_json::json!({ "RootRelativeBundlePath": "A.clap" }),
        ] {
            let error = not_relocatable(&mut components).unwrap_err().to_string();
            assert!(error.contains("listed no bundle"), "{error}");
        }
    }

    #[test]
    fn shared_content_goes_where_plugins_look_for_it() {
        assert_eq!(
            content_location("Freqlab/Nova Piano"),
            "/Library/Application Support/Freqlab/Nova Piano"
        );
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
