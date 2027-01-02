//! Host and wrapper-format detection for Nova plugins.
//!
//! Process-name, operating-system and clap-wrapper format detection in one place, so
//! product code gets a typed [`HostContext`] instead of checking for hosts itself. The
//! result only describes the host: each caller decides which workaround, if any, follows.

use std::sync::OnceLock;

mod context;
mod hosts;
mod identity;
pub use context::{AuHostIdentifierWriter, HostContext};
use hosts::{Platform, match_host};

/// The operating system the process runs on, for diagnostics and support bundles.
///
/// Kept in `HostContext`, so plugin entry init stays light and an instance still has the
/// details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemContext {
    /// `std::env::consts::OS`: `"macos"`, `"windows"`, `"linux"`.
    pub os: &'static str,
    /// `std::env::consts::ARCH`: `"aarch64"`, `"x86_64"`.
    pub arch: &'static str,
    /// The running system's version (`"15.3.1"`, `"10.0.22631"`, a Linux distribution's
    /// name), when it can be read.
    pub os_version: Option<String>,
}

impl SystemContext {
    /// Reads the current system. The version is read once per process.
    pub fn detect() -> Self {
        Self {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            os_version: cached_os_version(),
        }
    }
}

/// Host identity inferred from the process executable or the name the host reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedHost {
    /// The host's name for logs, with its version when known (`"Ableton Live 11"`).
    pub display_name: String,
    /// The executable's file name.
    pub process_name: String,
    /// The executable's full path.
    pub process_path: String,
    /// Which host it is: the field quirks are selected by.
    pub family: HostFamily,
    /// The version, when the executable's name or path carries one.
    pub version: Option<HostVersion>,
}

/// A host's version as far as its executable's name or path tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostVersion {
    /// `10` of Cubase 10.5.
    pub major: u16,
    /// `5` of Cubase 10.5; `None` when the name stops at the major version.
    pub minor: Option<u16>,
}

impl std::fmt::Display for HostVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.minor {
            Some(minor) => write!(f, "{}.{minor}", self.major),
            None => write!(f, "{}", self.major),
        }
    }
}

impl HostVersion {
    /// A version known only to its major number.
    pub const fn major(major: u16) -> Self {
        Self { major, minor: None }
    }

    /// A version with both numbers.
    pub const fn major_minor(major: u16, minor: u16) -> Self {
        Self {
            major,
            minor: Some(minor),
        }
    }
}

/// The plugin format a host loaded an instance as: the one place a backend says so, and
/// what every other "which format is this" value in a plugin is derived from. A backend
/// built for one format can still report another: the CLAP adapter reports what
/// clap-wrapper says it wraps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadedFormat {
    /// CLAP, loaded by a CLAP host directly. The default, and what a CLAP host name
    /// without a clap-wrapper suffix reads as.
    #[default]
    Clap,
    /// VST3: the native backend, or clap-wrapper (`CLAP-as-VST3`).
    Vst3,
    /// Audio Unit v2 (a `.component`): the native backend, or clap-wrapper (`CLAP-as-AU`).
    Auv2,
    /// Audio Unit v3 (an app extension). Only the native backend reports it.
    Auv3,
    /// AAX in Pro Tools: the native backend, or clap-wrapper (`CLAP-as-AAX`).
    Aax,
    /// The standalone application.
    Standalone,
    /// LV2: the native backend.
    Lv2,
}

impl LoadedFormat {
    /// The format clap-wrapper's host name suffix gives away (`"Cubase (CLAP-as-VST3)"`).
    ///
    /// Native CLAP hosts carry no suffix, so its absence is [`Clap`](Self::Clap); the
    /// process name is not guessed from. The suffix doesn't tell the Audio Unit versions
    /// apart: either reads as [`Auv2`](Self::Auv2), and the wrapper's flavor, where the host
    /// gives one, is the finer answer.
    pub fn from_clap_host_name(clap_host_name: &str) -> Self {
        let normalized = clap_host_name.to_ascii_lowercase();
        if normalized.contains("clap-as-vst3") {
            Self::Vst3
        } else if normalized.contains("clap-as-au") {
            Self::Auv2
        } else if normalized.contains("clap-as-aax") {
            Self::Aax
        } else {
            Self::Clap
        }
    }

    /// Either Audio Unit version.
    pub const fn is_audio_unit(self) -> bool {
        matches!(self, Self::Auv2 | Self::Auv3)
    }
}

/// The hosts Nova tells apart, one variant per product whatever its version or edition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostFamily {
    /// A process of Avid's AAX validator (an executable starting `aaxval_`). A validation
    /// host.
    AaxValidator,
    /// Ableton Live: the word `Live` in the executable name (macOS and Windows); the version comes
    /// from the bundle or file name.
    AbletonLive,
    /// Adobe Audition: `Audition` in the executable name.
    AdobeAudition,
    /// Adobe Premiere Pro: `Adobe Premiere` in the executable name.
    AdobePremiere,
    /// Apple's AU Lab (`AU Lab` in the executable name).
    AppleAuLab,
    /// `auvaltool`, Apple's Audio Unit validator. A validation host.
    AppleAuval,
    /// Final Cut Pro, by its app bundle (`Final Cut Pro.app`, or the trial's).
    AppleFinalCut,
    /// GarageBand: by executable name, by a reported name starting `GarageBand`, or by the AU host
    /// identifier `com.apple.garageband`.
    AppleGarageBand,
    /// `com.apple.audio.InfoHelper`, the process macOS scans Audio Units in. A scan host.
    AppleInfoHelper,
    /// Logic Pro: by executable name, by a reported name starting `Logic Pro`, or by the AU host
    /// identifier `com.apple.logic.pro`.
    AppleLogic,
    /// MainStage: by executable name, or by the AU host identifier `com.apple.mainstage`.
    AppleMainStage,
    /// Ardour, recognised on Linux and the other Unix targets only.
    Ardour,
    /// Bitwig Studio: an executable starting `Bitwig` (macOS, Linux) or a path containing `Bitwig
    /// Studio` (Windows).
    BitwigStudio,
    /// Cakewalk by BandLab (`Cakewalk.exe`), the successor to the SONAR releases.
    CakewalkByBandlab,
    /// Cakewalk SONAR and BandLab's Sonar (`SONAR` in the executable name or path, Windows), with
    /// its version when the path has one.
    CakewalkSonar,
    /// DaVinci Resolve (`Resolve` in the executable name).
    DaVinciResolve,
    /// MOTU Digital Performer (`Digital Performer` in the path).
    DigitalPerformer,
    /// FL Studio: `OsxFL` on macOS; on Windows an executable named `FL` (`FL.exe`, `FL64.exe`) or
    /// its plugin bridge (`ilbridge.`).
    FlStudio,
    /// The `AudioPluginHost` test application (any platform). Not treated as a validation host.
    JuceAudioPluginHost,
    /// Universal Audio LUNA (macOS).
    Luna,
    /// Magix Samplitude: a Windows executable named `Sam` (`Sam.exe`, `Sam_x64.exe`), the last
    /// rule tried.
    MagixSamplitude,
    /// Magix Sequoia: a Windows executable starting `Sequoia`.
    MagixSequoia,
    /// Muse Research Receptor (`rm-host` in the executable name).
    MuseReceptor,
    /// Native Instruments Maschine (`Maschine` in the executable name).
    NiMaschine,
    /// Nova's own `xtask`, which loads plugins to check them. A validation host.
    NovaXtask,
    /// pluginval, the cross-format plugin validator. A validation host.
    Pluginval,
    /// Avid Pro Tools: `Pro Tools` (macOS) or `ProTools` (Windows) in the executable name.
    ProTools,
    /// Merging Pyramix, by its install path (`Merging Technologies`, Windows).
    Pyramix,
    /// Reason (`Reason` in the executable name).
    Reason,
    /// Renoise (`Renoise` in the executable name).
    Renoise,
    /// REAPER: `reaper` in the executable name on macOS and Windows, or in the name it reports
    /// through the plugin format.
    Reaper,
    /// SADiE (`Sadie` in the executable name, Windows).
    Sadie,
    /// Steinberg Dorico: by name, or by its audio engine (an executable starting
    /// `VSTAudioEngine`), where its plugins run. A Steinberg host that shares the engine is
    /// told apart by the name it reports.
    SteinbergDorico,
    /// Steinberg Cubase, including helper processes run from its folder (plugin scanners); the
    /// version comes from the file name or path.
    SteinbergCubase,
    /// Cubase's bridge process for plugins of the other bitness (`VSTBridgeApp`).
    SteinbergCubaseBridged,
    /// Steinberg Nuendo: by executable name on macOS, by path on Windows.
    SteinbergNuendo,
    /// Steinberg's VST3 test host (`TestHost`, Windows). A validation host.
    SteinbergTestHost,
    /// Steinberg WaveLab (`Wavelab` in the executable name or path).
    SteinbergWavelab,
    /// Steinberg VST Live (`VST Live` in the executable or application name).
    SteinbergVstLive,
    /// PreSonus Studio One, and Fender Studio Pro, its new name.
    StudioOne,
    /// Tracktion, as the host was called before Waveform (`Tracktion` in the executable name or
    /// path).
    Tracktion,
    /// Tracktion Waveform: an executable starting `Waveform`, on any platform.
    TracktionWaveform,
    /// A format's validator (`validator` in the executable name: clap-validator, the VST3
    /// SDK's `validator`). A validation host.
    Validator,
    /// VB-Audio's plugin scanner (`VST_Scanner`).
    VbVstScanner,
    /// Vienna Ensemble Pro (`Vienna Ensemble Pro` in the executable name).
    ViennaEnsemblePro,
    /// Apple's WaveBurner (macOS).
    WaveBurner,
    /// No rule matched.
    Unknown,
}

impl DetectedHost {
    /// Hosts that represent descriptor scans or validators, not regular DAW sessions.
    pub fn is_validation_or_scan_host(&self) -> bool {
        matches!(
            self.family,
            HostFamily::AaxValidator
                | HostFamily::AppleAuval
                | HostFamily::AppleInfoHelper
                | HostFamily::NovaXtask
                | HostFamily::Pluginval
                | HostFamily::SteinbergTestHost
                | HostFamily::Validator
                | HostFamily::VbVstScanner
        )
    }
}

/// The host this process is, from its executable's path.
pub fn detect_host() -> DetectedHost {
    let process_path = host_process_path();
    detect_host_from_path(&process_path)
}

/// The host an executable path belongs to, by the current platform's rules.
pub fn detect_host_from_path(process_path: &str) -> DetectedHost {
    detect_host_on(Platform::CURRENT, process_path)
}

fn detect_host_on(platform: Platform, process_path: &str) -> DetectedHost {
    let process_name = platform.file_name(process_path).to_string();
    let matched = match_host(platform, platform.application(process_path), &process_name);
    let (family, display_name, version) = match matched {
        Some(matched) => (matched.family, matched.display_name, matched.version),
        None => (HostFamily::Unknown, "Unknown".to_string(), None),
    };
    DetectedHost {
        display_name,
        process_name,
        process_path: process_path.to_string(),
        family,
        version,
    }
}

fn host_process_path() -> String {
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

fn cached_os_version() -> Option<String> {
    static OS_VERSION: OnceLock<Option<String>> = OnceLock::new();
    OS_VERSION.get_or_init(detect_os_version).clone()
}

fn detect_os_version() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        detect_macos_version()
    }

    #[cfg(target_os = "windows")]
    {
        detect_windows_version()
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        detect_unix_version()
    }
}

/// `kern.osproductversion` (macOS 10.13.4+). Unlike `SystemVersion.plist`, it reports the real
/// version even to a host linked against an old SDK, which the OS otherwise shows "10.16".
#[cfg(target_os = "macos")]
fn detect_macos_version() -> Option<String> {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    let mut buffer = [0u8; 64];
    let mut len = buffer.len();
    // SAFETY: the name is NUL-terminated, `buffer` is writable for `len` bytes, and sysctl
    // writes at most `len` bytes and stores the length it wrote back in `len`.
    let status = unsafe {
        sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    version_from_sysctl(buffer.get(..len)?)
}

/// The sysctl string without its NUL terminator; `None` when empty or not UTF-8.
#[cfg(any(target_os = "macos", test))]
fn version_from_sysctl(bytes: &[u8]) -> Option<String> {
    let text = bytes.split(|&byte| byte == 0).next()?;
    let version = std::str::from_utf8(text).ok()?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct RtlOsVersionInfoW {
    os_version_info_size: u32,
    major_version: u32,
    minor_version: u32,
    build_number: u32,
    platform_id: u32,
    csd_version: [u16; 128],
}

#[cfg(target_os = "windows")]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version_info: *mut RtlOsVersionInfoW) -> i32;
}

#[cfg(target_os = "windows")]
fn detect_windows_version() -> Option<String> {
    let mut info = RtlOsVersionInfoW {
        os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
        major_version: 0,
        minor_version: 0,
        build_number: 0,
        platform_id: 0,
        csd_version: [0; 128],
    };
    // SAFETY: `info` is a writable RTL_OSVERSIONINFOW with its size field set, which is
    // all `RtlGetVersion` asks for.
    let status = unsafe { RtlGetVersion(&mut info) };
    (status >= 0).then(|| {
        format!(
            "{}.{}.{}",
            info.major_version, info.minor_version, info.build_number
        )
    })
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn detect_unix_version() -> Option<String> {
    let os_release = std::fs::read_to_string("/etc/os-release").ok()?;
    os_release_value(&os_release, "PRETTY_NAME")
        .or_else(|| os_release_value(&os_release, "VERSION_ID"))
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn os_release_value(source: &str, key: &str) -> Option<String> {
    for line in source.lines() {
        let Some((candidate_key, value)) = line.split_once('=') else {
            continue;
        };
        if candidate_key != key {
            continue;
        }
        let value = value.trim().trim_matches('"').to_string();
        return (!value.is_empty()).then_some(value);
    }
    None
}

#[cfg(test)]
mod tests;
