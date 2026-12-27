//! The Cargo package a plugin is built from: its name, version and repository, with the
//! fields a workspace member inherits (`version.workspace = true`) read from the workspace.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::ManifestPackageInfo;
use crate::error::{Error, Result, invalid};

/// The name, version and repository of the package whose `Cargo.toml` is at `path`. A
/// `version` or `repository` inherited from the workspace (`version.workspace = true`) is
/// read from `[workspace.package]` in the workspace's root manifest, found as Cargo finds
/// it: `package.workspace`, or else the package's own manifest or the nearest one above it
/// that has a `[workspace]`.
///
/// # Errors
///
/// - [`Error::Read`] when a manifest can't be read.
/// - [`Error::Parse`] when one isn't TOML, or `[package]` lacks a `name` or `version`.
/// - [`Error::Invalid`] when an inherited field has no workspace root, or the root's
///   `[workspace.package]` doesn't set it.
pub fn read_cargo_package_info(path: &Path) -> Result<ManifestPackageInfo> {
    let package = read::<PackageManifest>(path)?.package;
    let mut workspace = None;
    let mut resolve = |key: &str, field: Option<Field>| -> Result<Option<String>> {
        match field {
            None => Ok(None),
            Some(Field::Value(value)) => Ok(Some(value)),
            Some(Field::Inherited { workspace: false }) => Err(invalid(
                format_args!("package.{key}"),
                "`workspace = false` inherits nothing: write the value, or `workspace = true`",
            )
            .in_file(path)),
            Some(Field::Inherited { workspace: true }) => {
                // Read once, by the first field that inherits.
                let found = match workspace.take() {
                    Some(found) => found,
                    None => workspace_package(path, package.workspace.as_deref())?,
                };
                let (root, inherited) = workspace.insert(found);
                let value = match key {
                    "version" => inherited.version.clone(),
                    _ => inherited.repository.clone(),
                };
                value.map(Some).ok_or_else(|| {
                    invalid(
                        format_args!("package.{key}"),
                        format_args!(
                            "inherits from the workspace, but [workspace.package] in {} has no `{key}`",
                            root.display()
                        ),
                    )
                    .in_file(path)
                })
            }
        }
    };
    let version = resolve("version", Some(package.version))?;
    let repository = resolve("repository", package.repository)?;
    Ok(ManifestPackageInfo {
        package_name: Some(package.name),
        version,
        repository,
    })
}

/// The workspace root manifest of the package at `path`, and its `[workspace.package]`.
fn workspace_package(path: &Path, explicit: Option<&str>) -> Result<(PathBuf, WorkspacePackage)> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let candidates: Vec<PathBuf> = match explicit {
        Some(root) => vec![dir.join(root).join("Cargo.toml")],
        None => dir.ancestors().map(|dir| dir.join("Cargo.toml")).collect(),
    };
    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        if let Some(workspace) = read::<RootManifest>(&candidate)?.workspace {
            return Ok((candidate, workspace.package.unwrap_or_default()));
        }
    }
    Err(invalid(
        "package.version",
        "inherits from the workspace, but no Cargo.toml here or above has a [workspace]",
    )
    .in_file(path))
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let text = fs::read_to_string(path).map_err(|source| Error::read(path, source))?;
    toml::from_str(&text).map_err(|source| Error::parse(source).in_file(path))
}

#[derive(Debug, Deserialize)]
struct PackageManifest {
    package: Package,
}

#[derive(Debug, Deserialize)]
struct Package {
    name: String,
    version: Field,
    repository: Option<Field>,
    /// `package.workspace`: the workspace root's folder, when it isn't found by searching up.
    workspace: Option<String>,
}

/// A `[package]` value as written, or `{ workspace = true }`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Field {
    Value(String),
    Inherited { workspace: bool },
}

#[derive(Debug, Deserialize)]
struct RootManifest {
    workspace: Option<Workspace>,
}

#[derive(Debug, Deserialize)]
struct Workspace {
    package: Option<WorkspacePackage>,
}

#[derive(Debug, Default, Deserialize)]
struct WorkspacePackage {
    version: Option<String>,
    repository: Option<String>,
}

#[cfg(test)]
mod tests;
