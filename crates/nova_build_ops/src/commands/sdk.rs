//! The SDKs and vendored sources a build needs, checked before CMake or cargo runs so a
//! missing one is named instead of surfacing as a compiler error.

use std::path::PathBuf;

use crate::Result;
use crate::context::BuildContext;
use crate::paths::ensure_exists;

pub(crate) fn ensure_common_wrapper_inputs(ctx: &BuildContext) -> Result<()> {
    // A missing subtree file or an uninitialized SDK submodule would otherwise surface as an
    // opaque CMake error. These are files the wrapper reads.
    ensure_exists(&ctx.wrapper_dir, "clap_wrapper_builder directory")?;
    ensure_exists(
        &ctx.wrapper_dir.join("clap-wrapper").join("CMakeLists.txt"),
        "clap-wrapper subtree",
    )?;
    ensure_exists(
        &ctx.wrapper_dir
            .join("clap")
            .join("include")
            .join("clap")
            .join("clap.h"),
        "CLAP SDK submodule",
    )?;
    Ok(())
}

pub(crate) fn ensure_vst3_sdk_input(ctx: &BuildContext) -> Result<()> {
    ensure_exists(
        &ctx.wrapper_dir.join("vst3sdk").join("CMakeLists.txt"),
        "VST3 SDK submodule",
    )
}

pub(crate) fn ensure_au_sdk_input(ctx: &BuildContext) -> Result<()> {
    ensure_exists(
        &ctx.wrapper_dir
            .join("AudioUnitSDK")
            .join("include")
            .join("AudioUnitSDK")
            .join("AudioUnitSDK.h"),
        "AudioUnitSDK submodule",
    )
}

pub(crate) fn ensure_aax_sdk_input(ctx: &BuildContext) -> Result<()> {
    aax_sdk_root(ctx).map(|_| ())
}

const AAX_SDK_HINT: &str = "Set NOVA_AAX_SDK (or AAX_SDK_ROOT; environment or .env) to the AAX SDK from Avid's developer portal, then retry. Nova never downloads or bundles it.";

/// The configured AAX SDK, checked to be one (it has `Interfaces/AAX.h`).
pub(crate) fn aax_sdk_root(ctx: &BuildContext) -> Result<PathBuf> {
    // `NOVA_AAX_SDK` is what the native backend's build script reads; `AAX_SDK_ROOT` is
    // the wrapper's name for the same SDK.
    let configured = ctx
        .settings
        .path("NOVA_AAX_SDK", &ctx.root)
        .or_else(|| ctx.settings.path("AAX_SDK_ROOT", &ctx.root));
    // Already resolved against the project root: clap-wrapper evaluates AAX_SDK_ROOT
    // inside its CMake project, where a relative path would mean something else.
    let root = configured.ok_or_else(|| format!("AAX SDK not found.\n{AAX_SDK_HINT}"))?;
    let header = root.join("Interfaces").join("AAX.h");
    if !header.exists() {
        return Err(format!("AAX SDK not found: {}\n{AAX_SDK_HINT}", header.display()).into());
    }
    Ok(root)
}
