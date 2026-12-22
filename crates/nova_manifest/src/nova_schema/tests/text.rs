//! Text hosts show, and the identifiers the operating system reads.

use super::*;

/// The error for [`MINIMAL`] with `old` replaced by `new`, as (key, message).
fn error_with(old: &str, new: &str) -> (String, String) {
    assert!(MINIMAL.contains(old), "{old}");
    let error = NovaManifest::parse(&MINIMAL.replacen(old, new, 1)).unwrap_err();
    (
        error.key().unwrap_or_default().to_string(),
        error.to_string(),
    )
}

/// The error for [`MINIMAL`] followed by `extra`, as (key, message).
fn error_after(extra: &str) -> (String, String) {
    let error = NovaManifest::parse(&format!("{MINIMAL}\n{extra}")).unwrap_err();
    (
        error.key().unwrap_or_default().to_string(),
        error.to_string(),
    )
}

#[test]
fn the_plugin_id_is_reverse_dns_and_names_are_text() {
    for bad in [
        "id = \"delay\"",
        "id = \"com..delay\"",
        "id = \"com.you.my delay\"",
        "id = \"com.you.d\\\"x\"",
    ] {
        let (key, error) = error_with("id = \"com.test.delay\"", bad);
        assert_eq!(key, "plugin.id", "{bad}: {error}");
    }
    let (key, _) = error_with("vendor = \"Test\"", "vendor = \"a\\nb\"");
    assert_eq!(key, "plugin.vendor");
    // Quotes are fine in names.
    let text = MINIMAL.replacen("vendor = \"Test\"", "vendor = 'Dave \"Wave\" Audio'", 1);
    assert!(NovaManifest::parse(&text).is_ok());
}

#[test]
fn text_a_host_shows_holds_no_control_characters() {
    let plugin = "vendor = \"Test\"";
    for (field, key) in [
        ("description", "plugin.description"),
        ("url", "plugin.url"),
        ("manual_url", "plugin.manual_url"),
        ("support_url", "plugin.support_url"),
        ("copyright", "plugin.copyright"),
    ] {
        let (found, error) = error_with(plugin, &format!("{plugin}\n{field} = \"a\\nb\""));
        assert_eq!(found, key, "{error}");
        assert!(
            error.ends_with("\"a\\nb\" must not contain control characters"),
            "{error}"
        );
    }
    let cutoff = "key = \"cutoff\"";
    for (field, key) in [
        ("name = \"Cut\\toff\"", "param \"cutoff\" name"),
        ("short_name = \"C\\nt\"", "param \"cutoff\" short_name"),
        (
            "labels = { \"20\" = \"L\\now\" }",
            "param \"cutoff\" labels",
        ),
    ] {
        let (found, error) = error_with(cutoff, &format!("{cutoff}\n{field}"));
        assert_eq!(found, key, "{error}");
    }
    let (key, error) = error_with("unit = \"Hz\"", "unit = \"H\\u0000z\"");
    assert_eq!(key, "param \"cutoff\" unit", "{error}");
    let (key, error) = error_with(
        "choices = [\"Clean\", \"Warm\"]",
        "choices = [\"Clean\", \"Wa\\nrm\"]",
    );
    assert_eq!(key, "param \"mode\" choices");
    assert!(
        error.ends_with("\"Wa\\nrm\" must not contain control characters"),
        "{error}"
    );
    for (extra, key) in [
        (
            "[[group]]\nkey = \"osc\"\nname = \"O\\nsc\"\n",
            "group \"osc\" name",
        ),
        (
            "[[bus]]\nkey = \"sidechain\"\nname = \"Side\\tchain\"\ndirection = \"input\"\n",
            "bus \"sidechain\" name",
        ),
        (
            "[midi]\ninput = true\n[[keyswitch]]\nname = \"Stac\\ncato\"\nkey = 24\n",
            "keyswitch on key 24 name",
        ),
        (
            "[[note_name]]\nkey = 36\nname = \"Ki\\nck\"\n",
            "note_name on key 36 name",
        ),
    ] {
        let (found, error) = error_after(extra);
        assert_eq!(found, key, "{error}");
    }
}

#[test]
fn ordinary_text_is_accepted_everywhere() {
    let text = MINIMAL
        .replacen(
            "vendor = \"Test\"",
            "vendor = \"Test\"\ndescription = \"A “warm” delay – 100% analogue-ish\"\nurl = \"https://example.com/délai?a=1&b=2\"\ncopyright = \"© 2026 Test\"",
            1,
        )
        .replacen(
            "key = \"cutoff\"",
            "key = \"cutoff\"\nname = \"Cutoff (L/R)\"\nshort_name = \"Cut\"",
            1,
        );
    let extra = "[midi]\ninput = true\n[[group]]\nkey = \"osc\"\nname = \"Oscillator & Filter\"\n[[keyswitch]]\nname = \"Staccato\"\nshort_name = \"Staccato\"\nkey = 24\n[[note_name]]\nkey = 36\nname = \"Kick 1/2\"\n";
    NovaManifest::parse(&format!("{text}\n{extra}")).unwrap();
}

#[test]
fn a_group_name_holds_no_path_separator() {
    let (key, error) = error_after("[[group]]\nkey = \"osc\"\nname = \"Osc/Filter\"\n");
    assert_eq!(key, "group \"osc\"");
    assert!(
        error.ends_with("name \"Osc/Filter\" must not contain '/' (nest groups with `parent`)"),
        "{error}"
    );
}

#[test]
fn a_keyswitch_short_name_is_one_to_eight_characters() {
    let switch = |short: &str| {
        format!(
            "[midi]\ninput = true\n[[keyswitch]]\nname = \"Staccato\"\nshort_name = \"{short}\"\nkey = 24\n"
        )
    };
    // Characters, not bytes.
    for good in ["S", "Staccato", "Stäccatö"] {
        NovaManifest::parse(&format!("{MINIMAL}\n{}", switch(good))).unwrap();
    }
    let (key, error) = error_after(&switch("Staccatos"));
    assert_eq!(key, "keyswitch \"Staccato\" short_name");
    assert!(
        error.ends_with("\"Staccatos\" must be at most 8 characters"),
        "{error}"
    );
    let (key, error) = error_after(&switch(" "));
    assert_eq!(key, "keyswitch \"Staccato\" short_name");
    assert!(error.ends_with("must not be empty"), "{error}");
}
