//! The table of known hosts and the matcher that reads it.
//!
//! A host is recognised by its executable: a name in the file name, or in the application
//! it belongs to when the file name alone doesn't say (`…/Cubase 10/vst2xscanner.exe`).
//! The same table also reads the name a host reports through the plugin format. One table
//! serves every platform, with each rule marked for the platforms it applies to, so all of
//! it is compiled and tested on whichever machine runs the tests.
//!
//! A name counts as a word: `Live` is Ableton Live in `Ableton Live 11 Suite` and nothing
//! in `Olive` or `LiveProfessor`. The few names real executables run together with other
//! letters (`SONARPDR.exe`) are marked [`Test::Part`].
//!
//! The first matching rule wins, so a rule that reads a version stands before the plain
//! rule for the same host, and the shortest names (`FL`, `Sam`) stand last.

use crate::{HostFamily, HostVersion};

/// The operating systems the rules distinguish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Macos,
    Windows,
    /// Linux and the other Unix targets.
    Other,
}

impl Platform {
    pub(crate) const CURRENT: Self = if cfg!(target_os = "macos") {
        Self::Macos
    } else if cfg!(target_os = "windows") {
        Self::Windows
    } else {
        Self::Other
    };

    const fn bit(self) -> u8 {
        match self {
            Self::Macos => MAC,
            Self::Windows => WIN,
            Self::Other => UNIX,
        }
    }

    fn is_separator(self, c: char) -> bool {
        c == '/' || (self == Self::Windows && c == '\\')
    }

    /// The last component of `path`, by this platform's separators.
    pub(crate) fn file_name(self, path: &str) -> &str {
        let trimmed = path.trim_end_matches(|c| self.is_separator(c));
        trimmed
            .rsplit(|c| self.is_separator(c))
            .next()
            .unwrap_or(trimmed)
    }

    /// The part of an executable's `path` that names the application it belongs to. On
    /// macOS that is the outermost `.app` bundle's own name, and nothing for an executable
    /// outside a bundle: the folders above say where the application is kept
    /// (`/Volumes/Live 2024/`), not what it is. Elsewhere it is the whole path, since a
    /// Windows host is named by its install folder.
    pub(crate) fn application(self, path: &str) -> &str {
        if self != Self::Macos {
            return path;
        }
        path.split(|c| self.is_separator(c))
            .find(|component| {
                component
                    .len()
                    .checked_sub(APP_BUNDLE_SUFFIX.len())
                    .and_then(|at| component.get(at..))
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(APP_BUNDLE_SUFFIX))
            })
            .unwrap_or("")
    }
}

const APP_BUNDLE_SUFFIX: &str = ".app";

const MAC: u8 = 1;
const WIN: u8 = 2;
const UNIX: u8 = 4;

/// What a rule looks at.
#[derive(Clone, Copy)]
enum Subject {
    /// The application the executable belongs to ([`Platform::application`]).
    App,
    /// The executable's file name.
    File,
}

/// How a rule reads its subject. Every comparison ignores ASCII case. A word is the
/// needle with no ASCII letter directly before or after it; digits and punctuation may
/// touch it (`Cubase13.exe`, `reaper_host64`).
#[derive(Clone, Copy)]
enum Test {
    /// The needle appears as a word.
    Word,
    /// The needle appears anywhere, for a name executables run together with other
    /// letters.
    Part,
    /// The subject starts with the needle as a word (`FL64.exe`, not `Flux.exe`).
    FirstWord,
    /// The subject starts with the needle, whatever follows.
    Prefix,
    /// The needle appears, no letter before it, with a version number after it
    /// (`Live 11`, `Cubase10.5`). The host's name gains the version (`Ableton Live 11`).
    Versioned,
    /// The needle appears as a word, and only one release ever carried it.
    Release(HostVersion),
}

struct HostRule {
    platforms: u8,
    subject: Subject,
    test: Test,
    needle: &'static str,
    family: HostFamily,
    name: &'static str,
}

/// A host the table recognised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostMatch {
    pub(crate) family: HostFamily,
    pub(crate) display_name: String,
    pub(crate) version: Option<HostVersion>,
}

const fn rule(
    platforms: u8,
    subject: Subject,
    test: Test,
    needle: &'static str,
    family: HostFamily,
    name: &'static str,
) -> HostRule {
    HostRule {
        platforms,
        subject,
        test,
        needle,
        family,
        name,
    }
}

use HostFamily as F;
use Subject::{App, File};
use Test::{FirstWord, Part, Prefix, Release, Versioned, Word};

#[rustfmt::skip]
const HOST_RULES: &[HostRule] = &[
    // Validators first: a process that only checks plugins is one wherever it runs from,
    // and whatever its name is joined to (`MyVst3Validator`).
    rule(MAC | WIN | UNIX, File, Part, "validator", F::Validator, "Validator"),
    rule(MAC | WIN | UNIX, File, Prefix, "aaxval_", F::AaxValidator, "AAX Validator"),
    rule(MAC | WIN | UNIX, File, Word, "xtask", F::NovaXtask, "Nova xtask"),
    // Before Live's rules, which its name would match.
    rule(MAC, App, Word, "VST Live", F::SteinbergVstLive, "Steinberg VST Live"),
    rule(MAC | WIN, File, Word, "VST Live", F::SteinbergVstLive, "Steinberg VST Live"),
    rule(MAC, App, Word, "Final Cut Pro.app", F::AppleFinalCut, "Final Cut"),
    rule(MAC, App, Word, "Final Cut Pro Trial.app", F::AppleFinalCut, "Final Cut"),
    // The macOS executable is plain `Live`; the version is in the bundle's name.
    rule(MAC, App, Versioned, "Live", F::AbletonLive, "Ableton Live"),
    rule(WIN, File, Versioned, "Live", F::AbletonLive, "Ableton Live"),
    rule(MAC, File, Word, "Live", F::AbletonLive, "Ableton Live"),
    rule(WIN, File, Word, "Live ", F::AbletonLive, "Ableton Live"),
    rule(MAC | WIN, File, Word, "Audition", F::AdobeAudition, "Adobe Audition"),
    rule(MAC | WIN, File, Word, "Adobe Premiere", F::AdobePremiere, "Adobe Premiere"),
    rule(MAC, File, Word, "GarageBand", F::AppleGarageBand, "Apple GarageBand"),
    rule(MAC, File, Word, "Logic", F::AppleLogic, "Apple Logic"),
    rule(MAC, File, Word, "MainStage", F::AppleMainStage, "Apple MainStage"),
    rule(MAC, File, Word, "AU Lab", F::AppleAuLab, "AU Lab"),
    rule(MAC, File, Word, "Pro Tools", F::ProTools, "ProTools"),
    // `ProToolsLE.exe` too.
    rule(WIN, File, Part, "ProTools", F::ProTools, "ProTools"),
    rule(WIN, App, Versioned, "SONAR", F::CakewalkSonar, "Cakewalk Sonar"),
    // Each edition's executable adds its letters: `SONARPDR.exe`, `SONARPLT.exe`.
    rule(WIN, File, Part, "SONAR", F::CakewalkSonar, "Cakewalk Sonar"),
    rule(WIN, File, Word, "Cakewalk.exe", F::CakewalkByBandlab, "Cakewalk by Bandlab"),
    rule(MAC | WIN | UNIX, File, FirstWord, "Waveform", F::TracktionWaveform, "Tracktion Waveform"),
    rule(MAC | WIN, App, Versioned, "Tracktion", F::Tracktion, "Tracktion"),
    rule(MAC | WIN | UNIX, File, Word, "Tracktion", F::Tracktion, "Tracktion"),
    rule(MAC | WIN, File, Word, "reaper", F::Reaper, "Reaper"),
    rule(MAC, File, Versioned, "Nuendo", F::SteinbergNuendo, "Steinberg Nuendo"),
    rule(MAC, File, Word, "Nuendo", F::SteinbergNuendo, "Steinberg Nuendo"),
    // Cubase's helper processes (plugin scanners) run from its folder, so the folder counts.
    rule(MAC | WIN, File, Versioned, "Cubase", F::SteinbergCubase, "Steinberg Cubase"),
    rule(MAC | WIN, App, Versioned, "Cubase", F::SteinbergCubase, "Steinberg Cubase"),
    rule(MAC | WIN, File, Word, "Cubase", F::SteinbergCubase, "Steinberg Cubase"),
    rule(WIN, File, Release(HostVersion::major(5)), "VSTBridgeApp", F::SteinbergCubaseBridged, "Steinberg Cubase 5 Bridged"),
    rule(MAC | WIN, App, Versioned, "Wavelab", F::SteinbergWavelab, "Steinberg Wavelab"),
    rule(WIN, App, Word, "Nuendo", F::SteinbergNuendo, "Steinberg Nuendo"),
    rule(MAC | WIN, File, Word, "Wavelab", F::SteinbergWavelab, "Steinberg Wavelab"),
    rule(MAC | WIN, File, Word, "Dorico", F::SteinbergDorico, "Steinberg Dorico"),
    // Dorico's audio engine, where its plugins run (`VSTAudioEngine5`).
    rule(MAC | WIN, File, Prefix, "VSTAudioEngine", F::SteinbergDorico, "Steinberg Dorico"),
    rule(MAC, File, Word, "WaveBurner", F::WaveBurner, "WaveBurner"),
    // The SDK's host is `VST3PluginTestHost.exe`.
    rule(WIN, File, Part, "TestHost", F::SteinbergTestHost, "Steinberg TestHost"),
    rule(WIN, File, Word, "rm-host", F::MuseReceptor, "Muse Receptor"),
    rule(MAC | WIN, App, Word, "Digital Performer", F::DigitalPerformer, "DigitalPerformer"),
    rule(MAC | WIN, File, Word, "Reason", F::Reason, "Reason"),
    // Fender Studio Pro is Studio One's new name.
    rule(MAC | WIN, File, Word, "Studio Pro", F::StudioOne, "Fender Studio Pro"),
    rule(MAC | WIN, App, Word, "Studio One", F::StudioOne, "Studio One"),
    rule(MAC | WIN, File, Word, "Renoise", F::Renoise, "Renoise"),
    rule(MAC | WIN, File, Word, "Resolve", F::DaVinciResolve, "DaVinci Resolve"),
    // Plugins run in its engine and plugin-host processes: `BitwigAudioEngine-X64-AVX2`.
    rule(MAC | UNIX, File, Prefix, "Bitwig", F::BitwigStudio, "Bitwig Studio"),
    rule(WIN, App, Word, "Bitwig Studio", F::BitwigStudio, "Bitwig Studio"),
    rule(MAC, File, Word, "OsxFL", F::FlStudio, "FL Studio"),
    rule(WIN, File, Word, "ilbridge.", F::FlStudio, "FL Studio"),
    rule(UNIX, File, Word, "Ardour", F::Ardour, "Ardour"),
    rule(MAC | WIN | UNIX, File, Word, "pluginval", F::Pluginval, "pluginval"),
    rule(MAC | WIN | UNIX, File, Word, "AudioPluginHost", F::JuceAudioPluginHost, "JUCE AudioPluginHost"),
    rule(MAC, App, Word, "LUNA.app", F::Luna, "LUNA"),
    rule(MAC, File, Word, "LUNA", F::Luna, "LUNA"),
    rule(MAC | WIN, File, Word, "Maschine", F::NiMaschine, "NI Maschine"),
    rule(MAC | WIN, File, Word, "Vienna Ensemble Pro", F::ViennaEnsemblePro, "Vienna Ensemble Pro"),
    rule(MAC, File, Word, "auvaltool", F::AppleAuval, "auval"),
    rule(MAC, File, Word, "com.apple.audio.infohelper", F::AppleInfoHelper, "com.apple.audio.InfoHelper"),
    // Whatever VB-Audio's hosts put before it.
    rule(WIN, File, Part, "VST_Scanner", F::VbVstScanner, "VBVSTScanner"),
    rule(WIN, App, Word, "Merging Technologies", F::Pyramix, "Pyramix"),
    rule(WIN, File, Word, "Sadie", F::Sadie, "SADiE"),
    rule(WIN, File, Prefix, "Sequoia", F::MagixSequoia, "Magix Sequoia"),
    // The executables' whole names (`FL64.exe`, `Sam.exe`), so every longer name above
    // has had its turn first.
    rule(WIN, File, FirstWord, "FL", F::FlStudio, "FL Studio"),
    rule(WIN, File, FirstWord, "Sam", F::MagixSamplitude, "Magix Samplitude"),
];

/// The host whose rule first matches an executable on `platform`: `application` is what
/// [`Platform::application`] makes of its path, `file_name` its last component. A name the
/// host reports through the plugin format stands for both.
pub(crate) fn match_host(
    platform: Platform,
    application: &str,
    file_name: &str,
) -> Option<HostMatch> {
    let (_, rule, version) = first_rule(platform, application, file_name)?;
    Some(HostMatch {
        family: rule.family,
        display_name: match version {
            Some(version) if matches!(rule.test, Test::Versioned) => {
                format!("{} {version}", rule.name)
            }
            _ => rule.name.to_string(),
        },
        version,
    })
}

/// The first rule that matches, its place in the table and the version it read.
fn first_rule(
    platform: Platform,
    application: &str,
    file_name: &str,
) -> Option<(usize, &'static HostRule, Option<HostVersion>)> {
    HOST_RULES
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.platforms & platform.bit() != 0)
        .find_map(|(index, rule)| {
            let subject = match rule.subject {
                Subject::App => application,
                Subject::File => file_name,
            };
            let needle = rule.needle;
            let version = match rule.test {
                Test::Word => occurrences(subject, needle)
                    .any(|at| is_word(subject, at, needle))
                    .then_some(None)?,
                Test::Part => occurrences(subject, needle).next().map(|_| None)?,
                Test::FirstWord => (starts_with_ignore_case(subject, needle)
                    && is_word(subject, 0, needle))
                .then_some(None)?,
                Test::Prefix => starts_with_ignore_case(subject, needle).then_some(None)?,
                Test::Versioned => Some(version_after(subject, needle)?),
                Test::Release(version) => occurrences(subject, needle)
                    .any(|at| is_word(subject, at, needle))
                    .then_some(Some(version))?,
            };
            Some((index, rule, version))
        })
}

/// The version that follows `needle` in `subject`, directly or after one space: `11` in
/// `Ableton Live 11 Suite.app`, `10.5` in `Cubase10.5.exe`. `None` when no occurrence of
/// the needle starts a word and has a number after it.
fn version_after(subject: &str, needle: &str) -> Option<HostVersion> {
    let bytes = subject.as_bytes();
    occurrences(subject, needle)
        .filter(|&at| starts_word(bytes, at))
        .find_map(|at| {
            let rest = &bytes[at + needle.len()..];
            let rest = rest.strip_prefix(b" ").unwrap_or(rest);
            let (major, rest) = leading_number(rest)?;
            let minor = rest
                .strip_prefix(b".")
                .and_then(leading_number)
                .map(|(minor, _)| minor);
            Some(HostVersion { major, minor })
        })
}

/// The decimal number `bytes` starts with, and what follows it.
fn leading_number(bytes: &[u8]) -> Option<(u16, &[u8])> {
    let digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let number = std::str::from_utf8(&bytes[..digits]).ok()?.parse().ok()?;
    Some((number, &bytes[digits..]))
}

/// Where `needle` appears in `subject`, ignoring ASCII case.
fn occurrences<'a>(subject: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    subject
        .as_bytes()
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| window.eq_ignore_ascii_case(needle.as_bytes()))
        .map(|(at, _)| at)
}

/// Whether the `needle` found at `at` stands as a word: no ASCII letter runs into it at
/// either end. A needle that ends in something other than a letter (`Live `, `ilbridge.`)
/// asks nothing of what follows it.
fn is_word(subject: &str, at: usize, needle: &str) -> bool {
    let bytes = subject.as_bytes();
    let is_letter = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_alphabetic);
    let runs_on = is_letter(needle.as_bytes().last()) && is_letter(bytes.get(at + needle.len()));
    starts_word(bytes, at) && !runs_on
}

/// Whether no ASCII letter stands directly before position `at`.
fn starts_word(bytes: &[u8], at: usize) -> bool {
    !at.checked_sub(1)
        .and_then(|before| bytes.get(before))
        .is_some_and(u8::is_ascii_alphabetic)
}

fn starts_with_ignore_case(value: &str, pattern: &str) -> bool {
    value
        .as_bytes()
        .get(..pattern.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(pattern.as_bytes()))
}

#[cfg(test)]
mod tests;
