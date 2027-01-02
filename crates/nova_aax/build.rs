//! Generates the AAX bindings from the developer's own SDK into `OUT_DIR`.
//!
//! With `NOVA_AAX_SDK` (or `AAX_SDK_ROOT`) set, the bindings are written to
//! `OUT_DIR/aax_sys.rs` and `cfg(nova_aax_sdk)` turns the backend on;
//! `cfg(nova_aax_gui_scaling)` also when the SDK has the GUI scale factor (2.10). Without one the crate
//! builds as an empty shell, so workspace builds work without the SDK, and a plugin that asks
//! for AAX gets a compile error saying how to set it. A path that is set but holds no SDK
//! fails the build here.

use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(nova_aax_sdk)");
    println!("cargo::rustc-check-cfg=cfg(nova_aax_gui_scaling)");
    for name in nova_aax_gen::SDK_ENV {
        println!("cargo::rerun-if-env-changed={name}");
    }
    println!("cargo::rerun-if-env-changed=LIBCLANG_PATH");
    let Some(root) = nova_aax_gen::sdk_from_env() else {
        return;
    };
    let root = if root.is_relative() {
        // `.env` and CI paths are relative to the repository root.
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(root)
    } else {
        root
    };
    match generate(root) {
        Ok(()) => println!("cargo::rustc-cfg=nova_aax_sdk"),
        // Cargo fails the build with the message; a directive is one line.
        Err(error) => println!("cargo::error={}", error.to_string().replace('\n', " ")),
    }
}

fn generate(root: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    nova_aax_gen::check_sdk(&root)?;
    for read in ["Interfaces", nova_aax_gen::MASTER_BYPASS_SOURCE] {
        println!("cargo::rerun-if-changed={}", root.join(read).display());
    }
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let mut config =
        nova_aax_gen::Config::new(root, nova_aax_gen::CxxAbi::for_target_env(&target_env));
    if let Ok(target) = std::env::var("TARGET") {
        config.clang_args.push(format!("--target={target}"));
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && let Some(sysroot) = macos_sdk()
    {
        config.clang_args.push("-isysroot".into());
        config.clang_args.push(sysroot);
    }
    let bindings = nova_aax_gen::generate(&config)?;
    let out = PathBuf::from(std::env::var("OUT_DIR")?).join("aax_sys.rs");
    std::fs::write(&out, &bindings.source)
        .map_err(|error| format!("writing the AAX bindings to {}: {error}", out.display()))?;
    // The GUI answers the host's scale factor when the SDK has it (2.10 and later).
    if bindings.gui_scaling {
        println!("cargo::rustc-cfg=nova_aax_gui_scaling");
    }
    if let Some(why) = bindings.gui_scaling_unsupported {
        println!("cargo::warning=the AAX GUI scale factor is left out: {why}");
    }
    Ok(())
}

/// The macOS SDK libclang compiles the headers against (their `<memory>` include).
fn macos_sdk() -> Option<String> {
    let output = std::process::Command::new("xcrun")
        .args(["--sdk", "macosx", "--show-sdk-path"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}
