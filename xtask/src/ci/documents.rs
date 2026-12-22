//! Tests that the repository's hand-written lists say what the tree says: ARCHITECTURE.md's
//! crates, the API page's crates, and which files in `docs/` are pages of the site.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::workspace::Workspace;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The markdown files directly in `folder` (relative to the root), by file name.
fn markdown_files(folder: &str) -> BTreeSet<String> {
    fs::read_dir(root().join(folder))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".md"))
        .collect()
}

/// ARCHITECTURE.md is the one list of crates: each has a row in its tables. Examples and
/// tools are listed under "Where things live" instead.
#[test]
fn architecture_md_lists_every_crate() {
    let workspace = Workspace::load(&root()).unwrap();
    let architecture = read("ARCHITECTURE.md");
    let listed: Vec<&str> = architecture
        .lines()
        .filter(|line| line.starts_with("| `"))
        .filter_map(|line| line.split('|').nth(1))
        .collect();
    let missing: Vec<&str> = workspace
        .crate_labels()
        .into_iter()
        .filter(|label| {
            !listed
                .iter()
                .any(|cell| cell.contains(&format!("`{label}`")))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "ARCHITECTURE.md has no row for {missing:?}"
    );
}

/// A crate with `[package.metadata.docs.rs]` is public. The site's API page has a row for
/// each of them and for nothing else, and every module of the `nova` facade is one.
#[test]
fn the_api_page_and_the_facade_name_the_public_crates() {
    let workspace = Workspace::load(&root()).unwrap();
    let public: BTreeSet<&str> = workspace.docs_rs().map(|(name, _)| name).collect();

    let page = read("site/pages/reference/api.mdx");
    let listed: BTreeSet<&str> = page
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("[\"")?.split('"').next())
        .filter(|name| !name.starts_with('@'))
        .collect();
    assert_eq!(
        listed, public,
        "api.mdx's crates differ from the crates with [package.metadata.docs.rs]"
    );

    let undocumented: Vec<&str> = workspace
        .nova_packages()
        .into_iter()
        .filter(|name| workspace.depends_on("nova", name) && !public.contains(name))
        .collect();
    assert!(
        undocumented.is_empty(),
        "modules of `nova` without [package.metadata.docs.rs]: {undocumented:?}"
    );
}

/// Every file in docs/ is a page of the site.
#[test]
fn files_in_docs_are_site_pages() {
    let routes = read("site/config/pages.mjs");
    let unrouted: Vec<String> = markdown_files("docs")
        .into_iter()
        .filter(|name| !routes.contains(&format!("\"{name}\": \"/")))
        .collect();
    assert!(
        unrouted.is_empty(),
        "not in site/config/pages.mjs: {unrouted:?}"
    );
}
