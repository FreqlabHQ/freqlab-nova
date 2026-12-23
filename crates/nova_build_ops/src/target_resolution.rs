//! Which formats a command acts on: the ones asked for, or plugin.toml's `formats` that
//! build on this platform.

use std::collections::HashSet;

use crate::Result;
use crate::console::print_detail;
use crate::context::BuildContext;
use crate::targets::{PluginFormat, PluginTarget, Target};

/// The targets `nova build` makes: `requested`, deduplicated, or when it is empty,
/// plugin.toml's formats that build on this platform plus the standalone app (a note is
/// printed for each one left out).
///
/// # Errors
///
/// A requested format isn't in plugin.toml's `formats`, or a target doesn't build on this
/// platform.
pub fn resolve_build_targets_from_metadata(
    ctx: &BuildContext,
    requested: &[Target],
) -> Result<Vec<Target>> {
    let mut targets = if requested.is_empty() {
        // `formats` lists plugin formats, so the standalone is added here. Formats that
        // don't build on this platform are left out, so a product with AU still builds on
        // Windows and Linux unless AU is asked for.
        let mut targets = ctx
            .metadata
            .supported_formats()
            .map(Target::from)
            .collect::<Vec<_>>();
        targets.push(Target::Standalone);
        filter_platform_targets(ctx, targets)
    } else {
        requested.to_vec()
    };
    targets = dedup(targets);
    validate_target_support(ctx, &targets, !requested.is_empty())?;
    Ok(targets)
}

/// The formats `nova install`, `nova uninstall` and `nova validate` act on: `requested`,
/// deduplicated, or when it is empty, plugin.toml's formats that build on this platform.
///
/// # Errors
///
/// A requested format isn't in plugin.toml's `formats`, or a format doesn't build on this
/// platform.
pub fn resolve_plugin_targets_from_metadata(
    ctx: &BuildContext,
    requested: &[PluginTarget],
) -> Result<Vec<PluginTarget>> {
    let targets = if requested.is_empty() {
        let formats = ctx.metadata.supported_formats().map(Target::from).collect();
        filter_platform_targets(ctx, formats)
            .into_iter()
            .filter_map(|target| target.plugin_format().map(PluginTarget::from))
            .collect()
    } else {
        requested.to_vec()
    };
    let targets = dedup(targets);
    let formats: Vec<PluginFormat> = targets.iter().map(|target| target.format()).collect();
    validate_plugin_format_support(ctx, &formats, !requested.is_empty())?;
    Ok(targets)
}

fn filter_platform_targets(ctx: &BuildContext, targets: Vec<Target>) -> Vec<Target> {
    targets
        .into_iter()
        .filter(|target| {
            let supported = ctx.platform.supports_target(*target);
            if !supported {
                print_detail(&format!(
                    "Leaving out {}: not supported on {}.",
                    target.display(),
                    ctx.platform.display()
                ));
            }
            supported
        })
        .collect()
}

fn plugin_formats_for_targets(targets: &[Target]) -> Vec<PluginFormat> {
    targets
        .iter()
        .filter_map(|target| target.plugin_format())
        .collect()
}

fn validate_target_support(ctx: &BuildContext, targets: &[Target], explicit: bool) -> Result<()> {
    validate_plugin_format_support(ctx, &plugin_formats_for_targets(targets), explicit)?;
    validate_platform_target_support(ctx, targets)
}

fn validate_platform_target_support(ctx: &BuildContext, targets: &[Target]) -> Result<()> {
    for target in targets {
        if !ctx.platform.supports_target(*target) {
            return Err(format!(
                "{} is not supported on {}",
                target.display(),
                ctx.platform.display()
            )
            .into());
        }
    }
    Ok(())
}

fn validate_plugin_format_support(
    ctx: &BuildContext,
    formats: &[PluginFormat],
    explicit: bool,
) -> Result<()> {
    for format in formats {
        // An explicit --target is a request, not a hint: a package without that format
        // fails rather than falling back to the formats it has.
        if explicit && !ctx.metadata.supports_format(*format) {
            return Err(format!(
                "{} is not in [plugin] formats for {}",
                format.display(),
                ctx.package_name
            )
            .into());
        }
        if !ctx.platform.supports_target(Target::from(*format)) {
            return Err(format!(
                "{} is not supported on {}",
                format.display(),
                ctx.platform.display()
            )
            .into());
        }
    }
    Ok(())
}

fn dedup<T: Copy + Eq + std::hash::Hash>(values: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(*value))
        .collect()
}
