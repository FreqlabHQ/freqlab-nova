//! The LV2 identity in a plugin's descriptor: its URI, the layout variants made plugins of
//! their own, whether it names keys, and its parameters' port symbols.

use nova_lv2_gen::PresetTarget;
use nova_manifest::PluginProduct;
use nova_manifest::lv2::Lv2Variant;

/// `plugin`'s `Lv2Descriptor` expression; `target` has its port symbols (none without).
pub(crate) fn descriptor_literal(plugin: &PluginProduct, target: Option<&PresetTarget>) -> String {
    let ports = target
        .map(|target| {
            target
                .ports
                .iter()
                .map(|port| format!("(0x{:08x}, {:?})", port.id, port.symbol))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    format!(
        "Lv2Descriptor {{ uri: {:?}, variants: &[{}], midnam: {}, ports: &[{ports}] }}",
        plugin.lv2_uri,
        variants_literal(&plugin.lv2_variants),
        plugin.named_keys
    )
}

/// The LV2 variants as `Lv2Variant` expressions.
fn variants_literal(variants: &[Lv2Variant]) -> String {
    let layout = |spec| format!("&{}", nova_codegen::channel_layout_expr(spec, ""));
    variants
        .iter()
        .map(|variant| {
            let config = match variant.output {
                Some(output) => format!(
                    "Some(IoConfig {{ input: {}, output: {} }})",
                    variant.input.map_or_else(
                        || "None".to_string(),
                        |input| format!("Some({})", layout(input))
                    ),
                    layout(output)
                ),
                None => "None".to_string(),
            };
            format!(
                "Lv2Variant {{ suffix: {:?}, label: {:?}, config: {config} }}",
                variant.suffix(),
                variant.label()
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_layout_after_the_first_is_a_variant_with_its_configuration() {
        let manifest = nova_manifest::NovaManifest::parse(
            "schema = 1\n[plugin]\nid = \"com.test.v\"\nname = \"V\"\nvendor = \"Test\"\n\
             kind = \"effect\"\n[ids]\nau_manufacturer = \"Test\"\nau_subtype = \"TsVv\"\n\
             vst3_component = \"1f6c4e1e-0000-4000-8000-000000000004\"\n[[note_name]]\n\
             key = 36\nname = \"Kick\"\n",
        )
        .and_then(|manifest| manifest.to_plugin_manifest())
        .unwrap();
        let literal = descriptor_literal(&manifest.plugins[0], None);
        assert!(literal.starts_with("Lv2Descriptor { uri: \"https://test.com/plugins/v\""));
        assert!(literal.contains(
            "Lv2Variant { suffix: \"mono\", label: \"Mono\", config: Some(IoConfig { input: \
             Some(&ChannelLayout { name: \"mono\", channels: 1, kind: LayoutKind::Mono }), \
             output: &ChannelLayout { name: \"mono\", channels: 1, kind: LayoutKind::Mono } }) }"
        ));
        assert!(literal.contains("Lv2Variant { suffix: \"\", label: \"\""));
        assert!(literal.ends_with("midnam: true, ports: &[] }"));
    }
}
