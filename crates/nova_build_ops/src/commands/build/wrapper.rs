//! clap-wrapper builds (VST3, AUv2, AAX, standalone): CMake configure from the plugin's
//! static library, then one CMake target per format.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use nova_workflow::TaskOutcome;

use super::binaries::finish_release_binaries;
use super::cmake_args::{
    add_wrapper_product_args, cmake_generator, push_cmake_arg, push_cmake_text,
};
use super::cmake_cache::{
    cmake_configure_is_current, remove_stale_cmake_cache, write_cmake_configure_stamp,
};
use super::host_helper::{embed_helper, host_helper_binary};
use super::macos_webview::macos_library_links_webview;
use super::moduleinfo::write_vst3_moduleinfo;
use super::rust_library::{RustPluginBuild, native_libraries_file, native_link_libraries};
use crate::Result;
use crate::commands::cmake::on_off;
use crate::commands::codesign::{Signer, sign_bundle};
use crate::commands::sdk::{
    aax_sdk_root, ensure_aax_sdk_input, ensure_au_sdk_input, ensure_common_wrapper_inputs,
    ensure_vst3_sdk_input,
};
use crate::context::BuildContext;
use crate::metadata::{PluginMetadata, PluginProductMetadata};
use crate::paths::ensure_exists;
use crate::process::run;
use crate::profile::BuildProfile;
use crate::targets::Platform;

mod macos_universal;

pub use macos_universal::build_macos_universal_wrappers;
pub(crate) use macos_universal::{
    embed_universal_host_helper, universal_cargo_root, verify_universal_binary,
};

/// clap_wrapper_builder's `CLAP_WRAPPER_BUILDER_TARGET_NAME`, the prefix of its CMake
/// target names. The same short name for every plugin and build, since each has a build
/// tree of its own: MSBuild puts a target's name twice in some of its paths, so a package
/// name there could push them past Windows' 260-character limit.
const TARGET_NAME: &str = "nova";

/// One clap-wrapper CMake configuration, with a build tree of its own.
#[derive(Debug, Clone, Copy)]
pub enum WrapperBuild {
    /// The VST3 and AU wrappers, which need no private SDK.
    Plugins {
        /// Whether the VST3 is configured (and its SDK required).
        vst3: bool,
        /// Whether the AU is configured (and its SDK required).
        au: bool,
    },
    /// The AAX wrapper, which needs the AAX SDK.
    Aax,
    /// The standalone apps, linked against [`RustPluginBuild::Standalone`].
    Standalone,
}

impl WrapperBuild {
    /// Its build tree's name ([`BuildContext::cmake_dir`]).
    pub fn purpose(self) -> &'static str {
        match self {
            Self::Plugins { .. } => "wrap-plugins",
            Self::Aax => "wrap-aax",
            Self::Standalone => "standalone",
        }
    }

    fn rust_build(self) -> RustPluginBuild {
        match self {
            Self::Plugins { .. } | Self::Aax => RustPluginBuild::Default,
            Self::Standalone => RustPluginBuild::Standalone,
        }
    }
}

pub(crate) fn configure_wrapper(
    ctx: &BuildContext,
    profile: BuildProfile,
    build: WrapperBuild,
) -> Result<TaskOutcome> {
    configure_wrapper_with_options(ctx, profile, build, WrapperBuildOptions::native())
}

#[derive(Clone, Copy)]
/// Inputs that must vary together when a wrapper is configured from a non-native Rust
/// library.
///
/// Private, so a caller can't override the library's architectures without CMake's; the
/// universal build supplies a matching pair.
struct WrapperBuildOptions<'a> {
    // Native and universal builds need separate CMake caches: CMake keeps the input library
    // path and the architecture list from one configure to the next.
    purpose_suffix: &'a str,
    static_library: Option<&'a Path>,
    macos_architectures: Option<&'a str>,
}

impl WrapperBuildOptions<'_> {
    fn native() -> Self {
        Self {
            purpose_suffix: "",
            static_library: None,
            macos_architectures: None,
        }
    }
}

fn configure_wrapper_with_options(
    ctx: &BuildContext,
    profile: BuildProfile,
    build: WrapperBuild,
    options: WrapperBuildOptions<'_>,
) -> Result<TaskOutcome> {
    // Checked here whichever command made the plan, and before the stamp shortcut: a stale
    // cache would otherwise hide a removed SDK folder or a submodule never initialized.
    ensure_common_wrapper_inputs(ctx)?;
    match build {
        WrapperBuild::Plugins { vst3, au } => {
            if vst3 {
                ensure_vst3_sdk_input(ctx)?;
            }
            if au {
                ensure_au_sdk_input(ctx)?;
            }
        }
        WrapperBuild::Aax => ensure_aax_sdk_input(ctx)?,
        WrapperBuild::Standalone => {}
    }

    let rust_build = build.rust_build();
    let static_library = options
        .static_library
        .map(Path::to_path_buf)
        .unwrap_or_else(|| rust_build.static_library(ctx, profile));
    ensure_exists(&static_library, "static plugin library")?;

    let purpose = format!("{}{}", build.purpose(), options.purpose_suffix);
    let build_dir = ctx.cmake_dir(&purpose, profile);
    let stage_dir = match build {
        WrapperBuild::Plugins { .. } | WrapperBuild::Aax => ctx.plugins_dir(profile),
        WrapperBuild::Standalone => ctx.standalone_dir(profile),
    };
    fs::create_dir_all(&stage_dir)?;

    let mut args = Vec::<OsString>::new();
    push_cmake_arg(&mut args, "-S");
    args.push(ctx.wrapper_dir.as_os_str().to_owned());
    push_cmake_arg(&mut args, "-B");
    args.push(build_dir.as_os_str().to_owned());
    // Built from the Rust staticlib, not a prebuilt CLAP bundle, so the result doesn't
    // depend on what was cleaned or installed before. The stage path is the one the
    // validation tasks check.
    push_cmake_arg(
        &mut args,
        format!(
            "-DCLAP_WRAPPER_BUILDER_TARGET_LIB={}",
            static_library.display()
        ),
    );
    push_cmake_text(
        &mut args,
        "CLAP_WRAPPER_BUILDER_OUTPUT_NAME",
        &ctx.metadata.bundle_name,
    )?;
    push_cmake_arg(
        &mut args,
        format!("-DCLAP_WRAPPER_BUILDER_TARGET_NAME={TARGET_NAME}"),
    );
    push_cmake_arg(
        &mut args,
        format!("-DCLAP_WRAPPER_BUILDER_STAGE_DIR={}", stage_dir.display()),
    );
    push_cmake_text(
        &mut args,
        "CLAP_WRAPPER_BUILDER_BUNDLE_VERSION",
        &ctx.metadata.version,
    )?;
    push_cmake_arg(
        &mut args,
        format!("-DCMAKE_BUILD_TYPE={}", profile.cmake_config()),
    );
    push_cmake_arg(
        &mut args,
        format!(
            "-DCLAP_WRAPPER_BUILDER_NATIVE_LIBS={}",
            native_link_libraries(ctx, &native_libraries_file(&static_library))?.join(";")
        ),
    );
    push_cmake_arg(&mut args, "-DCLAP_WRAPPER_DOWNLOAD_DEPENDENCIES=OFF");
    push_cmake_arg(&mut args, "-DCLAP_WRAPPER_CXX_STANDARD=23");
    add_wrapper_product_args(ctx, &mut args, build)?;

    match build {
        WrapperBuild::Plugins { vst3, au } => {
            push_cmake_arg(
                &mut args,
                format!("-DCLAP_WRAPPER_BUILDER_BUILD_VST3={}", on_off(vst3)),
            );
            push_cmake_arg(
                &mut args,
                format!("-DCLAP_WRAPPER_BUILDER_BUILD_AUV2={}", on_off(au)),
            );
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_AAX=OFF");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_STANDALONE=OFF");
        }
        WrapperBuild::Aax => {
            // CMake creates the AAX targets at configure time, and they need the AAX SDK.
            // A build tree of their own (`wrap-aax-*`) keeps a switch between targets from
            // rewriting the VST3/AU cache.
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_VST3=OFF");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_AUV2=OFF");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_AAX=ON");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_STANDALONE=OFF");
            push_cmake_arg(
                &mut args,
                format!("-DAAX_SDK_ROOT={}", aax_sdk_root(ctx)?.display()),
            );
        }
        WrapperBuild::Standalone => {
            // The standalone needs app-side dependencies the plugin wrappers don't; clap-wrapper
            // downloads them, and downloads stay off for plugin wrapper builds.
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_VST3=OFF");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_AUV2=OFF");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_AAX=OFF");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_BUILD_STANDALONE=ON");
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_DOWNLOAD_DEPENDENCIES=ON");
            // ASIO through RtAudio, opt-in: shipping it needs Steinberg's ASIO licence
            // (proprietary agreement or GPLv3), which is the plugin author's call.
            if let Some(arg) = standalone_asio_arg(
                ctx.platform,
                env::var("NOVA_STANDALONE_ASIO").ok().as_deref(),
            ) {
                push_cmake_arg(&mut args, arg);
            }
        }
    }

    if ctx.platform == Platform::Macos {
        // No WebView frameworks for a library without the editor (nova_plugin's `editor`
        // feature off): judged by the dylib cargo built with it.
        let dylib = static_library.with_file_name(
            ctx.platform
                .dynamic_library_name(&ctx.metadata.package_name),
        );
        if !macos_library_links_webview(&dylib) {
            push_cmake_arg(&mut args, "-DCLAP_WRAPPER_BUILDER_LINK_WEBVIEW=OFF");
        }
        push_cmake_arg(
            &mut args,
            format!(
                "-DCMAKE_OSX_DEPLOYMENT_TARGET={}",
                ctx.metadata.macos_minimum()
            ),
        );
        if let Some(architectures) = options.macos_architectures {
            push_cmake_arg(
                &mut args,
                format!("-DCMAKE_OSX_ARCHITECTURES={architectures}"),
            );
        }
        // AUv2 uses 4-character type/manufacturer/subtype codes as the host discovery key.
        // They come from plugin.toml, not from the plugin's Rust descriptor.
        push_cmake_arg(
            &mut args,
            format!(
                "-DAUDIOUNIT_SDK_ROOT={}",
                ctx.wrapper_dir.join("AudioUnitSDK").display()
            ),
        );
        push_cmake_text(
            &mut args,
            "CLAP_WRAPPER_AUV2_MANUFACTURER_NAME",
            &ctx.metadata.company_name,
        )?;
        push_cmake_text(
            &mut args,
            "CLAP_WRAPPER_AUV2_MANUFACTURER_CODE",
            &ctx.metadata.auv2_manufacturer_code,
        )?;
    }

    if let Some(generator) = cmake_generator(ctx.platform)? {
        push_cmake_arg(&mut args, "-G");
        push_cmake_arg(&mut args, generator);
    }
    // The Visual Studio generators build for another CPU with `-A`; clap-wrapper then names
    // the VST3 binary folder after it (`Contents/arm64-win`) and leaves AAX out (Avid has no
    // Windows on ARM SDK).
    if let (Platform::Windows, Some(platform)) = (ctx.platform, ctx.windows_arch.cmake_platform()) {
        push_cmake_arg(&mut args, "-A");
        push_cmake_arg(&mut args, platform);
    }
    if ctx.platform == Platform::Windows {
        // Hashed intermediate folders (CMake 4.2 and later; older versions ignore it), so
        // a project folder deep in the user's profile still builds under MAX_PATH.
        push_cmake_arg(&mut args, "-DCMAKE_INTERMEDIATE_DIR_STRATEGY=SHORT");
        // `--symbols`: the binaries are linked with a PDB, staged beside each.
        let symbols = ctx.symbols && profile == BuildProfile::Release;
        push_cmake_arg(
            &mut args,
            format!("-DCLAP_WRAPPER_BUILDER_WINDOWS_SYMBOLS={}", on_off(symbols)),
        );
    }

    if cmake_configure_is_current(&build_dir, &args, &ctx.wrapper_dir)? {
        return Ok(TaskOutcome::skipped(format!(
            "CMake configure is up to date for {} ({})",
            build.purpose(),
            profile.cmake_config()
        )));
    }

    remove_stale_cmake_cache(&ctx.nova_dir(), &build_dir, &ctx.wrapper_dir)?;
    let mut configure = Command::new("cmake");
    configure.args(&args);
    if ctx.platform == Platform::Macos {
        configure.env("MACOSX_DEPLOYMENT_TARGET", ctx.metadata.macos_minimum());
    }
    run(configure.current_dir(&ctx.root))?;
    write_cmake_configure_stamp(&build_dir, &args, &ctx.wrapper_dir)?;
    Ok(TaskOutcome::Completed)
}

pub(crate) fn build_wrapper_target(
    ctx: &BuildContext,
    profile: BuildProfile,
    build: WrapperBuild,
    target: WrapperTarget,
    standalone_plugin_id: Option<&str>,
) -> Result<()> {
    let helper = ctx
        .hosts_plugins()
        .then(|| host_helper_binary(ctx, profile));
    build_wrapper_target_in_dir(
        ctx,
        profile,
        target,
        standalone_plugin_id,
        build.purpose(),
        helper.as_deref(),
    )
}

fn build_wrapper_target_in_dir(
    ctx: &BuildContext,
    profile: BuildProfile,
    target: WrapperTarget,
    standalone_plugin_id: Option<&str>,
    purpose: &str,
    helper: Option<&Path>,
) -> Result<()> {
    // A plugin that hosts plugins carries its helper, and every plugin its bundled
    // resources, and on macOS its bundle ID and minimum macOS; they go in before the
    // signature.
    let embed = |artifact: &Path, bundle_id: &str| -> Result<()> {
        if let Some(helper) = helper {
            embed_helper(ctx, helper, artifact)?;
        }
        super::resources::embed_resources(ctx, artifact)?;
        if ctx.platform == Platform::Macos {
            state_identity(ctx, artifact, bundle_id)?;
        }
        Ok(())
    };
    // The IDs the native backends give the same bundles.
    let id = &ctx.metadata.bundle_identifier;
    let build_dir = ctx.cmake_dir(purpose, profile);
    for cmake_target in cmake_wrapper_targets(ctx, target, standalone_plugin_id)? {
        crate::commands::cmake::build_target(
            ctx,
            &build_dir,
            &cmake_target,
            profile.cmake_config(),
        )?;
    }

    match target {
        WrapperTarget::Vst3 => {
            ensure_exists(&ctx.vst3_bundle(profile), "VST3 artifact")?;
            finish_release_binaries(ctx, profile, &ctx.vst3_bundle(profile))?;
            embed(&ctx.vst3_bundle(profile), &format!("{id}.vst3"))?;
            if ctx.platform == Platform::Macos {
                // macOS hosts may reject unsigned bundles: ad-hoc signed for development.
                sign_bundle(&ctx.vst3_bundle(profile), Signer::AdHoc)?;
            }
            // The tool loads the bundle, which on Apple silicon must be signed first; the
            // new file then changes the sealed resources, so sign again.
            if write_vst3_moduleinfo(ctx, &ctx.vst3_bundle(profile))
                && ctx.platform == Platform::Macos
            {
                sign_bundle(&ctx.vst3_bundle(profile), Signer::AdHoc)?;
            }
        }
        WrapperTarget::Au => {
            let artifact = ctx.au_bundle(profile);
            ensure_exists(&artifact, "AU artifact")?;
            finish_release_binaries(ctx, profile, &artifact)?;
            embed(&artifact, &format!("{id}.component"))?;
            for key in not_sandbox_safe(&ctx.metadata, ctx.opens_sockets) {
                run(Command::new("plutil")
                    .args(["-remove", &key])
                    .arg(artifact.join("Contents").join("Info.plist")))?;
            }
            // AudioComponentRegistrar loads only signed components, local builds included.
            sign_bundle(&artifact, Signer::AdHoc)?;
        }
        WrapperTarget::Aax => {
            ensure_exists(&ctx.aax_bundle(profile), "AAX artifact")?;
            finish_release_binaries(ctx, profile, &ctx.aax_bundle(profile))?;
            embed(&ctx.aax_bundle(profile), &format!("{id}.aax"))?;
            if ctx.platform == Platform::Macos {
                // AAX developer validation loads the bundle directly, so it is ad-hoc
                // signed first.
                sign_bundle(&ctx.aax_bundle(profile), Signer::AdHoc)?;
            }
        }
        WrapperTarget::Standalone => {
            for (_, plugin) in standalone_products(ctx, standalone_plugin_id)? {
                let artifact = ctx.standalone_artifact_for(profile, plugin);
                ensure_exists(&artifact, "standalone artifact")?;
                finish_release_binaries(ctx, profile, &artifact)?;
                embed(
                    &artifact,
                    &super::standalone_native::bundle_identifier(plugin),
                )?;
                if ctx.platform == Platform::Macos {
                    super::app_icon::add_to_mac_app(ctx, plugin, &artifact)?;
                    // Signed like the plugin bundles, for Gatekeeper and the loader.
                    sign_bundle(&artifact, Signer::AdHoc)?;
                }
            }
        }
    }

    Ok(())
}

/// Writes `bundle_id` and the plugin's minimum macOS into the Info.plist CMake gave
/// `bundle`, with plugin.toml's `macos_info_plist`, as the native backends write them
/// into theirs. clap-wrapper's own IDs are
/// `org.wrapper.<name>…`, which two vendors' plugins of one name would share; macOS keys
/// an app's microphone permission to its ID.
fn state_identity(ctx: &BuildContext, bundle: &Path, bundle_id: &str) -> Result<()> {
    let plist = bundle.join("Contents").join("Info.plist");
    ensure_exists(&plist, "the bundle's Info.plist")?;
    for (key, value) in [
        ("CFBundleIdentifier", bundle_id.to_string()),
        ("LSMinimumSystemVersion", ctx.metadata.macos_minimum()),
    ] {
        run(Command::new("plutil")
            .args(["-replace", key, "-string"])
            .arg(value)
            .arg(&plist))?;
    }
    super::macos_bundle::merge_info_plist(ctx, bundle)
}

/// The `sandboxSafe` keys to take out of clap-wrapper's AU `Info.plist`, which marks every
/// plugin safe: one per plugin that isn't ([`sandbox_safe`](super::au_native::sandbox_safe)),
/// in the plugins' order, as the entries are.
fn not_sandbox_safe(metadata: &PluginMetadata, opens_sockets: bool) -> Vec<String> {
    metadata
        .plugins
        .iter()
        .enumerate()
        .filter(|(_, plugin)| !super::au_native::sandbox_safe(plugin, opens_sockets))
        .map(|(index, _)| format!("AudioComponents.{index}.sandboxSafe"))
        .collect()
}

/// A format a configured [`WrapperBuild`] builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapperTarget {
    /// The VST3 bundle, from [`WrapperBuild::Plugins`].
    Vst3,
    /// The AUv2 component, from [`WrapperBuild::Plugins`].
    Au,
    /// The AAX bundle, from [`WrapperBuild::Aax`].
    Aax,
    /// Each plugin's standalone app, from [`WrapperBuild::Standalone`].
    Standalone,
}

fn cmake_wrapper_targets(
    ctx: &BuildContext,
    target: WrapperTarget,
    standalone_plugin_id: Option<&str>,
) -> Result<Vec<String>> {
    Ok(match target {
        WrapperTarget::Vst3 => vec![format!("{TARGET_NAME}_vst3")],
        WrapperTarget::Aax => vec![format!("{TARGET_NAME}_aax")],
        WrapperTarget::Au => vec![format!("{TARGET_NAME}_auv2")],
        WrapperTarget::Standalone => standalone_products(ctx, standalone_plugin_id)?
            .iter()
            .map(|(index, _)| format!("{TARGET_NAME}_product_{index}_standalone"))
            .collect::<Vec<_>>(),
    })
}

pub(crate) fn standalone_products<'a>(
    ctx: &'a BuildContext,
    plugin_id: Option<&str>,
) -> Result<Vec<(usize, &'a PluginProductMetadata)>> {
    if let Some(plugin_id) = plugin_id {
        return ctx
            .metadata
            .plugins
            .iter()
            .enumerate()
            .find(|(_, plugin)| plugin.plugin_id == plugin_id)
            .map(|(index, plugin)| vec![(index, plugin)])
            .ok_or_else(|| format!("no plugin with ID {plugin_id} ([plugin] id)").into());
    }
    Ok(ctx.metadata.plugins.iter().enumerate().collect())
}

/// Whether a Windows standalone is built with ASIO: `NOVA_STANDALONE_ASIO` is `1` (or
/// `on`/`true`/`yes`). Never elsewhere.
pub(super) fn standalone_asio_requested(platform: Platform, value: Option<&str>) -> bool {
    let on = matches!(
        value
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "on" | "true" | "yes")
    );
    on && platform == Platform::Windows
}

/// `-DRTAUDIO_API_ASIO=ON` for a wrapper standalone built with ASIO.
fn standalone_asio_arg(platform: Platform, value: Option<&str>) -> Option<&'static str> {
    standalone_asio_requested(platform, value).then_some("-DRTAUDIO_API_ASIO=ON")
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_plugins_that_reach_the_network_lose_the_wrappers_sandbox_safe_flag() {
        let mut metadata = crate::metadata::tests::metadata();
        let mut second = metadata.plugins[0].clone();
        second.editor_network = true;
        metadata.plugins.push(second);
        assert_eq!(
            super::not_sandbox_safe(&metadata, false),
            ["AudioComponents.1.sandboxSafe"]
        );
        assert_eq!(
            super::not_sandbox_safe(&metadata, true),
            [
                "AudioComponents.0.sandboxSafe",
                "AudioComponents.1.sandboxSafe"
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_wrapper_bundle_states_the_plugins_id_and_minimum_macos() {
        let root = std::env::temp_dir().join(format!("nova-minimum-macos-{}", std::process::id()));
        let bundle = root.join("Gain.vst3");
        fs::create_dir_all(bundle.join("Contents")).unwrap();
        let plist = bundle.join("Contents/Info.plist");
        fs::write(
            &plist,
            crate::commands::plist::Dict::new()
                .string("CFBundleName", "Gain")
                .to_document(),
        )
        .unwrap();
        let mut ctx = BuildContext::for_tests(&root, Platform::Macos);
        ctx.metadata.macos.minimum = Some("13.5".into());

        state_identity(&ctx, &bundle, "com.example.gain.vst3").unwrap();
        let text = fs::read_to_string(&plist).unwrap();
        assert!(text.contains("<key>LSMinimumSystemVersion</key>"), "{text}");
        assert!(text.contains("<string>13.5</string>"), "{text}");
        assert!(
            text.contains("<key>CFBundleIdentifier</key>")
                && text.contains("<string>com.example.gain.vst3</string>"),
            "{text}"
        );
        assert!(text.contains("<string>Gain</string>"), "{text}");
        fs::remove_dir_all(&root).unwrap();
    }

    use super::*;

    #[test]
    fn asio_is_opt_in_and_windows_only() {
        assert_eq!(
            standalone_asio_arg(Platform::Windows, Some("1")),
            Some("-DRTAUDIO_API_ASIO=ON")
        );
        assert_eq!(
            standalone_asio_arg(Platform::Windows, Some(" ON ")),
            Some("-DRTAUDIO_API_ASIO=ON")
        );
        assert_eq!(standalone_asio_arg(Platform::Windows, Some("0")), None);
        assert_eq!(standalone_asio_arg(Platform::Windows, None), None);
        assert_eq!(standalone_asio_arg(Platform::Macos, Some("1")), None);
    }

    #[test]
    fn cmake_target_names_are_short_whatever_the_package() {
        let mut ctx = BuildContext::for_tests(Path::new("project"), Platform::Windows);
        ctx.metadata.package_name = "a_rather_long_plugin_package_name".into();
        let targets = |target| cmake_wrapper_targets(&ctx, target, None).unwrap();
        assert_eq!(targets(WrapperTarget::Vst3), ["nova_vst3"]);
        assert_eq!(targets(WrapperTarget::Aax), ["nova_aax"]);
        assert_eq!(
            targets(WrapperTarget::Standalone),
            ["nova_product_0_standalone"]
        );
    }
}
