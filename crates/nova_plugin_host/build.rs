//! Builds the LV2 log feature's C side (`lv2/log_shim.c`: its functions take C variable
//! arguments), and the VST3 hosting shim (`vst3/shim.cpp`) with the vendored VST3 SDK's
//! hosting helpers (MIT, `vendor/clap_wrapper_builder/vst3sdk`) when the `vst3` feature is
//! on.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=lv2/log_shim.c");
    println!("cargo:rerun-if-changed=vst3/shim.cpp");
    cc::Build::new()
        .file("lv2/log_shim.c")
        .warnings(true)
        .compile("nova_lv2_log");
    if std::env::var_os("CARGO_FEATURE_VST3").is_none() {
        return;
    }
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let sdk = manifest.join("../../vendor/clap_wrapper_builder/vst3sdk");
    if !sdk.join("pluginterfaces/base/funknown.cpp").exists() {
        panic!(
            "the VST3 SDK isn't checked out at {} (git submodule update --init \
             vendor/clap_wrapper_builder/vst3sdk), or build without the `vst3` feature",
            sdk.display()
        );
    }
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let mut sources = vec![
        "pluginterfaces/base/conststringtable.cpp",
        "pluginterfaces/base/coreiids.cpp",
        "pluginterfaces/base/funknown.cpp",
        "pluginterfaces/base/ustring.cpp",
        "base/source/baseiids.cpp",
        "base/source/fbuffer.cpp",
        "base/source/fdebug.cpp",
        "base/source/fobject.cpp",
        "base/source/fstring.cpp",
        "base/source/updatehandler.cpp",
        "base/thread/source/flock.cpp",
        "public.sdk/source/common/commoniids.cpp",
        "public.sdk/source/common/commonstringconvert.cpp",
        "public.sdk/source/common/memorystream.cpp",
        "public.sdk/source/vst/hosting/connectionproxy.cpp",
        "public.sdk/source/vst/hosting/eventlist.cpp",
        "public.sdk/source/vst/hosting/hostclasses.cpp",
        "public.sdk/source/vst/hosting/module.cpp",
        "public.sdk/source/vst/hosting/pluginterfacesupport.cpp",
        "public.sdk/source/vst/utility/stringconvert.cpp",
        "public.sdk/source/vst/vstpresetfile.cpp",
        "public.sdk/source/vst/vstinitiids.cpp",
    ];
    match target_os.as_str() {
        "macos" => sources.push("public.sdk/source/common/threadchecker_mac.mm"),
        "windows" => {
            sources.push("public.sdk/source/vst/hosting/module_win32.cpp");
            sources.push("public.sdk/source/common/threadchecker_win32.cpp");
            // SHGetKnownFolderPath / CoTaskMemFree in the module loader, and
            // CharUpper / CharLower in fstring.cpp. Declared here, as no Rust dependency
            // links the whole of user32 (windows-link imports only the functions it calls).
            println!("cargo:rustc-link-lib=shell32");
            println!("cargo:rustc-link-lib=ole32");
            println!("cargo:rustc-link-lib=user32");
        }
        _ => {
            sources.push("public.sdk/source/vst/hosting/module_linux.cpp");
            sources.push("public.sdk/source/common/threadchecker_linux.cpp");
        }
    }
    // A build without Rust's debug assertions compiles out the SDK's C++ `assert`s too, and
    // with them the `__FILE__` paths of the build machine; any other `__FILE__` names the
    // SDK's folder as `vst3sdk` (GCC and Clang).
    let release = std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none();
    let prefix_map = format!("-ffile-prefix-map={}=vst3sdk", sdk.display());
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .include(&sdk)
        .define("RELEASE", "1")
        .warnings(false)
        .flag_if_supported(&prefix_map)
        .file(manifest.join("vst3/shim.cpp"));
    if release {
        build.define("NDEBUG", None);
    }
    if std::env::var_os("CARGO_FEATURE_VST3_TEST_SUPPORT").is_some() {
        build.define("NOVA_VST3_TEST_SUPPORT", "1");
    }
    for source in &sources {
        build.file(sdk.join(source));
    }
    if target_os == "macos" {
        // Match Rust's deployment target, so the linker doesn't warn about newer objects.
        let target = std::env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "11.0".into());
        build.flag(format!("-mmacosx-version-min={target}"));
        // The module loader is Objective-C++ with ARC.
        let mut mac = cc::Build::new();
        mac.cpp(true)
            .std("c++17")
            .include(&sdk)
            .define("RELEASE", "1")
            .warnings(false)
            .flag("-fobjc-arc")
            .flag(format!("-mmacosx-version-min={target}"))
            .flag(&prefix_map)
            .file(sdk.join("public.sdk/source/vst/hosting/module_mac.mm"));
        if release {
            mac.define("NDEBUG", None);
        }
        mac.compile("nova_vst3_module");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    }
    build.compile("nova_vst3_shim");
}
