//! CMake arguments for the wrapper configure: generator choice and per-product values.

use std::env;
use std::ffi::OsString;

use super::wrapper::WrapperBuild;
use crate::Result;
use crate::commands::cmake::on_off;
use crate::context::BuildContext;
use crate::paths::check_file_name;
use crate::targets::Platform;
use nova_manifest::WindowsRuntime;

pub(super) fn push_cmake_arg(args: &mut Vec<OsString>, arg: impl Into<OsString>) {
    args.push(arg.into());
}

pub(super) fn cmake_generator(platform: Platform) -> Result<Option<String>> {
    match platform {
        Platform::Macos => Ok(platform.cmake_generator().map(ToOwned::to_owned)),
        Platform::Windows => windows_cmake_generator(),
        Platform::Linux => Ok(None),
    }
}

fn windows_cmake_generator() -> Result<Option<String>> {
    let generator = match env::var("NOVA_CMAKE_GENERATOR") {
        Ok(generator) => generator,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(error) => return Err(format!("NOVA_CMAKE_GENERATOR: {error}").into()),
    };
    let generator = generator.trim();
    // CMake finds the installed toolchain itself; -G only passes an explicit override.
    Ok((!generator.is_empty()).then(|| generator.to_owned()))
}

/// Adds `-D<key>=<value>` for text from plugin.toml. CMake splits a value at `;` wherever a
/// script uses it unquoted, so a value with one is refused instead of being passed on.
pub(super) fn push_cmake_text(args: &mut Vec<OsString>, key: &str, value: &str) -> Result<()> {
    if value.contains(';') {
        return Err(crate::error::manifest(format!(
            "{value:?} contains ';', which CMake reads as a list separator: the clap-wrapper build can't take it ({key})"
        )));
    }
    push_cmake_arg(args, format!("-D{key}={value}"));
    Ok(())
}

pub(super) fn add_wrapper_product_args(
    ctx: &BuildContext,
    args: &mut Vec<OsString>,
    build: WrapperBuild,
) -> Result<()> {
    push_cmake_arg(
        args,
        format!(
            "-DCLAP_WRAPPER_BUILDER_PRODUCT_COUNT={}",
            ctx.metadata.plugins.len()
        ),
    );
    push_cmake_arg(
        args,
        format!(
            "-DCLAP_WRAPPER_BUILDER_STATIC_CRT={}",
            on_off(ctx.metadata.windows_runtime == WindowsRuntime::Static)
        ),
    );
    for (index, plugin) in ctx.metadata.plugins.iter().enumerate() {
        if matches!(
            build,
            WrapperBuild::Plugins { au: true, .. } | WrapperBuild::Standalone
        ) {
            // The wrapper names each product's output file after the plugin.
            check_file_name("[plugin] name", &plugin.plugin_name)?;
        }
        match build {
            WrapperBuild::Plugins { au: true, .. } => {
                // CLAP/VST3/AAX read product descriptors from the Rust plugin factory.
                // AUv2 cannot, so only AUv2 builds need per-product output and
                // four-character AudioComponent identity values from here.
                push_cmake_text(
                    args,
                    &format!("CLAP_WRAPPER_BUILDER_PRODUCT_{index}_OUTPUT_NAME"),
                    &plugin.plugin_name,
                )?;
                push_cmake_text(
                    args,
                    &format!("CLAP_WRAPPER_BUILDER_PRODUCT_{index}_AUV2_TYPE"),
                    &plugin.auv2_type,
                )?;
                push_cmake_text(
                    args,
                    &format!("CLAP_WRAPPER_BUILDER_PRODUCT_{index}_AUV2_SUBTYPE"),
                    &plugin.auv2_subtype,
                )?;
            }
            WrapperBuild::Standalone => {
                // Each standalone app embeds the product ID it should host at
                // compile time; passing all standalone metadata keeps CMake from
                // choosing an implicit primary product.
                push_cmake_text(
                    args,
                    &format!("CLAP_WRAPPER_BUILDER_PRODUCT_{index}_OUTPUT_NAME"),
                    &plugin.plugin_name,
                )?;
                push_cmake_text(
                    args,
                    &format!("CLAP_WRAPPER_BUILDER_PRODUCT_{index}_PLUGIN_ID"),
                    &plugin.plugin_id,
                )?;
                push_cmake_text(
                    args,
                    &format!("CLAP_WRAPPER_BUILDER_PRODUCT_{index}_STANDALONE_NAME"),
                    &plugin.standalone_name,
                )?;
                push_cmake_arg(
                    args,
                    format!(
                        "-DCLAP_WRAPPER_BUILDER_PRODUCT_{index}_STANDALONE_AUDIO_INPUT={}",
                        on_off(plugin.standalone_audio_input)
                    ),
                );
            }
            WrapperBuild::Aax => {
                // The page table goes into the bundle's Resources folder.
                if let (Some(file), Some(dir)) =
                    (&plugin.aax_page_table, ctx.manifest_path.parent())
                {
                    push_cmake_arg(
                        args,
                        format!(
                            "-DCLAP_WRAPPER_BUILDER_PRODUCT_{index}_AAX_PAGE_TABLE={}",
                            dir.join(file).display()
                        ),
                    );
                }
            }
            WrapperBuild::Plugins { au: false, .. } => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_text_with_a_list_separator_or_a_path_is_refused() {
        let root = std::env::temp_dir();
        let mut ctx = BuildContext::for_tests(&root, Platform::Macos);
        let mut args = Vec::new();
        add_wrapper_product_args(&ctx, &mut args, WrapperBuild::Standalone).unwrap();
        assert!(args.contains(&OsString::from(
            "-DCLAP_WRAPPER_BUILDER_PRODUCT_0_STANDALONE_NAME=Test Plugin Standalone"
        )));

        for name in ["One;Two", "../Out", "a/b"] {
            ctx.metadata.plugins[0].plugin_name = name.into();
            for build in [
                WrapperBuild::Standalone,
                WrapperBuild::Plugins {
                    vst3: false,
                    au: true,
                },
            ] {
                let error = add_wrapper_product_args(&ctx, &mut Vec::new(), build).unwrap_err();
                assert_eq!(error.kinds(), [crate::ErrorKind::Manifest]);
            }
        }
    }
}
