//! Validation of a [`PluginManifest`]: the checks that span plugins (a bundle's plugins
//! share one factory, so their IDs must differ) and a second line behind
//! [`NovaManifest`](crate::NovaManifest)'s own for a manifest built by hand.
//!
//! Errors name the plugin.toml key each field comes from, not the field.

use std::collections::HashSet;

use crate::{
    PluginFormat, PluginManifest, PluginProduct, Result, aax, aax_category_bits,
    aax_stem_format_value, check_au_manufacturer, check_four_ascii, clap_feature_variant,
    file_name, invalid, vst3_class_id, vst3_component_id_bytes,
};

fn required(key: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        Err(invalid(key, "must not be empty"))
    } else {
        Ok(())
    }
}

impl PluginManifest {
    /// Checks that descriptors and bundles can be built from this metadata.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid), with the plugin.toml key at fault, when: the
    /// vendor, description, copyright, a plugin ID or a VST3 subcategory string is empty; the
    /// bundle identifier isn't reverse-DNS; the bundle name or a standalone name isn't a file
    /// name; an AU or AAX code isn't four printable ASCII characters, or the AU manufacturer
    /// code has no upper-case letter; `formats` is empty or lists one twice; there are no
    /// plugins; a CLAP feature, VST3 component ID, replaced class ID, AAX category, stem
    /// layout or meter kind isn't recognised; AAX is listed without its manufacturer, product, categories or plugin IDs; `[resources] shared` is
    /// set and the vendor isn't a file name; or two plugins share an ID, a standalone name,
    /// an AU type and subtype, a VST3 component ID, or an AAX product and plugin ID.
    pub fn validate(&self) -> Result<()> {
        // A bundle's name and identifier come from `[bundle]`, one plugin's from `[plugin]`.
        let is_bundle = self.plugins.iter().any(|plugin| plugin.module.is_some());
        let (name_key, id_key) = if is_bundle {
            ("[bundle] name", "[bundle] id")
        } else {
            ("plugin.name", "plugin.id")
        };
        required("plugin.vendor", &self.company_name)?;
        check_au_manufacturer("ids.au_manufacturer", &self.auv2_manufacturer_code)?;
        file_name::check(name_key, &self.bundle_name)?;
        crate::text::check_reverse_dns(id_key, &self.bundle_identifier)?;
        // The shared content folder and the apps' folder are `<vendor>/<name>`.
        if self.resources.shared.is_some() || self.ship_standalone {
            file_name::check("plugin.vendor", &self.company_name)?;
        }
        // URLs may be empty: plugin.toml's `url` is optional, and an empty
        // descriptor URL is valid in CLAP, VST3 and AU (a placeholder would ship).
        required("plugin.description", &self.description)?;
        required("plugin.copyright", &self.copyright)?;
        if self.formats.is_empty() {
            return Err(invalid("plugin.formats", "must not be empty"));
        }
        let mut formats = HashSet::new();
        for definition in &self.formats {
            if !formats.insert(definition.format) {
                return Err(invalid(
                    "plugin.formats",
                    format_args!("lists {} twice", definition.format.display()),
                ));
            }
        }
        let supports_aax = formats.contains(&PluginFormat::Aax);
        if supports_aax {
            let Some(aax_manufacturer_id) = self.aax_manufacturer_id.as_ref() else {
                return Err(invalid(
                    "ids.aax_manufacturer",
                    "is required when formats lists aax",
                ));
            };
            check_four_ascii("ids.aax_manufacturer", aax_manufacturer_id)?;
        }
        if self.plugins.is_empty() {
            return Err(invalid("[bundle] plugins", "must list at least one plugin"));
        }
        let mut plugin_ids = HashSet::new();
        let mut standalone_names = HashSet::new();
        let mut auv2_ids = HashSet::new();
        let mut vst3_ids = HashSet::new();
        let mut aax_ids = HashSet::new();
        let mut lv2_uris = HashSet::new();
        crate::lv2::check_bundle_name("build.lv2_bundle", &self.lv2_bundle_name)?;
        for plugin in &self.plugins {
            plugin.validate(supports_aax)?;
            // One factory lists every plugin of a bundle, so what identifies a plugin to a
            // host must differ between them.
            let shared = |key: &str, value: &dyn std::fmt::Display| {
                invalid(key, format_args!("two plugins have {value}"))
            };
            if !plugin_ids.insert(plugin.plugin_id.as_str()) {
                return Err(shared("plugin.id", &plugin.plugin_id));
            }
            if !standalone_names.insert(plugin.standalone_name.as_str()) {
                return Err(shared(
                    "plugin.name",
                    &format_args!("the standalone name {:?}", plugin.standalone_name),
                ));
            }
            if !auv2_ids.insert((plugin.auv2_type.as_str(), plugin.auv2_subtype.as_str())) {
                return Err(shared(
                    "ids.au_subtype",
                    &format_args!(
                        "the AU type and subtype {}/{}",
                        plugin.auv2_type, plugin.auv2_subtype
                    ),
                ));
            }
            if !vst3_ids.insert(vst3_component_id_bytes(&plugin.vst3_component_id)?) {
                return Err(shared("ids.vst3_component", &plugin.vst3_component_id));
            }
            crate::lv2::check_uri("ids.lv2_uri", &plugin.lv2_uri)?;
            if !lv2_uris.insert(plugin.lv2_uri.as_str()) {
                return Err(shared("ids.lv2_uri", &plugin.lv2_uri));
            }
            // Pro Tools tells AAX plugins apart by manufacturer, product and plugin ID, and
            // the manufacturer is the bundle's.
            if supports_aax {
                let product = plugin.aax_product_id.as_deref().unwrap_or_default();
                for stem in &plugin.aax_stem_configs {
                    if !aax_ids.insert((product, stem.plugin_id.as_str())) {
                        return Err(shared(
                            "ids.aax_plugin_ids",
                            &format_args!(
                                "the AAX product and plugin ID {product}/{}",
                                stem.plugin_id
                            ),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

impl PluginProduct {
    /// One plugin's own fields.
    fn validate(&self, supports_aax: bool) -> Result<()> {
        required("plugin.id", &self.plugin_id)?;
        required("plugin.name", &self.plugin_name)?;
        if self.clap_features.is_empty() {
            return Err(invalid("plugin.clap_features", "must not be empty"));
        }
        for feature in &self.clap_features {
            if clap_feature_variant(feature).is_none() {
                return Err(invalid(
                    "plugin.clap_features",
                    format_args!("{feature:?} isn't a CLAP feature"),
                ));
            }
        }
        required("plugin.vst3_subcategories", &self.vst3_subcategories)?;
        if vst3_component_id_bytes(&self.vst3_component_id).is_err() {
            return Err(invalid(
                "ids.vst3_component",
                format_args!("must be a UUID (got {:?})", self.vst3_component_id),
            ));
        }
        for old in &self.vst3_replaces {
            if vst3_class_id(old).is_err() {
                return Err(invalid(
                    "ids.vst3_replaces",
                    format_args!("{old:?} isn't a VST3 class ID (32 hex digits)"),
                ));
            }
        }
        // `<plugin.name> Standalone`, the standalone app's file name.
        file_name::check("plugin.name", &self.standalone_name)?;
        // The AU type follows from `plugin.kind` and `[midi] input`.
        check_four_ascii("plugin.kind", &self.auv2_type)?;
        check_four_ascii("ids.au_subtype", &self.auv2_subtype)?;
        if supports_aax {
            self.validate_aax()?;
        }
        // Each is a file name in the bundle's Resources folder, nothing more.
        for (key, file) in [
            ("plugin.aax_page_table", &self.aax_page_table),
            ("plugin.vst3_snapshot", &self.vst3_snapshot),
            ("plugin.icon", &self.icon),
        ] {
            if let Some(file) = file {
                file_name::check(key, file)?;
            }
        }
        for (key, file) in [
            ("plugin.vst3_snapshot", &self.vst3_snapshot),
            ("plugin.icon", &self.icon),
        ] {
            if let Some(file) = file
                && !file.to_ascii_lowercase().ends_with(".png")
            {
                return Err(invalid(key, format_args!("{file:?} must be a PNG")));
            }
        }
        let mut aax_plugin_ids = HashSet::new();
        for stem_config in &self.aax_stem_configs {
            required("ids.aax_plugin_ids", &stem_config.name)?;
            aax_stem_format_value(&stem_config.input)?;
            aax_stem_format_value(&stem_config.output)?;
            check_four_ascii("ids.aax_plugin_ids", &stem_config.plugin_id)?;
            if !aax_plugin_ids.insert(stem_config.plugin_id.as_str()) {
                return Err(invalid(
                    "ids.aax_plugin_ids",
                    format_args!("{:?} is used twice", stem_config.plugin_id),
                ));
            }
        }
        for meter in &self.aax_meters {
            aax::aax_meter_type(&meter.kind)?;
            if meter.name.is_empty() {
                return Err(invalid("param", "a meter's name must not be empty"));
            }
        }
        Ok(())
    }

    /// What a plugin built as AAX must also have.
    fn validate_aax(&self) -> Result<()> {
        let Some(aax_categories) = self.aax_categories.as_ref() else {
            return Err(invalid(
                "plugin.aax_categories",
                "is required when formats lists aax",
            ));
        };
        if aax_categories.is_empty() {
            return Err(invalid("plugin.aax_categories", "must not be empty"));
        }
        for category in aax_categories {
            aax_category_bits(category)?;
        }
        let Some(aax_product_id) = self.aax_product_id.as_ref() else {
            return Err(invalid(
                "ids.aax_product",
                "is required when formats lists aax",
            ));
        };
        check_four_ascii("ids.aax_product", aax_product_id)?;
        if self.aax_stem_configs.is_empty() {
            return Err(invalid(
                "ids.aax_plugin_ids",
                "is required when formats lists aax",
            ));
        }
        Ok(())
    }
}
