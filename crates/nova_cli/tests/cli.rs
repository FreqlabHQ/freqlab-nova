//! The `nova` binary: JSON envelopes, error codes and `nova new` for every template.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn nova(args: &[&str], cwd: &Path) -> (Value, i32) {
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("nova runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value = serde_json::from_str(&stdout)
        .unwrap_or_else(|error| panic!("stdout is one JSON document ({error}):\n{stdout}"));
    (value, output.status.code().unwrap_or(-1))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nova-cli-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn errors_lists_every_code_in_the_envelope() {
    let (value, status) = nova(&["--json", "errors"], Path::new("."));
    assert_eq!(status, 0);
    assert_eq!(value["schema"], "nova-cli/1");
    assert_eq!(value["ok"], true);
    let codes = value["result"]["codes"].as_array().unwrap();
    assert!(
        codes
            .iter()
            .any(|code| code["code"] == "validation_failed" && code["exit"] == 11)
    );
}

#[test]
fn a_result_that_cannot_be_written_is_an_io_error_not_a_silent_success() {
    // The child of a `--json` run, told to write where nothing can be written.
    let nowhere = scratch("no-result").join("missing").join("result.json");
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--result-file")
        .arg(&nowhere)
        .arg("errors")
        .output()
        .expect("nova runs");
    assert_eq!(output.status.code(), Some(30), "the io status");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("error[io]: cannot write the result to"),
        "{stderr}"
    );
    assert!(!nowhere.exists());
}

#[test]
fn outside_a_project_is_project_not_found() {
    let dir = scratch("outside");
    let (value, status) = nova(&["--json", "build"], &dir);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "project_not_found");
    assert_eq!(status, 4);
}

#[test]
fn bad_arguments_are_a_usage_error() {
    let (value, status) = nova(&["--json", "new"], Path::new("."));
    assert_eq!(value["error"]["code"], "usage");
    assert_eq!(status, 2);
}

#[test]
fn new_makes_every_kind_and_editor_and_refuses_to_overwrite() {
    let dir = scratch("new");
    for kind in ["effect", "instrument"] {
        for ui in ["dom", "r3f-hybrid", "r3f-full"] {
            let name = format!("{kind}-{ui}");
            let (value, status) = nova(
                &[
                    "--json",
                    "new",
                    &name,
                    "--kind",
                    kind,
                    "--ui",
                    ui,
                    "--vendor",
                    "Test Co",
                    "--no-install",
                ],
                &dir,
            );
            assert_eq!(status, 0, "{value}");
            let project = dir.join(&name);
            for file in [
                "Cargo.toml",
                "pnpm-workspace.yaml",
                ".gitignore",
                "src-plugin/plugin.toml",
                "src-plugin/params.lock",
                "src-plugin/src/lib.rs",
                "src-gui/package.json",
                "src-gui/src/App.tsx",
                "src-gui/src/nova.generated.ts",
            ] {
                assert!(project.join(file).exists(), "{name}: {file}");
            }
            let manifest = std::fs::read_to_string(project.join("src-plugin/plugin.toml")).unwrap();
            assert!(manifest.contains(&format!("kind = \"{kind}\"")));
            assert!(manifest.contains(&format!("option = \"{ui}\"")));
            assert!(!manifest.contains("{{"), "every placeholder filled");
            assert_eq!(
                value["result"]["project"]["id"],
                format!("com.testco.{name}")
            );
        }
    }
    let (value, status) = nova(&["--json", "new", "effect-dom", "--no-install"], &dir);
    assert_eq!(value["error"]["code"], "target_exists");
    assert_eq!(status, 6);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn new_escapes_values_and_a_refused_id_leaves_nothing_behind() {
    let dir = scratch("new-escape");
    let (value, status) = nova(
        &["--json", "new", "wave", "--id", "not an id", "--no-install"],
        &dir,
    );
    assert_eq!(value["error"]["code"], "usage", "{value}");
    assert_eq!(status, 2);
    assert!(!dir.join("wave").exists(), "nothing left behind");
    // Quotes and backslashes in the vendor land escaped in every file.
    let (value, status) = nova(
        &[
            "--json",
            "new",
            "wave",
            "--vendor",
            r#"Dave "Wave" \ Audio"#,
            "--no-install",
        ],
        &dir,
    );
    assert_eq!(status, 0, "{value}");
    let manifest = std::fs::read_to_string(dir.join("wave/src-plugin/plugin.toml")).unwrap();
    assert!(
        manifest.contains(r#"vendor = "Dave \"Wave\" \\ Audio""#),
        "{manifest}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The JSON shapes agents read from inspect, codegen and doctor (no build needed).
#[test]
fn inspect_codegen_and_doctor_json_shapes() {
    let dir = scratch("shapes");
    let (value, status) = nova(&["--json", "new", "shape-fx", "--no-install"], &dir);
    assert_eq!(status, 0, "{value}");
    let project = dir.join("shape-fx");

    let (value, status) = nova(&["--json", "inspect"], &project);
    assert_eq!(status, 0, "{value}");
    assert_eq!(value["command"], "inspect");
    let result = &value["result"];
    let params = result["params"].as_array().expect("params");
    assert!(params.iter().any(|param| param["key"] == "bypass"));
    for param in params {
        for field in ["key", "id", "name", "kind", "range", "default"] {
            assert!(!param[field].is_null(), "param.{field}: {param}");
        }
    }

    let (value, status) = nova(&["--json", "codegen"], &project);
    assert_eq!(status, 0, "{value}");
    let result = &value["result"];
    assert!(
        result["changed"].is_array() && result["warnings"].is_array(),
        "{value}"
    );
    assert!(result["summary"].is_string());

    // Retire a parameter: codegen --all reports it per package.
    let plugin_toml = project.join("src-plugin/plugin.toml");
    let text = std::fs::read_to_string(&plugin_toml).unwrap();
    let first = params[0]["key"].as_str().unwrap().to_string();
    let block_start = text.find(&format!("key = \"{first}\"")).unwrap();
    let param_start = text[..block_start].rfind("[[param]]").unwrap();
    let param_end = text[block_start..]
        .find("\n[")
        .map_or(text.len(), |end| block_start + end + 1);
    let edited = format!("{}{}", &text[..param_start], &text[param_end..]);
    std::fs::write(&plugin_toml, edited).unwrap();
    let (value, status) = nova(&["--json", "codegen", "--all"], &project);
    assert_eq!(status, 0, "{value}");
    let warnings = value["result"]["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|warning| warning["code"] == "param_retired"
                && warning["key"] == first.as_str()
                && warning["package"] == "shape_fx"),
        "{value}"
    );
    assert!(value["result"]["packages"]["shape_fx"].is_object());

    // doctor: ok or tool_missing, with the checks either way.
    let (value, status) = nova(&["--json", "doctor"], &project);
    assert!(status == 0 || status == 7, "{value}");
    assert!(value["result"]["checks"].is_array(), "{value}");
    if status == 7 {
        assert_eq!(value["error"]["code"], "tool_missing");
        assert!(!value["error"]["message"].as_str().unwrap().contains('['));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A crate with a `[bundle]` of plugins (examples/pair): inspect shows each plugin with
/// its module name, and codegen checks every plugin's files.
#[test]
fn inspect_and_codegen_read_every_plugin_of_a_bundle() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let (value, status) = nova(&["--json", "inspect", "-p", "nova_pair"], &root);
    assert_eq!(status, 0, "{value}");
    let result = &value["result"];
    assert_eq!(result["bundle"]["name"], "Nova Pair");
    let plugins = result["plugins"].as_array().expect("plugins");
    let modules: Vec<&str> = plugins
        .iter()
        .map(|plugin| plugin["module"].as_str().unwrap())
        .collect();
    assert_eq!(modules, ["trim", "balance"]);
    assert_eq!(plugins[1]["plugin"]["id"], "com.freqlab.nova-pair.balance");
    assert!(
        plugins[1]["params"]
            .as_array()
            .unwrap()
            .iter()
            .any(|param| param["key"] == "balance")
    );

    let (value, status) = nova(&["--json", "codegen", "-p", "nova_pair"], &root);
    assert_eq!(status, 0, "{value}");
    assert_eq!(value["result"]["changed"], serde_json::json!([]), "{value}");
}
