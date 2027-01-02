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
//! - Each main-bus configuration (`[audio] layouts` or `configs`) is a plugin of its own,
//!   since LV2 ports are fixed: the first keeps the plain URI, the others add a fragment
//!   (`#mono`, `#5.1`, `#mono-to-stereo`). `[lv2] variants` narrows the others.

use serde::Deserialize;

use crate::layouts::{LayoutKindSpec, LayoutSpec};
use crate::nova_schema::{NovaManifest, PluginKind};
use crate::{Result, invalid};

/// plugin.toml `[lv2]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lv2Section {
    /// `variants`: which main-bus configurations besides the first are built as plugins
    /// of their own, by [`Lv2Variant::suffix`]. Absent: every one; `[]`: the first only.
    #[serde(default)]
    pub variants: Option<Vec<String>>,
}

/// A main-bus configuration built as an LV2 plugin of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lv2Variant {
    /// The main input's layout; `None` without one (instruments, note effects).
    pub input: Option<&'static LayoutSpec>,
    /// The main output's layout; `None` for note effects, which have no audio.
    pub output: Option<&'static LayoutSpec>,
    /// Whether this is the first configuration, the plugin's plain URI.
    pub main: bool,
}

impl Lv2Variant {
    /// The URI fragment: the layout's name (`mono`, `5.1`), or `<input>-to-<output>` when
    /// they differ; empty for the main one. Never changes once released.
    pub fn suffix(&self) -> String {
        if self.main {
            return String::new();
        }
        match (self.input, self.output) {
            (Some(input), Some(output)) if input.name != output.name => {
                format!("{}-to-{}", input.name, output.name)
            }
            (_, Some(layout)) | (Some(layout), None) => layout.name.to_string(),
            (None, None) => String::new(),
        }
    }

    /// The plugin URI: `base`, with `#<suffix>` for all but the main one.
    pub fn uri(&self, base: &str) -> String {
        let suffix = self.suffix();
        if suffix.is_empty() {
            base.to_string()
        } else {
            format!("{base}#{suffix}")
        }
    }

    /// What hosts show after the plugin's name (`Mono`, `5.1`, `Mono to Stereo`); empty
    /// for the main one.
    pub fn label(&self) -> String {
        if self.main {
            return String::new();
        }
        match (self.input, self.output) {
            (Some(input), Some(output)) if input.name != output.name => {
                format!("{} to {}", layout_label(input), layout_label(output))
            }
            (_, Some(layout)) | (Some(layout), None) => layout_label(layout),
            (None, None) => String::new(),
        }
    }
}

/// A layout's name as hosts show it: `Mono`, `LCR`, `5.1`, `Ambisonic 1`, `Discrete 4`.
fn layout_label(layout: &LayoutSpec) -> String {
    match (layout.kind, layout.name) {
        (LayoutKindSpec::Ambisonic(order), _) => format!("Ambisonic {order}"),
        (LayoutKindSpec::Discrete, _) => format!("Discrete {}", layout.channels),
        (_, "lcr" | "lcrs") => layout.name.to_ascii_uppercase(),
        (_, name) => {
            let mut chars = name.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        }
    }
}

/// The plugin's LV2 variants: every main-bus configuration, the first as the main one,
/// the others as `[lv2] variants` selects. A note effect, which has no audio, has one.
///
/// # Errors
///
/// [`Error::Invalid`](crate::Error::Invalid) when `[audio]` doesn't resolve, or `[lv2]
/// variants` names a configuration that isn't declared or names one twice.
pub fn variants(manifest: &NovaManifest) -> Result<Vec<Lv2Variant>> {
    let kind = manifest.plugin.kind;
    if kind == PluginKind::NoteEffect {
        return Ok(vec![Lv2Variant {
            input: None,
            output: None,
            main: true,
        }]);
    }
    let all: Vec<Lv2Variant> = manifest
        .audio
        .io_config_specs(kind == PluginKind::Effect)?
        .into_iter()
        .enumerate()
        .map(|(index, (input, output))| Lv2Variant {
            input,
            output: Some(output),
            main: index == 0,
        })
        .collect();
    let Some(chosen) = &manifest.lv2.variants else {
        return Ok(all);
    };
    let known: Vec<String> = all
        .iter()
        .map(|variant| {
            Lv2Variant {
                main: false,
                ..*variant
            }
            .suffix()
        })
        .collect();
    for (index, name) in chosen.iter().enumerate() {
        if !known.contains(name) {
            return Err(invalid(
                "lv2.variants",
                format_args!(
                    "{name:?} isn't a declared layout (one of {})",
                    known.join(", ")
                ),
            ));
        }
        if chosen[..index].contains(name) {
            return Err(invalid(
                "lv2.variants",
                format_args!("{name:?} is listed twice"),
            ));
        }
    }
    Ok(all
        .into_iter()
        .zip(known)
        .filter(|(variant, name)| variant.main || chosen.contains(name))
        .map(|(variant, _)| variant)
        .collect())
}

/// The URI of a plugin whose plugin.toml sets no `[ids] lv2_uri`.
pub fn derived_uri(plugin_id: &str) -> String {
    nova_lv2_sys::names::derived_uri(plugin_id)
}

/// The bundle and binary file name (without extension) for a plugin or bundle called
/// `name`.
pub fn slug(name: &str) -> String {
    nova_lv2_sys::names::slug(name)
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
