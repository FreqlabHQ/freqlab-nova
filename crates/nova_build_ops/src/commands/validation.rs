//! External format validators: clap-validator, the VST3 validator, auval, the AAX
//! Validator and pluginval, each with Nova's checks on what it reports.

use std::path::Path;

use crate::Result;
use crate::console::print_detail;
use crate::context::BuildContext;
use crate::profile::BuildProfile;
use crate::targets::{Platform, PluginTarget};

mod aax;
mod au;
mod clap;
mod quirks;
pub(crate) mod tools;
mod vst3;

/// The caller's choices for the external format validators.
#[derive(Debug, Clone)]
pub struct ExternalValidatorConfig {
    /// clap-validator's settings, for the CLAP.
    pub clap: ClapValidatorConfig,
    /// The AAX Validator's settings.
    pub aax: AaxValidatorConfig,
    /// pluginval runs on VST3 and AU after their own validators. `None` skips it.
    pub pluginval: Option<super::pluginval::PluginvalConfig>,
}

/// The clap-validator tests the caller leaves out.
#[derive(Debug, Clone)]
pub struct ClapValidatorConfig {
    /// Each one passed as `--exclude`; Nova adds its own for plugins some tests can't judge.
    pub test_exclusions: Vec<ClapValidatorTestExclusion>,
}

/// A clap-validator test filter the caller leaves out, and why.
#[derive(Debug, Clone)]
pub struct ClapValidatorTestExclusion {
    /// A regular expression over clap-validator's test names (`^param-set-wrong-namespace$`).
    pub filter: String,
    /// Why it's left out, printed and recorded in the validation report.
    pub reason: String,
}

/// Which AAX Validator tests run, and how long each may take.
#[derive(Debug, Clone)]
pub struct AaxValidatorConfig {
    /// The AAX Validator test IDs run, one process each, in order; each must pass.
    pub required_tests: Vec<String>,
    /// Tests not run, printed with their reasons.
    pub skipped_tests: Vec<SkippedValidatorTest>,
    /// How long one test may run, in seconds, unless `AAX_VALIDATOR_TIMEOUT_SECS` says
    /// otherwise.
    pub timeout_secs: u64,
}

/// A test the caller leaves out, and why.
#[derive(Debug, Clone)]
pub struct SkippedValidatorTest {
    /// The validator's test ID.
    pub id: String,
    /// Why it's skipped, printed with the run.
    pub reason: String,
}

/// Runs `target`'s validator on its `profile` bundle (clap-validator, the VST3 SDK's
/// validator, `auval`, the AAX Validator), then pluginval on VST3 and AU when configured,
/// with Nova's checks on what each reports. Each step is recorded in the validation report.
///
/// # Errors
///
/// - The bundle hasn't been built, or (macOS) a wrapper loads WebKit though the plugin
///   has no editor.
/// - A validator can't be found, downloaded or built, or the AAX Validator isn't
///   configured (`AAX_VALIDATOR_DSH_ARCHIVE`, or a bad `AAX_VALIDATOR_TIMEOUT_SECS`).
/// - A validator fails, times out, or reports a failed test, or Nova's checks on its
///   output fail (component IDs, program lists, a conflicting system AU).
/// - Writing a validator's logs or reports fails.
pub fn validate_plugin_target(
    ctx: &BuildContext,
    profile: BuildProfile,
    target: PluginTarget,
    config: &ExternalValidatorConfig,
) -> Result<()> {
    match target {
        PluginTarget::Clap => clap::validate_clap(ctx, profile, &config.clap),
        PluginTarget::Vst3 => vst3::validate_vst3(ctx, profile, config),
        PluginTarget::Au => au::validate_au(ctx, profile, config),
        PluginTarget::Aax => aax::validate_aax(ctx, profile, &config.aax),
        PluginTarget::Lv2 => {
            crate::console::print_warning(
                "LV2: no validator runs yet; load the bundle in an LV2 host (jalv, Ardour) or \
                 check it with lv2lint",
            );
            Ok(())
        }
    }
}

/// Fails when a wrapper loads WebKit though the plugin library has no WebView editor. A
/// library built without nova_plugin's `editor` feature links neither AppKit nor WebKit
/// (judged from the CLAP, cargo's own dylib), and its wrappers are built with
/// `CLAP_WRAPPER_BUILDER_LINK_WEBVIEW=OFF`. macOS only, through `otool`.
pub(super) fn validate_no_webview_without_editor(
    ctx: &BuildContext,
    profile: BuildProfile,
    bundle: &Path,
) -> Result<()> {
    if ctx.platform != Platform::Macos {
        return Ok(());
    }
    let clap = ctx
        .clap_bundle(profile)
        .join("Contents")
        .join("MacOS")
        .join(&ctx.metadata.bundle_name);
    if !clap.is_file() || super::build::macos_library_links_webview(&clap) {
        return Ok(());
    }
    let binary = bundle
        .join("Contents")
        .join("MacOS")
        .join(&ctx.metadata.bundle_name);
    if binary.is_file() && super::build::macos_binary_loads_webkit(&binary) {
        return Err(format!(
            "{} loads WebKit, but the plugin library has no editor (nova_plugin without its `editor` feature); rebuild the wrappers",
            binary.display()
        )
        .into());
    }
    print_detail(&format!("{}: no editor, no WebKit", bundle.display()));
    Ok(())
}
