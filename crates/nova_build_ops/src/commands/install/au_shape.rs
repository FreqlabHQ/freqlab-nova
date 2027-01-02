//! Logic Pro and GarageBand cache what an AU offers (its buses, channel options and
//! parameters) by component version, apart from the system's AU registry. An install
//! that changes them at the same version leaves those hosts showing the old ones, so each
//! install's shape is recorded and compared with the last.

use std::fmt::Write as _;
use std::fs;

use crate::Result;
use crate::console::print_warning;
use crate::context::BuildContext;

/// Where the last AU install's record is kept, per plugin package.
const RECORD_FILE: &str = "installed-au-shape.txt";

/// Records this install's AU shape, warning when it differs from the last install's at the
/// same version. Best effort: an install never fails over its record.
pub(super) fn note_install(ctx: &BuildContext) {
    if let Err(error) = record_install(ctx) {
        print_warning(&format!(
            "couldn't record the AU's buses and parameters: {error}"
        ));
    }
}

fn record_install(ctx: &BuildContext) -> Result<()> {
    let record = ctx.nova_dir().join(RECORD_FILE);
    let current = format!("version {}\n{}", ctx.metadata.version, shape(ctx)?);
    if let Ok(previous) = fs::read_to_string(&record)
        && let Some(warning) = stale_cache_warning(&previous, &current)
    {
        print_warning(&warning);
    }
    fs::create_dir_all(ctx.nova_dir())?;
    fs::write(&record, current)?;
    Ok(())
}

/// What Logic caches for each plugin of the component, one line per fact: `bus` lines
/// for the AU codes, note ports and audio buses, `param` lines for the parameters.
fn shape(ctx: &BuildContext) -> Result<String> {
    let path =
        nova_manifest::discover_manifest(&ctx.manifest_path).map_err(crate::error::manifest)?;
    let manifest = nova_manifest::CrateManifest::read(&path).map_err(crate::error::manifest)?;
    let mut text = String::new();
    for ((_, plugin), product) in manifest.plugins().iter().zip(&ctx.metadata.plugins) {
        let _ = writeln!(
            text,
            "bus {} {} midi in {} out {} channels {:?} audio {:?} buses {:?}",
            product.auv2_type,
            product.auv2_subtype,
            plugin.midi_input(),
            product.midi_output,
            product.au_channels,
            plugin.audio,
            plugin.buses,
        );
        for param in plugin.resolved_params().map_err(crate::error::manifest)? {
            let _ = writeln!(
                text,
                "param {} {} {:?} {:?} {} {} {} {} {:?} group {} automatable {} hidden {} readonly {} meta {}",
                product.auv2_subtype,
                param.id,
                param.name,
                param.kind,
                param.min,
                param.max,
                param.step,
                param.unit,
                param.choices,
                param.group,
                param.automatable,
                param.hidden,
                param.readonly,
                param.meta,
            );
        }
    }
    Ok(text)
}

/// The warning for a `current` install record that changes the buses or parameters of
/// `previous` at the same version; `None` when the version changed or nothing did.
fn stale_cache_warning(previous: &str, current: &str) -> Option<String> {
    let (previous_version, previous_shape) = previous.split_once('\n')?;
    let (version, shape) = current.split_once('\n')?;
    if previous_version != version || previous_shape == shape {
        return None;
    }
    let changed = |prefix: &str| {
        let pick = |text: &'_ str| -> Vec<String> {
            text.lines()
                .filter(|line| line.starts_with(prefix))
                .map(str::to_owned)
                .collect()
        };
        pick(previous_shape) != pick(shape)
    };
    let what = match (changed("bus "), changed("param ")) {
        (true, true) => "buses and parameters",
        (true, false) => "buses",
        _ => "parameters",
    };
    let version = version.trim_start_matches("version ");
    Some(format!(
        "the AU's {what} changed since the last install, but its version ({version}) didn't. \
         Logic and GarageBand cache them by version and will show the old ones: bump \
         `version`, or use Logic's Plug-in Manager › Reset & Rescan Selection"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_shape_at_the_same_version_is_warned_about() {
        let old = "version 1.0.0\nbus aufx TstP channels [(2, 2)]\nparam TstP 1 \"Gain\"\n";
        let more_params = format!("{old}param TstP 2 \"Mix\"\n");
        let warning = stale_cache_warning(old, &more_params).unwrap();
        assert!(warning.contains("AU's parameters changed"), "{warning}");
        assert!(warning.contains("(1.0.0)"), "{warning}");

        let mono = old.replace("[(2, 2)]", "[(2, 2), (1, 1)]");
        let warning = stale_cache_warning(old, &mono).unwrap();
        assert!(warning.contains("AU's buses changed"), "{warning}");

        let both = mono.replace("\"Gain\"", "\"Level\"");
        let warning = stale_cache_warning(old, &both).unwrap();
        assert!(warning.contains("buses and parameters"), "{warning}");
    }

    #[test]
    fn a_new_version_or_an_unchanged_shape_says_nothing() {
        let old = "version 1.0.0\nbus aufx TstP channels [(2, 2)]\n";
        assert!(stale_cache_warning(old, old).is_none());
        let bumped = "version 1.0.1\nbus aufx TstP channels [(1, 1)]\n";
        assert!(stale_cache_warning(old, bumped).is_none());
        // An unreadable record is ignored.
        assert!(stale_cache_warning("", old).is_none());
    }
}
