//! The crates one plugin package links, resolved for that package alone.
//!
//! `cargo metadata` resolves features once for the whole workspace, so in a workspace of
//! several plugins a feature one plugin turns on shows up in every other's graph: one
//! plugin that hosts plugins would make them all look as if they did. `cargo tree -p`
//! resolves features as `cargo build -p` does.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::Result;
use crate::process::Run;

/// The `(name, version)` of each crate a package links: its normal dependencies, direct
/// or not, without its build and dev dependencies, and without the package itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Dependencies(BTreeSet<(String, String)>);

impl Dependencies {
    /// `package`'s dependencies, from the workspace of `manifest`, with `features` on (the
    /// ones its build passes to `--features`), for each of `targets` (Rust target triples;
    /// none means this machine's).
    ///
    /// # Errors
    ///
    /// `cargo tree` can't be run or fails (the manifest doesn't parse, the lockfile is out
    /// of date and the network is off, an unknown feature).
    pub(crate) fn resolve(
        manifest: &Path,
        package: &str,
        features: &[String],
        targets: &[String],
    ) -> Result<Self> {
        let mut command = Command::new("cargo");
        command
            .args(["tree", "--quiet", "--manifest-path"])
            .arg(manifest)
            .args(["--package", package])
            .args(["--edges", "normal", "--prefix", "none", "--format", "{p}"]);
        if !features.is_empty() {
            command.arg("--features").arg(features.join(","));
        }
        for target in targets {
            command.args(["--target", target]);
        }
        let output = Run::new(&mut command).quiet().output()?;
        Ok(Self::parse(
            package,
            &String::from_utf8_lossy(&output.stdout),
        ))
    }

    /// Reads `cargo tree --prefix none --format {p}` output: one crate a line, as
    /// `name vX.Y.Z`, then its source and markers (`(*)`, `(proc-macro)`).
    fn parse(package: &str, text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|line| {
                    let mut words = line.split_whitespace();
                    let name = words.next()?;
                    let version = words.next()?.strip_prefix('v')?;
                    (name != package).then(|| (name.to_owned(), version.to_owned()))
                })
                .collect(),
        )
    }

    /// Whether the crate named `name` is among them, at any version.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|(crate_name, _)| crate_name == name)
    }

    /// Each crate's `(name, version)`, sorted.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, version)| (name.as_str(), version.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_names_a_crate_and_its_version_and_the_package_is_left_out() {
        let text = "\
gain v0.1.0 (/work/gain/src-plugin)
nova v0.1.0 (/nova/crates/nova)
serde v1.0.228
serde_derive v1.0.228 (proc-macro)
nova v0.1.0 (/nova/crates/nova) (*)
windows-sys v0.59.0
windows-sys v0.61.2
";
        let dependencies = Dependencies::parse("gain", text);
        assert_eq!(
            dependencies.iter().collect::<Vec<_>>(),
            [
                ("nova", "0.1.0"),
                ("serde", "1.0.228"),
                ("serde_derive", "1.0.228"),
                ("windows-sys", "0.59.0"),
                ("windows-sys", "0.61.2"),
            ]
        );
        assert!(dependencies.contains("windows-sys"));
        assert!(!dependencies.contains("gain"));
        assert!(!dependencies.contains("nova_plugin_host"));
    }

    #[test]
    fn a_feature_another_workspace_member_turns_on_is_not_counted() {
        // This workspace's rack examples turn on the facade's hosting features; the gain
        // example doesn't, and must not be counted as hosting plugins.
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        let gain = Dependencies::resolve(&manifest, "nova_native_gain", &[], &[]).unwrap();
        assert!(gain.contains("nova_plugin"), "{gain:?}");
        assert!(!gain.contains("nova_plugin_host"), "{gain:?}");
        let rack = Dependencies::resolve(&manifest, "nova_rack", &[], &[]).unwrap();
        assert!(rack.contains("nova_plugin_host"), "{rack:?}");
    }
}
