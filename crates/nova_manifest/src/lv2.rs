//! LV2 names: the plugin URI hosts save sessions and presets under, and the bundle's file
//! name.
//!
//! - The URI is plugin.toml `[ids] lv2_uri`, else one derived from `[plugin] id`:
//!   `com.vendor.delay` becomes `https://vendor.com/plugins/delay` (the first two labels
//!   reversed are the domain, the rest the path). Either must never change after release.
//! - The bundle is `<slug>.lv2` with the binary `<slug>.so` (`.dylib`, `.dll`) inside: the
//!   plugin's name in lower case with runs of anything but ASCII letters and digits as one
//!   `-` (`Nova Gain` becomes `nova-gain`), or plugin.toml `[build] lv2_bundle`. Hosts show
//!   the plugin's name, not the bundle's, and LV2 file names are simplest without spaces.

use crate::{Result, invalid};

/// The URI of a plugin whose plugin.toml sets no `[ids] lv2_uri`.
pub fn derived_uri(plugin_id: &str) -> String {
    nova_lv2_sys::names::derived_uri(plugin_id)
}

/// The bundle and binary file name (without extension) for a plugin or bundle called
/// `name`.
pub fn slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "plugin".to_string()
    } else {
        slug
    }
}

/// Checks an `[ids] lv2_uri`: an absolute URI (a scheme, then more), with nothing Turtle
/// would need escaped and no fragment, since Nova adds its own (`#ui`, `#state`).
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) naming `key`.
pub fn check_uri(key: &str, uri: &str) -> Result<()> {
    let Some((scheme, rest)) = uri.split_once(':') else {
        return Err(invalid(
            key,
            "must be an absolute URI (https://vendor.com/plugins/name)",
        ));
    };
    let scheme_ok = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok || rest.is_empty() {
        return Err(invalid(
            key,
            "must be an absolute URI (https://vendor.com/plugins/name)",
        ));
    }
    if let Some(bad) = uri
        .chars()
        .find(|c| c.is_whitespace() || c.is_control() || "<>\"{}|\\^`#".contains(*c))
    {
        return Err(invalid(key, format_args!("must not contain {bad:?}")));
    }
    Ok(())
}

/// Checks a `[build] lv2_bundle`: ASCII letters, digits, `-`, `_` and `.`, not starting
/// with `.`.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) naming `key`.
pub fn check_bundle_name(key: &str, name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(invalid(
            key,
            "must be ASCII letters, digits, '-', '_' and '.', not starting with '.'",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reverse_dns_id_becomes_a_web_address_under_the_vendors_domain() {
        assert_eq!(
            derived_uri("com.vendor.delay"),
            "https://vendor.com/plugins/delay"
        );
        assert_eq!(
            derived_uri("com.Freqlab.nova.gain"),
            "https://freqlab.com/plugins/nova/gain"
        );
        assert_eq!(
            derived_uri("com.vendor"),
            "https://vendor.com/plugins/vendor"
        );
        assert!(check_uri("ids.lv2_uri", &derived_uri("io.x.my-plugin")).is_ok());
    }

    #[test]
    fn names_become_lower_case_file_names_without_spaces() {
        assert_eq!(slug("Nova Gain"), "nova-gain");
        assert_eq!(slug("  Über Delay (2)!"), "ber-delay-2");
        assert_eq!(slug("***"), "plugin");
        assert!(check_bundle_name("build.lv2_bundle", "nova-gain_2.x").is_ok());
        for bad in ["", ".hidden", "with space", "a/b"] {
            assert!(check_bundle_name("build.lv2_bundle", bad).is_err(), "{bad}");
        }
    }

    fn product(extra_ids: &str, build: &str) -> crate::Result<crate::PluginManifest> {
        let text = format!(
            "schema = 1\n[plugin]\nid = \"com.test.my-delay\"\nname = \"My Delay\"\nvendor = \"Test\"\nkind = \"effect\"\n[ids]\nau_manufacturer = \"Test\"\nau_subtype = \"TsDl\"\nvst3_component = \"1f6c4e1e-0000-4000-8000-000000000001\"\n{extra_ids}\n[build]\n{build}\n"
        );
        crate::NovaManifest::parse(&text)?.to_plugin_manifest()
    }

    #[test]
    fn plugin_toml_names_the_uri_and_bundle_or_they_are_derived() {
        let derived = product("", "").unwrap();
        assert_eq!(derived.lv2_bundle_name, "my-delay");
        assert_eq!(
            derived.plugins[0].lv2_uri,
            "https://test.com/plugins/my-delay"
        );
        assert!(derived.plugins[0].lv2_uri_derived);
        assert!(
            derived
                .formats
                .iter()
                .any(|f| f.format == crate::PluginFormat::Lv2)
        );
        let named = product("lv2_uri = \"urn:test:delay\"", "lv2_bundle = \"delay_v2\"").unwrap();
        assert_eq!(named.lv2_bundle_name, "delay_v2");
        assert_eq!(named.plugins[0].lv2_uri, "urn:test:delay");
        assert!(!named.plugins[0].lv2_uri_derived);
        for (ids, build) in [
            ("lv2_uri = \"delay\"", ""),
            ("lv2_uri = \"https://test.com/a#b\"", ""),
            ("", "lv2_bundle = \"my delay\""),
        ] {
            let error = product(ids, build).unwrap_err().to_string();
            assert!(error.contains("lv2"), "{error}");
        }
    }

    #[test]
    fn a_uri_is_absolute_with_nothing_to_escape_and_no_fragment() {
        for good in ["https://vendor.com/plugins/delay", "urn:vendor:delay"] {
            assert!(check_uri("ids.lv2_uri", good).is_ok(), "{good}");
        }
        for bad in [
            "vendor.com/delay",
            "https://vendor.com/a b",
            "https://vendor.com/x#y",
            "1x:y",
            "https:",
        ] {
            assert!(check_uri("ids.lv2_uri", bad).is_err(), "{bad}");
        }
    }
}
