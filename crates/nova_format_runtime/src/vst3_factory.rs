//! What a VST3 factory reports, alike from Nova's own VST3 backend and through
//! clap-wrapper: class IDs as hosts print them, the bundle's compatibility list and the
//! vendor's email.

use nova_plugin_api::Vst3Descriptor;

/// A class ID in the UUID's string order, from Nova's descriptor order (the UUID's first
/// three fields byte-swapped, see [`Vst3Descriptor::component_id`]).
pub fn vst3_string_order(descriptor_order: [u8; 16]) -> [u8; 16] {
    let mut bytes = descriptor_order;
    bytes.swap(0, 3);
    bytes.swap(1, 2);
    bytes.swap(4, 5);
    bytes.swap(6, 7);
    bytes
}

/// 32 uppercase hex digits, as the VST3 validator and hosts print a class ID, from Nova's
/// descriptor order.
pub fn vst3_class_id_string(descriptor_order: [u8; 16]) -> String {
    vst3_string_order(descriptor_order)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect()
}

/// `[ { "New": "<class>", "Old": [ "<class>", ... ] } ]` for the plugins that replace
/// others (`IPluginCompatibility`); `None` when none do.
pub fn vst3_compatibility_json(
    plugins: impl IntoIterator<Item = Vst3Descriptor>,
) -> Option<String> {
    let entries: Vec<String> = plugins
        .into_iter()
        .filter(|vst3| !vst3.replaces.is_empty())
        .map(|vst3| {
            let old: Vec<String> = vst3.replaces.iter().map(|id| format!("\"{id}\"")).collect();
            format!(
                "{{ \"New\": \"{}\", \"Old\": [ {} ] }}",
                vst3_class_id_string(vst3.component_id),
                old.join(", ")
            )
        })
        .collect();
    (!entries.is_empty()).then(|| format!("[ {} ]", entries.join(", ")))
}

/// The address of a `mailto:` support URL (without any `?subject=` part), else "": the
/// email a VST3 factory reports for its vendor.
pub fn support_email(support_url: &str) -> &str {
    support_url
        .strip_prefix("mailto:")
        .map(|address| address.split('?').next().unwrap_or(""))
        .filter(|address| address.contains('@'))
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3c43a9db-00d3-4e31-843f-9cfb1a96ea89 in Nova's descriptor order.
    const COMPONENT_ID: [u8; 16] = [
        0xdb, 0xa9, 0x43, 0x3c, 0xd3, 0x00, 0x31, 0x4e, 0x84, 0x3f, 0x9c, 0xfb, 0x1a, 0x96, 0xea,
        0x89,
    ];

    fn plugin(replaces: &'static [&'static str]) -> Vst3Descriptor {
        Vst3Descriptor {
            subcategories: "Fx",
            component_id: COMPONENT_ID,
            controller_id: [0; 16],
            compatibility_id: [0; 16],
            replaces,
        }
    }

    #[test]
    fn class_ids_read_as_the_validator_prints_them() {
        assert_eq!(
            vst3_class_id_string(COMPONENT_ID),
            "3C43A9DB00D34E31843F9CFB1A96EA89"
        );
    }

    #[test]
    fn the_compatibility_list_names_only_the_plugins_that_replace_others() {
        assert_eq!(vst3_compatibility_json([plugin(&[])]), None);
        assert_eq!(
            vst3_compatibility_json([plugin(&[]), plugin(&["0123456789ABCDEF0123456789ABCDEF"])])
                .as_deref(),
            Some(
                r#"[ { "New": "3C43A9DB00D34E31843F9CFB1A96EA89", "Old": [ "0123456789ABCDEF0123456789ABCDEF" ] } ]"#
            )
        );
    }

    #[test]
    fn the_vendor_email_is_the_support_address_or_nothing() {
        assert_eq!(support_email("mailto:help@freqlab.co"), "help@freqlab.co");
        assert_eq!(
            support_email("mailto:help@freqlab.co?subject=Nova"),
            "help@freqlab.co"
        );
        assert_eq!(support_email("https://freqlab.co/support"), "");
        assert_eq!(support_email("mailto:"), "");
        assert_eq!(support_email(""), "");
    }
}
