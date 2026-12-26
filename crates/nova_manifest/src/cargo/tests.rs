use std::path::PathBuf;

use super::*;

/// A fresh folder holding `files` (relative path, text), for one test.
fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("nova-manifest-cargo-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, text) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    root
}

const MEMBER: &str = r#"[package]
name = "tape-drive"
version.workspace = true
repository.workspace = true
"#;

#[test]
fn written_values_are_read_as_they_are() {
    let root = tree(
        "plain",
        &[(
            "Cargo.toml",
            "[package]\nname = \"gain\"\nversion = \"1.2.0\"\nrepository = \"https://example.com/gain\"\n",
        )],
    );
    let info = read_cargo_package_info(&root.join("Cargo.toml")).unwrap();
    assert_eq!(info.package_name.as_deref(), Some("gain"));
    assert_eq!(info.version.as_deref(), Some("1.2.0"));
    assert_eq!(info.repository.as_deref(), Some("https://example.com/gain"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn inherited_values_come_from_the_workspace_above() {
    let root = tree(
        "above",
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"plugins/*\"]\n\n[workspace.package]\nversion = \"2.0.1\"\nrepository = \"https://example.com/suite\"\n",
            ),
            ("plugins/tape-drive/Cargo.toml", MEMBER),
        ],
    );
    let info = read_cargo_package_info(&root.join("plugins/tape-drive/Cargo.toml")).unwrap();
    assert_eq!(info.version.as_deref(), Some("2.0.1"));
    assert_eq!(
        info.repository.as_deref(),
        Some("https://example.com/suite")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_root_package_inherits_from_its_own_workspace_table() {
    let root = tree(
        "own",
        &[(
            "Cargo.toml",
            "[package]\nname = \"gain\"\nversion.workspace = true\n\n[workspace]\n\n[workspace.package]\nversion = \"0.3.0\"\n",
        )],
    );
    let info = read_cargo_package_info(&root.join("Cargo.toml")).unwrap();
    assert_eq!(info.version.as_deref(), Some("0.3.0"));
    assert_eq!(info.repository, None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_workspace_names_the_root_folder() {
    let root = tree(
        "explicit",
        &[
            (
                "suite/Cargo.toml",
                "[workspace]\n\n[workspace.package]\nversion = \"4.0.0\"\nrepository = \"r\"\n",
            ),
            (
                "elsewhere/Cargo.toml",
                "[package]\nname = \"gain\"\nversion.workspace = true\nworkspace = \"../suite\"\n",
            ),
        ],
    );
    let info = read_cargo_package_info(&root.join("elsewhere/Cargo.toml")).unwrap();
    assert_eq!(info.version.as_deref(), Some("4.0.0"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_inherited_field_without_a_workspace_says_so() {
    let root = tree("orphan", &[("tape-drive/Cargo.toml", MEMBER)]);
    let error = read_cargo_package_info(&root.join("tape-drive/Cargo.toml")).unwrap_err();
    assert_eq!(error.key(), Some("package.version"));
    assert!(
        error
            .to_string()
            .contains("no Cargo.toml here or above has a [workspace]"),
        "{error}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_field_the_workspace_doesnt_set_names_the_root() {
    let root = tree(
        "unset",
        &[
            (
                "Cargo.toml",
                "[workspace]\n\n[workspace.package]\nversion = \"1.0.0\"\n",
            ),
            ("tape-drive/Cargo.toml", MEMBER),
        ],
    );
    let error = read_cargo_package_info(&root.join("tape-drive/Cargo.toml")).unwrap_err();
    assert_eq!(error.key(), Some("package.repository"));
    assert!(error.to_string().contains("has no `repository`"), "{error}");
    fs::remove_dir_all(root).unwrap();
}
