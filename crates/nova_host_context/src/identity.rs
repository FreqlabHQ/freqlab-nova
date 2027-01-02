//! The host as the plugin format reports it, which wins over the process when a known
//! host runs plugins in a helper process.

use super::*;

/// The host named in clap-wrapper's host name (`"Logic Pro 11.0 (CLAP-as-AUv2)"`), else
/// `detected`.
pub(super) fn host_from_wrapper_if_needed(
    platform: Platform,
    detected: DetectedHost,
    plugin_format: LoadedFormat,
    clap_host_name: Option<&str>,
) -> DetectedHost {
    let suffix = match plugin_format {
        LoadedFormat::Auv2 => " (CLAP-as-AUv2)",
        LoadedFormat::Vst3 => " (CLAP-as-VST3)",
        LoadedFormat::Aax => " (CLAP-as-AAX)",
        LoadedFormat::Clap | LoadedFormat::Auv3 | LoadedFormat::Standalone | LoadedFormat::Lv2 => {
            ""
        }
    };
    let name = clap_host_name.and_then(|name| {
        if suffix.is_empty() {
            Some(name)
        } else {
            name.strip_suffix(suffix)
        }
    });
    host_from_reported_name(platform, detected, name)
}

/// The host as the name it reports through the plugin format says, when that name is a
/// known host's. The reported name identifies hosts running plugins in a helper process.
/// A validator keeps its identity: what a product does depends on the process's role.
pub(super) fn host_from_reported_name(
    platform: Platform,
    detected: DetectedHost,
    name: Option<&str>,
) -> DetectedHost {
    if !detected.is_validation_or_scan_host()
        && let Some(name) = name
        && let Some(matched) = match_host(platform, name, name)
        && valid_apple_host_name(name, matched.family)
    {
        return DetectedHost {
            family: matched.family,
            display_name: matched.display_name,
            // Reported names may omit versions that the executable path provides.
            version: matched.version.or_else(|| {
                (matched.family == detected.family)
                    .then_some(detected.version)
                    .flatten()
            }),
            ..detected
        };
    }
    detected
}

fn valid_apple_host_name(name: &str, family: HostFamily) -> bool {
    let prefix = match family {
        HostFamily::AppleGarageBand => "GarageBand",
        HostFamily::AppleLogic => "Logic Pro",
        _ => return true,
    };
    name.get(..prefix.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        && name.get(prefix.len()..).is_some_and(|rest| {
            rest.is_empty()
                || rest
                    .strip_prefix(' ')
                    .and_then(|version| version.chars().next())
                    .is_some_and(|first| first.is_ascii_digit())
        })
}

/// Resolves the AU host identifier sent after instance creation against the process host.
///
/// Unrecognized or missing identifiers fall back to the process host.
pub(super) fn resolve_au_host(
    process_host: &DetectedHost,
    identifier: Option<&str>,
) -> DetectedHost {
    let (family, display_name) = match identifier {
        Some("com.apple.garageband") => (HostFamily::AppleGarageBand, "Apple GarageBand"),
        Some("com.apple.logic.pro") => (HostFamily::AppleLogic, "Apple Logic"),
        Some("com.apple.mainstage") => (HostFamily::AppleMainStage, "Apple MainStage"),
        _ => return process_host.clone(),
    };
    DetectedHost {
        family,
        display_name: display_name.to_string(),
        // The identifier does not carry a version; keep a known version for the same host.
        version: (family == process_host.family)
            .then_some(process_host.version)
            .flatten(),
        ..process_host.clone()
    }
}
