//! The order hosts list parameters in, kept in `params.lock`.

use super::*;

/// The test manifest with `extra` parameters after its own.
fn with_params(extra: &[&str]) -> Vec<nova_manifest::nova_schema::ResolvedParam> {
    let mut text = MANIFEST.to_owned();
    for key in extra {
        text.push_str(&format!("[[param]]\nkey = \"{key}\"\nrange = [0.0, 1.0]\n"));
    }
    NovaManifest::parse(&text)
        .unwrap()
        .resolved_params()
        .unwrap()
}

fn keys(registry: &Registry) -> Vec<&str> {
    registry.order.iter().map(String::as_str).collect()
}

#[test]
fn a_new_plugin_records_its_declaration_order_and_new_keys_go_last() {
    // An effect's bypass comes after its declared parameters.
    let first = Registry::default().updated(&with_params(&[])).unwrap();
    assert_eq!(keys(&first), ["time", "mode", "bypass"]);
    let second = first.updated(&with_params(&["level", "aaa"])).unwrap();
    assert_eq!(keys(&second), ["time", "mode", "bypass", "level", "aaa"]);
    assert_eq!(
        second.order_ids(),
        ["time", "mode", "bypass", "level", "aaa"].map(param_id)
    );
}

#[test]
fn a_lock_without_an_order_starts_from_the_id_order_released_builds_listed() {
    let mut released = Registry::default();
    for key in ["time", "mode", "bypass"] {
        released.params.insert(key.into(), param_id(key));
    }
    let mut by_id = ["time", "mode", "bypass"];
    by_id.sort_by_key(|key| param_id(key));
    // Nothing new: the file stays as it was, with no order written.
    let same = released.updated(&with_params(&[])).unwrap();
    assert_eq!(keys(&same), by_id);
    assert!(!same.render().contains("order"), "{}", same.render());
    // A new key goes after the released ones, whatever its ID.
    let next = released.updated(&with_params(&["level"])).unwrap();
    assert_eq!(keys(&next), [by_id[0], by_id[1], by_id[2], "level"]);
}

#[test]
fn a_retired_key_keeps_its_place() {
    let first = Registry::default()
        .updated(&with_params(&["level"]))
        .unwrap();
    let without_mode = with_params(&["level"])
        .into_iter()
        .filter(|param| param.key != "mode")
        .collect::<Vec<_>>();
    let next = first.updated(&without_mode).unwrap();
    assert!(next.retired.contains_key("mode"));
    assert_eq!(keys(&next), ["time", "mode", "level", "bypass"]);
    assert_eq!(
        next.order_ids(),
        ["time", "mode", "level", "bypass"].map(param_id)
    );
    // And the file says so, read back the same.
    let read_back = Registry::parse(&next.render()).unwrap();
    assert_eq!(read_back, next);
}

#[test]
fn an_edited_order_is_refused() {
    let first = Registry::default().updated(&with_params(&[])).unwrap();
    let mut twice = first.clone();
    twice.order.push("time".into());
    let error = twice.updated(&with_params(&[])).unwrap_err().to_string();
    assert!(error.contains("twice"), "{error}");
    let mut unknown = first;
    unknown.order.insert(0, "gone".into());
    let error = unknown.updated(&with_params(&[])).unwrap_err().to_string();
    assert!(error.contains("neither"), "{error}");
}

#[test]
fn the_bindings_carry_the_order() {
    let manifest = NovaManifest::parse(MANIFEST).unwrap();
    let params = manifest.resolved_params().unwrap();
    let order = [param_id("mode"), param_id("time")];
    let rust = generate_rust(&manifest, &params, &[], "nova_generated", &order).unwrap();
    assert!(rust.contains(&format!(
        "pub static PARAM_ORDER: &[u32] = &[0x{:08x}, 0x{:08x}];",
        order[0], order[1]
    )));
    assert!(rust.contains("param_order: PARAM_ORDER,"));
}
