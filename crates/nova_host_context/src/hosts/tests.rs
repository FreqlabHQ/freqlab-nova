//! The table, rule by rule, and the names that must not match it.

use super::*;
use Platform::{Macos, Other, Windows};

fn first(platform: Platform, path: &str) -> Option<(usize, HostMatch)> {
    let file_name = platform.file_name(path);
    let application = platform.application(path);
    let (index, ..) = first_rule(platform, application, file_name)?;
    Some((index, match_host(platform, application, file_name)?))
}

fn family(platform: Platform, path: &str) -> Option<HostFamily> {
    first(platform, path).map(|(_, matched)| matched.family)
}

/// One executable per rule, in the table's order: the rule it is listed for must be the
/// first that matches it, so no rule is dead behind an earlier one.
#[rustfmt::skip]
const ONE_PATH_PER_RULE: &[(Platform, &str, HostFamily, &str)] = &[
    (Macos, "/usr/local/bin/clap-validator", F::Validator, "Validator"),
    (Macos, "/Applications/AAX Validator/CommandLineTools/aaxval_dsh", F::AaxValidator, "AAX Validator"),
    (Other, "/work/nova/target/debug/xtask", F::NovaXtask, "Nova xtask"),
    (Macos, "/Applications/VST Live Pro.app/Contents/MacOS/VST Live Pro", F::SteinbergVstLive, "Steinberg VST Live"),
    (Windows, r"C:\Program Files\Steinberg\VST Live 2\VST Live 2.exe", F::SteinbergVstLive, "Steinberg VST Live"),
    (Macos, "/Applications/Final Cut Pro.app/Contents/MacOS/Final Cut Pro", F::AppleFinalCut, "Final Cut"),
    (Macos, "/Applications/Final Cut Pro Trial.app/Contents/MacOS/Final Cut Pro Trial", F::AppleFinalCut, "Final Cut"),
    (Macos, "/Applications/Ableton Live 11 Suite.app/Contents/MacOS/Live", F::AbletonLive, "Ableton Live 11"),
    (Windows, r"C:\ProgramData\Ableton\Live 11 Suite\Program\Ableton Live 11 Suite.exe", F::AbletonLive, "Ableton Live 11"),
    (Macos, "/Applications/Live.app/Contents/MacOS/Live", F::AbletonLive, "Ableton Live"),
    (Windows, r"C:\ProgramData\Ableton\Live Suite\Program\Ableton Live Suite.exe", F::AbletonLive, "Ableton Live"),
    (Macos, "/Applications/Adobe Audition 2024/Adobe Audition 2024.app/Contents/MacOS/Adobe Audition 2024", F::AdobeAudition, "Adobe Audition"),
    (Windows, r"C:\Program Files\Adobe\Adobe Premiere Pro 2024\Adobe Premiere Pro.exe", F::AdobePremiere, "Adobe Premiere"),
    (Macos, "/Applications/GarageBand.app/Contents/MacOS/GarageBand", F::AppleGarageBand, "Apple GarageBand"),
    (Macos, "/Applications/Logic Pro X.app/Contents/MacOS/Logic Pro X", F::AppleLogic, "Apple Logic"),
    (Macos, "/Applications/MainStage.app/Contents/MacOS/MainStage", F::AppleMainStage, "Apple MainStage"),
    (Macos, "/Applications/Utilities/AU Lab.app/Contents/MacOS/AU Lab", F::AppleAuLab, "AU Lab"),
    (Macos, "/Applications/Pro Tools.app/Contents/MacOS/Pro Tools", F::ProTools, "ProTools"),
    (Windows, r"C:\Program Files\Avid\Pro Tools\ProTools.exe", F::ProTools, "ProTools"),
    (Windows, r"C:\Program Files\Cakewalk\SONAR 8 Producer Edition\SONARPDR.exe", F::CakewalkSonar, "Cakewalk Sonar 8"),
    (Windows, r"C:\Program Files\Cakewalk\SONAR Platinum\SONARPLT.exe", F::CakewalkSonar, "Cakewalk Sonar"),
    (Windows, r"C:\Program Files\Cakewalk\Cakewalk Core\Cakewalk.exe", F::CakewalkByBandlab, "Cakewalk by Bandlab"),
    (Other, "/usr/bin/Waveform13", F::TracktionWaveform, "Tracktion Waveform"),
    (Windows, r"C:\Program Files\Tracktion 7\Tracktion64.exe", F::Tracktion, "Tracktion 7"),
    (Macos, "/Applications/Tracktion.app/Contents/MacOS/Tracktion", F::Tracktion, "Tracktion"),
    (Windows, r"C:\Program Files\REAPER (x64)\reaper.exe", F::Reaper, "Reaper"),
    (Macos, "/Applications/Nuendo 13.app/Contents/MacOS/Nuendo 13", F::SteinbergNuendo, "Steinberg Nuendo 13"),
    (Macos, "/Applications/Nuendo.app/Contents/MacOS/Nuendo", F::SteinbergNuendo, "Steinberg Nuendo"),
    (Windows, r"C:\Program Files\Steinberg\Cubase 13\Cubase13.exe", F::SteinbergCubase, "Steinberg Cubase 13"),
    (Windows, r"C:\Program Files\Steinberg\Cubase 10\vst2xscanner.exe", F::SteinbergCubase, "Steinberg Cubase 10"),
    (Macos, "/Applications/Cubase LE AI Elements 13.app/Contents/MacOS/Cubase LE AI Elements 13", F::SteinbergCubase, "Steinberg Cubase"),
    (Windows, r"C:\Program Files\Steinberg\VSTBridgeApp.exe", F::SteinbergCubaseBridged, "Steinberg Cubase 5 Bridged"),
    (Windows, r"C:\Program Files\Steinberg\WaveLab 6\WaveLab.exe", F::SteinbergWavelab, "Steinberg Wavelab 6"),
    (Windows, r"C:\Program Files\Steinberg\Nuendo 13\Nuendo13.exe", F::SteinbergNuendo, "Steinberg Nuendo"),
    (Macos, "/Applications/WaveLab Pro 12.app/Contents/MacOS/WaveLab Pro 12", F::SteinbergWavelab, "Steinberg Wavelab"),
    (Windows, r"C:\Program Files\Steinberg\Dorico5\Dorico5.exe", F::SteinbergDorico, "Steinberg Dorico"),
    (Macos, "/Applications/Steinberg/VSTAudioEngine5.app/Contents/MacOS/VSTAudioEngine5", F::SteinbergDorico, "Steinberg Dorico"),
    (Macos, "/Applications/WaveBurner.app/Contents/MacOS/WaveBurner", F::WaveBurner, "WaveBurner"),
    (Windows, r"C:\Program Files\Steinberg\VST3PluginTestHost\VST3PluginTestHost.exe", F::SteinbergTestHost, "Steinberg TestHost"),
    (Windows, r"C:\Program Files\Muse Research\rm-host.exe", F::MuseReceptor, "Muse Receptor"),
    (Macos, "/Applications/Digital Performer.app/Contents/MacOS/Digital Performer", F::DigitalPerformer, "DigitalPerformer"),
    (Macos, "/Applications/Reason 12.app/Contents/MacOS/Reason", F::Reason, "Reason"),
    (Macos, "/Applications/Fender Studio Pro 8.app/Contents/MacOS/Studio Pro", F::StudioOne, "Fender Studio Pro"),
    (Windows, r"C:\Program Files\PreSonus\Studio One 7\Studio One.exe", F::StudioOne, "Studio One"),
    (Macos, "/Applications/Renoise.app/Contents/MacOS/Renoise", F::Renoise, "Renoise"),
    (Macos, "/Applications/DaVinci Resolve/DaVinci Resolve.app/Contents/MacOS/Resolve", F::DaVinciResolve, "DaVinci Resolve"),
    (Other, "/opt/bitwig-studio/bin/BitwigAudioEngine-X64-AVX2", F::BitwigStudio, "Bitwig Studio"),
    (Windows, r"C:\Program Files\Bitwig Studio\5.2\bin\BitwigPluginHost-X64-SSE41.exe", F::BitwigStudio, "Bitwig Studio"),
    (Macos, "/Applications/FL Studio 21.app/Contents/MacOS/OsxFL", F::FlStudio, "FL Studio"),
    (Windows, r"C:\Program Files\Image-Line\FL Studio 21\System\Tools\ilbridge.exe", F::FlStudio, "FL Studio"),
    (Other, "/opt/Ardour-8.6.0/bin/ardour-8.6.0", F::Ardour, "Ardour"),
    (Other, "/usr/bin/pluginval", F::Pluginval, "pluginval"),
    (Macos, "/Applications/AudioPluginHost.app/Contents/MacOS/AudioPluginHost", F::JuceAudioPluginHost, "JUCE AudioPluginHost"),
    (Macos, "/Applications/LUNA.app/Contents/MacOS/LUNA", F::Luna, "LUNA"),
    (Macos, "/Applications/Universal Audio/LUNA Beta.app/Contents/MacOS/LUNA", F::Luna, "LUNA"),
    (Macos, "/Applications/Native Instruments/Maschine 3/Maschine 3.app/Contents/MacOS/Maschine 3", F::NiMaschine, "NI Maschine"),
    (Windows, r"C:\Program Files\Vienna Ensemble Pro\Vienna Ensemble Pro.exe", F::ViennaEnsemblePro, "Vienna Ensemble Pro"),
    (Macos, "/usr/bin/auvaltool", F::AppleAuval, "auval"),
    (Macos, "/System/Library/Frameworks/AudioToolbox.framework/XPCServices/com.apple.audio.InfoHelper.xpc/Contents/MacOS/com.apple.audio.InfoHelper", F::AppleInfoHelper, "com.apple.audio.InfoHelper"),
    (Windows, r"C:\Program Files (x86)\VB\Voicemeeter\VBVST_Scanner.exe", F::VbVstScanner, "VBVSTScanner"),
    (Windows, r"C:\Program Files\Merging Technologies\Pyramix\Pyramix.exe", F::Pyramix, "Pyramix"),
    (Windows, r"C:\Program Files\SADiE\SADiE6\Sadie.exe", F::Sadie, "SADiE"),
    (Windows, r"C:\Program Files\MAGIX\Sequoia 16\Sequoia_x64.exe", F::MagixSequoia, "Magix Sequoia"),
    (Windows, r"C:\Program Files\Image-Line\FL Studio 21\FL64.exe", F::FlStudio, "FL Studio"),
    (Windows, r"C:\Program Files\MAGIX\Samplitude Pro X8\Sam_x64.exe", F::MagixSamplitude, "Magix Samplitude"),
];

#[test]
fn every_rule_is_the_first_to_match_its_own_executable() {
    assert_eq!(ONE_PATH_PER_RULE.len(), HOST_RULES.len());
    for (index, &(platform, path, family, name)) in ONE_PATH_PER_RULE.iter().enumerate() {
        let (matched_by, matched) =
            first(platform, path).unwrap_or_else(|| panic!("{path} matched no rule"));
        assert_eq!(
            matched_by, index,
            "{path} (rule {:?})",
            HOST_RULES[index].needle
        );
        assert_eq!(matched.family, family, "{path}");
        assert_eq!(matched.display_name, name, "{path}");
        assert_eq!(HOST_RULES[index].family, family, "{path}");
    }
}

#[test]
fn steinbergs_other_hosts_and_the_new_sonar_are_known_by_the_names_they_report() {
    for (platform, path, expected) in [
        (
            Windows,
            r"C:\Program Files\Cakewalk\Sonar\Sonar.exe",
            F::CakewalkSonar,
        ),
        (
            Windows,
            r"C:\Program Files\BandLab\Sonar\Sonar.exe",
            F::CakewalkSonar,
        ),
        (Macos, "Dorico", F::SteinbergDorico),
        (Windows, "Dorico", F::SteinbergDorico),
        (Macos, "VST Live", F::SteinbergVstLive),
        (Windows, "VST Live", F::SteinbergVstLive),
    ] {
        assert_eq!(family(platform, path), Some(expected), "{path}");
    }
}

#[test]
fn a_host_name_inside_a_longer_word_is_not_that_host() {
    for (platform, path) in [
        (Macos, "/Applications/Olive.app/Contents/MacOS/Olive"),
        (Macos, "/Applications/Olive 2.app/Contents/MacOS/Olive"),
        (
            Macos,
            "/Applications/LiveProfessor 2.app/Contents/MacOS/LiveProfessor",
        ),
        (Windows, r"C:\Program Files\Olive\Olive 2.exe"),
        (Windows, r"C:\Program Files\Audiostrom\LiveProfessor 2.exe"),
        (
            Macos,
            "/Applications/LogicAnalyzer.app/Contents/MacOS/LogicAnalyzer",
        ),
        (Macos, "/Applications/Treason.app/Contents/MacOS/Treason"),
        (Macos, "/Applications/Lunacy.app/Contents/MacOS/Lunacy"),
        (
            Windows,
            r"C:\Program Files\IK Multimedia\SampleTank 4\SampleTank 4.exe",
        ),
        (Windows, r"C:\Program Files\Flux\Flux.exe"),
        (Windows, r"C:\Tools\WaveformEditor.exe"),
        (Windows, r"C:\Tools\Grimreaper.exe"),
    ] {
        assert_eq!(family(platform, path), None, "{path}");
    }
}

#[test]
fn digits_and_punctuation_may_touch_a_host_name() {
    for (platform, path, expected) in [
        (
            Windows,
            r"C:\Program Files\REAPER\reaper_host64.exe",
            F::Reaper,
        ),
        (
            Windows,
            r"C:\Program Files\Image-Line\FL Studio 21\FL64 (scaled).exe",
            F::FlStudio,
        ),
        (
            Windows,
            r"C:\Program Files\Image-Line\FL Studio 21\FL.exe",
            F::FlStudio,
        ),
        (
            Windows,
            r"C:\Program Files\MAGIX\Samplitude Pro X8\Sam.exe",
            F::MagixSamplitude,
        ),
        (Other, "/usr/bin/ardour8", F::Ardour),
        (
            Macos,
            "/Applications/REAPER.app/Contents/MacOS/REAPER",
            F::Reaper,
        ),
    ] {
        assert_eq!(family(platform, path), Some(expected), "{path}");
    }
}

#[test]
fn on_macos_only_the_application_bundle_names_the_host() {
    // The folders above the bundle say where it is kept, not what it is.
    assert_eq!(
        family(Macos, "/Volumes/Live 2024/REAPER.app/Contents/MacOS/REAPER"),
        Some(F::Reaper)
    );
    assert_eq!(
        family(Macos, "/Users/me/Cubase 13 Projects/tools/SomeHost"),
        None
    );
    // The outermost bundle is the host; a helper nested in it belongs to it.
    let helper =
        "/Applications/Cubase 13.app/Contents/Helpers/vstscanner.app/Contents/MacOS/vstscanner";
    assert_eq!(Macos.application(helper), "Cubase 13.app");
    let (_, matched) = first(Macos, helper).unwrap();
    assert_eq!(matched.display_name, "Steinberg Cubase 13");

    assert_eq!(Macos.application("/usr/bin/auvaltool"), "");
    assert_eq!(
        Macos.application("/Applications/X.APP/Contents/MacOS/X"),
        "X.APP"
    );
    // A Windows host is named by its install folder, so the whole path counts there.
    let scanner = r"C:\Program Files\Steinberg\Cubase 10\vst2xscanner.exe";
    assert_eq!(Windows.application(scanner), scanner);
}

#[test]
fn a_version_is_read_only_after_a_whole_name() {
    assert_eq!(
        version_after("Ableton Live 11 Suite.app", "Live"),
        Some(HostVersion::major(11))
    );
    assert_eq!(
        version_after("Cubase10.5.exe", "Cubase"),
        Some(HostVersion::major_minor(10, 5))
    );
    assert_eq!(version_after("Olive 2.app", "Live"), None);
    assert_eq!(version_after("Live", "Live"), None);
    // A later occurrence can still carry it.
    assert_eq!(
        version_after("Olive and Live 9", "Live"),
        Some(HostVersion::major(9))
    );
}
