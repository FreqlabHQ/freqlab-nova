//! Parameter IDs: host IDs, key hashes and the IDs a ported plugin keeps.

use super::*;

#[test]
fn host_ids_keep_a_ported_plugins_parameter_ids() {
    let params = with_param("key = \"gain\"\nrange = [0.0, 1.0]\nhost_id = 7").unwrap();
    assert_eq!(params[0].id, 7);
    assert!(
        with_param("key = \"gain\"\nrange = [0.0, 1.0]\nhost_id = 0x80000000")
            .unwrap_err()
            .contains("0x7fffffff")
    );
    // Two parameters with one ID are refused.
    let header = MINIMAL.split("[[group]]").next().unwrap();
    let text = format!(
        "{header}[[param]]\nkey = \"a\"\nrange = [0.0, 1.0]\nhost_id = 5\n[[param]]\nkey = \"b\"\nrange = [0.0, 1.0]\nhost_id = 5\n"
    );
    let error = NovaManifest::parse(&text).unwrap_err();
    assert_eq!(error.key(), Some("param \"b\""));
    assert!(error.to_string().contains("same host ID"), "{error}");
}

#[test]
fn a_host_id_settles_a_key_hash_collision() {
    // "dsbjm" and "hraba" hash to one host ID.
    assert_eq!(param_id("dsbjm"), param_id("hraba"));
    let header = MINIMAL.split("[[group]]").next().unwrap();
    let param = |key: &str, host_id: &str| {
        format!("[[param]]\nkey = \"{key}\"\nrange = [0.0, 1.0]\n{host_id}")
    };
    let colliding = format!("{header}{}\n{}\n", param("dsbjm", ""), param("hraba", ""));
    let error = NovaManifest::parse(&colliding).unwrap_err();
    assert_eq!(error.key(), Some("param \"hraba\""));
    assert!(error.to_string().contains("same host ID"), "{error}");
    let settled = format!(
        "{header}{}\n{}\n",
        param("dsbjm", ""),
        param("hraba", "host_id = 5\n")
    );
    let params = NovaManifest::parse(&settled)
        .unwrap()
        .resolved_params()
        .unwrap();
    assert_eq!(params[1].id, 5);
}

#[test]
fn ids_are_checked_when_plugin_toml_is_read_with_its_own_key_names() {
    let cases = [
        (
            "au_subtype = \"TsDl\"",
            "au_subtype = \"TsD\"",
            "ids.au_subtype",
        ),
        (
            "au_manufacturer = \"Test\"",
            "au_manufacturer = \"Tests\"",
            "ids.au_manufacturer",
        ),
        ("au_subtype = \"TsDl\"\n", "", "ids.au_subtype: is required"),
        (
            "vst3_component = \"1f6c4e1e-0000-4000-8000-000000000001\"",
            "vst3_component = \"nope\"",
            "ids.vst3_component",
        ),
    ];
    for (from, to, expected) in cases {
        let text = MINIMAL.replacen(from, to, 1);
        let error = NovaManifest::parse(&text).unwrap_err().to_string();
        assert!(error.contains(expected), "{to:?}: {error}");
    }
    let aax = MINIMAL.replacen(
        "kind = \"effect\"",
        "kind = \"effect\"\nformats = [\"clap\", \"aax\"]",
        1,
    );
    let error = NovaManifest::parse(&aax).unwrap_err().to_string();
    assert!(error.contains("ids.aax_manufacturer"), "{error}");
}

#[test]
fn vst3_old_ids_reach_the_param_specs_and_are_checked() {
    let replaces = MINIMAL.replace(
        "[ids]\n",
        "[ids]\nvst3_replaces = [\"00000000-1111-2222-3333-444444444444\"]\n",
    );
    let text = replaces.replace(
        "default = 2000.0\n",
        "default = 2000.0\nvst3_old_ids = [3, 7]\n",
    );
    let manifest = NovaManifest::parse(&text).unwrap();
    let specs = manifest.resolved_params().unwrap();
    let cutoff = specs.iter().find(|spec| spec.key == "cutoff").unwrap();
    assert_eq!(cutoff.vst3_old_ids, [3, 7]);
    // Without plugins to replace, old IDs mean nothing.
    let alone = MINIMAL.replace(
        "default = 2000.0\n",
        "default = 2000.0\nvst3_old_ids = [3]\n",
    );
    assert!(NovaManifest::parse(&alone).is_err());
    // One old ID moves to one parameter.
    let twice =
        format!("{text}\n[[param]]\nkey = \"other\"\nrange = [0.0, 1.0]\nvst3_old_ids = [7]\n");
    assert!(NovaManifest::parse(&twice).is_err());
}
