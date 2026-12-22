//! Every platform's rules run here, whichever machine runs the tests.

use super::*;
use crate::identity::{host_from_reported_name, host_from_wrapper_if_needed};

fn macos(path: &str) -> DetectedHost {
    detect_host_on(Platform::Macos, path)
}

fn windows(path: &str) -> DetectedHost {
    detect_host_on(Platform::Windows, path)
}

#[test]
fn the_wrapper_format_is_read_from_the_clap_host_name() {
    assert_eq!(
        LoadedFormat::from_clap_host_name("Cubase LE AI Elements (CLAP-as-VST3)"),
        LoadedFormat::Vst3
    );
    assert_eq!(
        LoadedFormat::from_clap_host_name("Logic Pro (CLAP-as-AU)"),
        LoadedFormat::Auv2
    );
    assert_eq!(
        LoadedFormat::from_clap_host_name("Native CLAP"),
        LoadedFormat::Clap
    );
}

#[test]
fn detects_runtime_os_version() {
    let os_version = SystemContext::detect()
        .os_version
        .expect("runtime OS version should be available");
    let os_version = os_version.trim();
    assert!(!os_version.is_empty());

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        assert!(os_version.chars().any(|ch| ch.is_ascii_digit()));
        assert!(os_version.contains('.'));
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        assert!(os_version.chars().any(|ch| ch.is_ascii_alphanumeric()));
    }
}

#[test]
fn macos_hosts_are_known_by_bundle_and_executable() {
    let live = macos("/Applications/Ableton Live 11 Suite.app/Contents/MacOS/Live");
    assert_eq!(live.display_name, "Ableton Live 11");
    assert_eq!(live.family, HostFamily::AbletonLive);
    assert_eq!(live.version, Some(HostVersion::major(11)));

    let luna = macos("/Applications/LUNA.app/Contents/MacOS/LUNA");
    assert_eq!(luna.display_name, "LUNA");
    assert_eq!(luna.family, HostFamily::Luna);
}

#[test]
fn detects_studio_one_under_both_names_on_macos() {
    let studio_pro = macos("/Applications/Fender Studio Pro 8.app/Contents/MacOS/Studio Pro");
    assert_eq!(studio_pro.family, HostFamily::StudioOne);
    assert_eq!(studio_pro.display_name, "Fender Studio Pro");

    let studio_one = macos("/Applications/Studio One 7.app/Contents/MacOS/Studio One");
    assert_eq!(studio_one.family, HostFamily::StudioOne);
    assert_eq!(studio_one.display_name, "Studio One");

    // The name is matched on the executable, so FL Studio's edition in its path doesn't count.
    let fl = macos("/Applications/FL Studio Producer Edition.app/Contents/MacOS/OsxFL");
    assert_eq!(fl.family, HostFamily::FlStudio);

    // A wrapper's host name alone is enough.
    let wrapped = host_from_wrapper_if_needed(
        Platform::Macos,
        macos("/Library/Audio/Plug-Ins/helper"),
        LoadedFormat::Vst3,
        Some("Studio Pro (CLAP-as-VST3)"),
    );
    assert_eq!(wrapped.family, HostFamily::StudioOne);
    assert_eq!(wrapped.display_name, "Fender Studio Pro");

    // A native backend passes the name the host reports as it is, with no suffix.
    let native = host_from_reported_name(
        Platform::Macos,
        macos("/Library/Audio/Plug-Ins/helper"),
        Some("Studio Pro"),
    );
    assert_eq!(native, wrapped);
}

#[test]
fn wrapper_name_preserves_a_version_detected_from_the_same_host_process() {
    let detected = macos("/Applications/Cubase 10.app/Contents/MacOS/Cubase");
    let resolved = host_from_wrapper_if_needed(
        Platform::Macos,
        detected,
        LoadedFormat::Vst3,
        Some("Cubase (CLAP-as-VST3)"),
    );
    assert_eq!(resolved.family, HostFamily::SteinbergCubase);
    assert_eq!(resolved.version, Some(HostVersion::major(10)));
}

#[test]
fn recognizes_apple_daws_hosted_by_the_au_service() {
    let path = "/System/Library/Frameworks/AudioToolbox.framework/XPCServices/AUHostingServiceXPC_arrow.xpc/Contents/MacOS/AUHostingServiceXPC_arrow";
    for (name, expected) in [
        (
            "GarageBand 10.4.8 (CLAP-as-AUv2)",
            HostFamily::AppleGarageBand,
        ),
        ("Logic Pro 11.0 (CLAP-as-AUv2)", HostFamily::AppleLogic),
        ("MainStage 3 (CLAP-as-AUv2)", HostFamily::AppleMainStage),
        ("GarageBand Helper 1 (CLAP-as-VST3)", HostFamily::Unknown),
        ("GarageBandHelper 1 (CLAP-as-AUv2)", HostFamily::Unknown),
        ("GarageBand Helper 1 (CLAP-as-AUv2)", HostFamily::Unknown),
        ("CLAP-as-AUv2", HostFamily::Unknown),
    ] {
        let detected = host_from_wrapper_if_needed(
            Platform::Macos,
            macos(path),
            LoadedFormat::from_clap_host_name(name),
            Some(name),
        );
        assert_eq!(detected.family, expected, "{name}");
        assert_eq!(detected.process_path, path);
        assert_eq!(detected.process_name, "AUHostingServiceXPC_arrow");
    }

    // A scanner keeps its process identity.
    let detected = host_from_wrapper_if_needed(
        Platform::Macos,
        macos("/usr/bin/auvaltool"),
        LoadedFormat::Auv2,
        Some("GarageBand 10.4.8 (CLAP-as-AUv2)"),
    );
    assert_eq!(detected.family, HostFamily::AppleAuval);
}

#[test]
fn host_identifier_can_arrive_after_initial_detection() {
    let (context, writer) = HostContext::new(
        detect_host_from_path("/some/unknown-host"),
        LoadedFormat::Auv2,
        SystemContext::detect(),
    );
    // Products keep clones from instance creation; they must observe later identifiers.
    let product_clone = context.clone();
    assert_eq!(product_clone.host().family, HostFamily::Unknown);
    writer.set(Some("com.apple.garageband".into()));
    assert_eq!(product_clone.host().family, HostFamily::AppleGarageBand);
    writer.set(Some("com.apple.logic.pro".into()));
    assert_eq!(context.host().family, HostFamily::AppleLogic);
    writer.set(Some("unrecognized".into()));
    assert_eq!(context.host().family, HostFamily::Unknown);
    writer.set(None);
    assert_eq!(context.host().family, HostFamily::Unknown);

    let (other_format, writer) = HostContext::new(
        detect_host_from_path("/some/unknown-host"),
        LoadedFormat::Vst3,
        SystemContext::detect(),
    );
    writer.set(Some("com.apple.garageband".into()));
    assert_eq!(other_format.host().family, HostFamily::Unknown);

    // A validator hosted by an application keeps its process role. Build the host directly
    // because the executable-path tables only recognize auval on macOS.
    let (validator, writer) = HostContext::new(
        DetectedHost {
            display_name: "Apple auval".into(),
            process_name: "auvaltool".into(),
            process_path: "/usr/bin/auvaltool".into(),
            family: HostFamily::AppleAuval,
            version: None,
        },
        LoadedFormat::Auv2,
        SystemContext::detect(),
    );
    writer.set(Some("com.apple.garageband".into()));
    assert_eq!(validator.host().family, HostFamily::AppleAuval);
}

#[test]
fn windows_hosts_are_known_by_folder_and_executable() {
    let cubase = windows(r"C:\Program Files\Steinberg\Cubase 10\vst2xscanner.exe");
    assert_eq!(cubase.display_name, "Steinberg Cubase 10");
    assert_eq!(cubase.family, HostFamily::SteinbergCubase);
    assert_eq!(cubase.version, Some(HostVersion::major(10)));

    let live = windows(r"C:\Program Files\Ableton\Live 11 Suite\Program\Live 11.exe");
    assert_eq!(live.display_name, "Ableton Live 11");

    let studio_pro = windows(r"C:\Program Files\Fender\Studio Pro 8\Studio Pro.exe");
    assert_eq!(studio_pro.family, HostFamily::StudioOne);
    assert_eq!(studio_pro.display_name, "Fender Studio Pro");
    let studio_one = windows(r"C:\Program Files\PreSonus\Studio One 7\Studio One.exe");
    assert_eq!(studio_one.family, HostFamily::StudioOne);
    assert_eq!(studio_one.display_name, "Studio One");
}

#[test]
fn linux_hosts_are_known_by_executable() {
    let pluginval = detect_host_on(Platform::Other, "/usr/bin/pluginval");
    assert_eq!(pluginval.display_name, "pluginval");
    assert_eq!(pluginval.family, HostFamily::Pluginval);
}

#[test]
fn validators_are_table_entries_on_every_platform() {
    for (platform, path, family, name) in [
        (
            Platform::Macos,
            "/usr/local/bin/clap-validator",
            HostFamily::Validator,
            "Validator",
        ),
        (
            Platform::Windows,
            r"C:\VST3 SDK\bin\Validator.exe",
            HostFamily::Validator,
            "Validator",
        ),
        (
            Platform::Macos,
            "/Applications/AAX Validator/aaxval_dsh",
            HostFamily::AaxValidator,
            "AAX Validator",
        ),
        (
            Platform::Other,
            "/work/nova/target/debug/xtask",
            HostFamily::NovaXtask,
            "Nova xtask",
        ),
    ] {
        let detected = detect_host_on(platform, path);
        assert_eq!(detected.family, family, "{path}");
        assert_eq!(detected.display_name, name, "{path}");
        assert!(detected.is_validation_or_scan_host(), "{path}");
    }
    // `aaxval_` counts at the start of the name only.
    let other = detect_host_on(Platform::Macos, "/usr/local/bin/my_aaxval_tool");
    assert_eq!(other.family, HostFamily::Unknown);
    assert!(!other.is_validation_or_scan_host());
}

#[test]
fn unknown_hosts_stay_unknown() {
    let detected = detect_host_from_path("/Applications/SomeHost.app/Contents/MacOS/SomeHost");
    assert_eq!(detected.display_name, "Unknown");
    assert_eq!(detected.family, HostFamily::Unknown);
}

#[test]
fn reads_os_version_from_sysctl_bytes() {
    assert_eq!(version_from_sysctl(b"26.4.1\0"), Some("26.4.1".to_string()));
    assert_eq!(version_from_sysctl(b"15.0"), Some("15.0".to_string()));
}

#[test]
fn missing_or_empty_os_version_is_unknown() {
    assert_eq!(version_from_sysctl(b""), None);
    assert_eq!(version_from_sysctl(b"\0"), None);
    assert_eq!(version_from_sysctl(&[0xff, 0xfe, 0]), None);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_version_matches_sw_vers() {
    let output = std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .expect("sw_vers runs on macOS");
    let expected = String::from_utf8(output.stdout).unwrap().trim().to_string();
    assert_eq!(detect_macos_version(), Some(expected));
}

#[test]
fn versions_are_read_for_any_release_not_a_fixed_list() {
    for (path, name, version) in [
        (
            "/Applications/Ableton Live 12 Suite.app/Contents/MacOS/Live",
            "Ableton Live 12",
            HostVersion::major(12),
        ),
        (
            "/Applications/Cubase 14.app/Contents/MacOS/Cubase 14",
            "Steinberg Cubase 14",
            HostVersion::major(14),
        ),
        (
            "/Applications/Cubase 10.5.app/Contents/MacOS/Cubase 10.5",
            "Steinberg Cubase 10.5",
            HostVersion::major_minor(10, 5),
        ),
        (
            "/Applications/Nuendo 13.app/Contents/MacOS/Nuendo 13",
            "Steinberg Nuendo 13",
            HostVersion::major(13),
        ),
    ] {
        let host = macos(path);
        assert_eq!(host.display_name, name);
        assert_eq!(host.version, Some(version));
    }
    let cubase = windows(r"C:\Program Files\Steinberg\Cubase 13\Cubase13.exe");
    assert_eq!(cubase.display_name, "Steinberg Cubase 13");
    let cubase = windows(r"C:\Program Files\Steinberg\Cubase8.5.exe");
    assert_eq!(cubase.version, Some(HostVersion::major_minor(8, 5)));

    // No number, no version: the plain rule still names the host.
    let live = macos("/Applications/Live.app/Contents/MacOS/Live");
    assert_eq!(live.display_name, "Ableton Live");
    assert_eq!(live.version, None);
}

#[test]
fn a_rule_applies_only_on_its_platforms() {
    // Apple's hosts exist on macOS alone.
    assert_eq!(
        macos("/Applications/Logic Pro.app/Contents/MacOS/Logic Pro").family,
        HostFamily::AppleLogic
    );
    assert_eq!(
        windows(r"C:\Tools\LogicAnalyzer.exe").family,
        HostFamily::Unknown
    );
    // FL Studio's Windows executable is known by its prefix, its macOS one by name.
    assert_eq!(
        windows(r"C:\Program Files\Image-Line\FL Studio 21\FL64.exe").family,
        HostFamily::FlStudio
    );
    assert_eq!(macos("/usr/local/bin/FLTool").family, HostFamily::Unknown);
    assert_eq!(
        detect_host_on(Platform::Other, "/usr/bin/ardour8").family,
        HostFamily::Ardour
    );
    assert_eq!(macos("/usr/local/bin/ardour8").family, HostFamily::Unknown);
}

#[test]
fn file_names_follow_each_platforms_separators() {
    assert_eq!(
        Platform::Windows.file_name(r"C:\a\b\Live 11.exe"),
        "Live 11.exe"
    );
    assert_eq!(
        Platform::Windows.file_name("C:/a/b/reaper.exe"),
        "reaper.exe"
    );
    assert_eq!(
        Platform::Macos.file_name("/Applications/X.app/Contents/MacOS/X"),
        "X"
    );
    assert_eq!(Platform::Macos.file_name(r"/tmp/odd\name"), r"odd\name");
    assert_eq!(Platform::Other.file_name("pluginval"), "pluginval");
    assert_eq!(Platform::Other.file_name(""), "");
}

#[test]
fn the_cubase_bridge_is_its_one_release() {
    let bridge = windows(r"C:\Program Files\Steinberg\VSTBridgeApp.exe");
    assert_eq!(bridge.family, HostFamily::SteinbergCubaseBridged);
    assert_eq!(bridge.display_name, "Steinberg Cubase 5 Bridged");
    assert_eq!(bridge.version, Some(HostVersion::major(5)));
}
