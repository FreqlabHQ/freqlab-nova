//! `RESOURCES`: where the plugin's shipped files are (plugin.toml `[resources]`).

use std::fmt::Write as _;
use std::path::Path;

use nova_manifest::CrateManifest;

/// `nova_generated::RESOURCES` for the crate whose plugin.toml is in `crate_dir`: the vendor
/// and name the shared folder is installed under, and for debug builds only the project's
/// own folders, so a release build carries no path of the machine that built it.
pub(crate) fn generate_resources(crate_dir: &Path, manifest: &CrateManifest) -> String {
    let vendor = &manifest.first().plugin.vendor;
    let name = match manifest {
        CrateManifest::Single(single) => &single.plugin.name,
        CrateManifest::Bundle { bundle, .. } => &bundle.name,
    };
    let resources = manifest.resources();
    let dev = |folder: &Option<String>| match folder {
        Some(folder) => format!(
            "Some({:?})",
            crate_dir.join(folder).to_string_lossy().as_ref()
        ),
        None => "None".to_string(),
    };
    let mut out = String::new();
    let _ = write!(
        out,
        "/// Where the plugin's shipped files are: plugin.toml `[resources]`.\n\
         #[cfg(not(target_family = \"wasm\"))]\n\
         pub static RESOURCES: crate::__nova_plugin::paths::Resources = \
         crate::__nova_plugin::paths::Resources::new({vendor:?}, {name:?}, RESOURCES_DEV.0, RESOURCES_DEV.1);\n\
         #[cfg(all(debug_assertions, not(target_family = \"wasm\")))]\n\
         const RESOURCES_DEV: (Option<&str>, Option<&str>) = ({bundled}, {shared});\n\
         #[cfg(all(not(debug_assertions), not(target_family = \"wasm\")))]\n\
         const RESOURCES_DEV: (Option<&str>, Option<&str>) = (None, None);\n",
        bundled = dev(&resources.bundled),
        shared = dev(&resources.shared),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crate_manifest(dir: &Path, resources: &str) -> CrateManifest {
        let toml = format!(
            "schema = 1\n[plugin]\nid = \"com.test.plugin\"\nname = \"Test Plugin\"\nvendor = \"Test Vendor\"\nkind = \"effect\"\n[ids]\nau_manufacturer = \"Test\"\nau_subtype = \"TsPl\"\nvst3_component = \"1f6c4e1e-0000-4000-8000-000000000001\"\n{resources}"
        );
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("plugin.toml");
        std::fs::write(&path, toml).unwrap();
        CrateManifest::read(&path).unwrap()
    }

    #[test]
    fn only_debug_builds_name_the_projects_folders() {
        let dir =
            std::env::temp_dir().join(format!("nova-codegen-resources-{}", std::process::id()));
        let manifest = crate_manifest(&dir, "[resources]\nbundled = \"assets\"\n");
        let rust = generate_resources(&dir, &manifest);
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(
            rust.contains(
                "Resources::new(\"Test Vendor\", \"Test Plugin\", RESOURCES_DEV.0, RESOURCES_DEV.1)"
            ),
            "{rust}"
        );
        let bundled = format!("{:?}", dir.join("assets").to_string_lossy().as_ref());
        let debug = format!(
            "#[cfg(all(debug_assertions, not(target_family = \"wasm\")))]\nconst RESOURCES_DEV: (Option<&str>, Option<&str>) = (Some({bundled}), None);"
        );
        assert!(rust.contains(&debug), "{rust}");
        let release = "#[cfg(all(not(debug_assertions), not(target_family = \"wasm\")))]\nconst RESOURCES_DEV: (Option<&str>, Option<&str>) = (None, None);";
        assert!(rust.contains(release), "{rust}");
        // The project's folder, as the generated string spells it (escaped on Windows).
        let escaped = format!("{:?}", dir.to_string_lossy().as_ref());
        let folder = &escaped[1..escaped.len() - 1];
        assert_eq!(rust.matches(folder).count(), 1, "{rust}");
    }
}
