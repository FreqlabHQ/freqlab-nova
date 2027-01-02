//! The plugin URI a Nova plugin has when its plugin.toml sets none: the build's Turtle and
//! the binary's descriptor both follow this rule.

/// `com.vendor.delay` becomes `https://vendor.com/plugins/delay`: the first two labels of
/// the reverse-domain ID reversed are the domain, the rest the path.
pub fn derived_uri(plugin_id: &str) -> String {
    let labels: Vec<&str> = plugin_id
        .split('.')
        .filter(|label| !label.is_empty())
        .collect();
    match labels.as_slice() {
        [tld, vendor, rest @ ..] if !rest.is_empty() => format!(
            "https://{}.{}/plugins/{}",
            vendor.to_ascii_lowercase(),
            tld.to_ascii_lowercase(),
            rest.join("/")
        ),
        [tld, vendor] => format!(
            "https://{}.{}/plugins/{}",
            vendor.to_ascii_lowercase(),
            tld.to_ascii_lowercase(),
            vendor
        ),
        _ => format!("urn:nova:{plugin_id}"),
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
        assert_eq!(derived_uri("plugin"), "urn:nova:plugin");
    }
}
