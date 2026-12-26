//! Nova's build step, then the C++ editor for the target's platform.

use std::env;
use std::path::PathBuf;

fn main() -> Result<(), env::VarError> {
    nova::build::nova_plugin_build();

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let include = manifest.join("../../../crates/nova_plugin/include");
    let os = env::var("CARGO_CFG_TARGET_OS")?;
    println!("cargo:rerun-if-changed=cpp");
    println!("cargo:rerun-if-changed={}", include.display());
    println!("cargo:rerun-if-changed=tests/abi_layout.c");
    println!("cargo:rerun-if-changed=tests/panel_hooks.cpp");

    // Clippy for another OS (the Windows compile check from macOS and Linux) has no C++
    // cross compiler, and a check never links: it checks the Rust alone. A native build,
    // or clippy on the target's own OS, compiles the C++ as usual.
    let clippy =
        env::var("RUSTC_WORKSPACE_WRAPPER").is_ok_and(|wrapper| wrapper.contains("clippy"));
    if clippy && env::var("HOST") != env::var("TARGET") {
        return Ok(());
    }

    // The header's layout as a C compiler sees it, for tests/abi_layout.rs. Not linked
    // into the plugin: only the test names the library.
    cc::Build::new()
        .file("tests/abi_layout.c")
        .include(&include)
        .cargo_metadata(false)
        .compile("nova_abi_layout");
    println!("cargo:rustc-link-search=native={}", env::var("OUT_DIR")?);

    let view = match os.as_str() {
        "macos" => "cpp/view_macos.mm",
        "windows" => "cpp/view_windows.cpp",
        "linux" => "cpp/view_x11.cpp",
        // No editor elsewhere (`Dsp::editor` is compiled out to match).
        _ => return Ok(()),
    };
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .include(&include)
        .files(["cpp/editor.cpp", "cpp/panel.cpp", view])
        .warnings(true);
    if os == "windows" {
        build.flag_if_supported("/EHsc");
    } else {
        // Two plugins built from this code can share a process: keep every symbol private
        // to the binary, so neither binds to the other's copy.
        build
            .flag("-fvisibility=hidden")
            .flag("-fvisibility-inlines-hidden");
    }
    if os == "macos" {
        build.flag("-fobjc-arc");
    }
    // Release builds keep the build machine's folders out of the binary, as Rust's
    // `trim-paths` does for the Rust code: `assert`s are compiled out with Rust's debug
    // assertions, and any `__FILE__` is relative to this crate (GCC and Clang).
    if env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none() {
        build.define("NDEBUG", None);
    }
    build.flag_if_supported(format!("-ffile-prefix-map={}=.", manifest.display()));
    build.compile("nova_native_gain_cpp_editor");

    // The panel as C functions, for tests/panel.rs; its code comes from the library above.
    let mut hooks = cc::Build::new();
    hooks
        .cpp(true)
        .std("c++17")
        .include(&include)
        .file("tests/panel_hooks.cpp")
        .cargo_metadata(false)
        .warnings(true);
    if os == "windows" {
        hooks.flag_if_supported("/EHsc");
    }
    hooks.compile("nova_gain_cpp_panel_hooks");

    // After the editor's library, which uses them (linkers resolve left to right).
    match os.as_str() {
        "macos" => println!("cargo:rustc-link-lib=framework=AppKit"),
        "windows" => {
            println!("cargo:rustc-link-lib=user32");
            println!("cargo:rustc-link-lib=gdi32");
        }
        // Linked, so the plugin needs libX11 to load; every Linux desktop has it.
        _ => println!("cargo:rustc-link-lib=X11"),
    }
    Ok(())
}
