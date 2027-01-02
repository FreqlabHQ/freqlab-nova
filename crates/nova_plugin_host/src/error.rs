//! Errors from loading, scanning and driving hosted plugins.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Why a plugin file couldn't be loaded or scanned. Serializable, so a scanner child
/// process can report it and a [`KnownPluginList`](crate::KnownPluginList) can keep it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ScanError {
    /// Not a file or bundle the format recognises.
    NotAPlugin {
        /// The file or bundle that was given.
        path: PathBuf,
    },
    /// The bundle has no binary where its format says it should be.
    MissingBinary {
        /// The bundle that was given.
        path: PathBuf,
    },
    /// The operating system refused to load the binary.
    Load {
        /// The loader's own message (`dlerror`, `GetLastError` text, a bundle error).
        message: String,
    },
    /// The binary doesn't export `clap_entry`.
    NoEntry,
    /// The plugin was built for a CLAP version this host can't run.
    IncompatibleVersion {
        /// The CLAP major version the plugin was built against.
        major: u32,
        /// The CLAP minor version.
        minor: u32,
        /// The CLAP revision.
        revision: u32,
    },
    /// `clap_entry.init` returned false.
    InitFailed,
    /// The entry has no plugin factory.
    NoFactory,
    /// A descriptor was malformed (a null or non-UTF-8 ID, say).
    BadDescriptor {
        /// The descriptor's index in the plugin factory.
        index: u32,
        /// What was wrong with it.
        message: String,
    },
    /// The plugin crashed the scanner process. The file is blocked from further scans.
    Crashed(CrashInfo),
    /// The scanner process didn't finish in time and was killed. The file is blocked.
    TimedOut {
        /// The time limit it overran, in milliseconds.
        millis: u64,
    },
    /// The user skipped the file while it was being scanned, and its scanner process was
    /// killed. The file is blocked until the user retries it.
    Skipped,
    /// The scan was stopped before the file finished. It is scanned again next time.
    Stopped,
    /// The scanner process couldn't be started, or answered something unreadable.
    Scanner {
        /// What went wrong with the scanner process.
        message: String,
    },
    /// Reading or writing a file failed, or a saved plugin list couldn't be parsed.
    Io {
        /// The I/O or parse error, as text.
        message: String,
    },
}

impl ScanError {
    /// Whether the file took the scanner down, hung it, or was skipped: such files are
    /// blocked from automatic rescans.
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            Self::Crashed { .. } | Self::TimedOut { .. } | Self::Skipped
        )
    }

    /// A few words on what went wrong, for a list of failures; [`Display`](fmt::Display)
    /// gives the whole error.
    pub fn summary(&self) -> &'static str {
        match self {
            Self::NotAPlugin { .. } => "Not a plugin this host loads",
            Self::MissingBinary { .. } => "Its binary is missing",
            Self::Load { .. } => "Couldn't be loaded",
            Self::NoEntry | Self::NoFactory | Self::BadDescriptor { .. } => "Not a valid plugin",
            Self::IncompatibleVersion { .. } => "Built for a newer CLAP",
            Self::InitFailed => "Failed to start",
            Self::Crashed(_) => "Crashed while being scanned",
            Self::TimedOut { .. } => "Took too long to scan",
            Self::Skipped => "Skipped",
            Self::Stopped => "The scan was stopped",
            Self::Scanner { .. } => "The scanner failed",
            Self::Io { .. } => "Couldn't be read",
        }
    }
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAPlugin { path } => {
                let format = match path.extension().and_then(|extension| extension.to_str()) {
                    Some("clap") => "a CLAP plugin",
                    Some("vst3") => "a VST3 plugin",
                    Some("component" | "appex") => "an Audio Unit",
                    _ => "a plugin this host can load",
                };
                write!(f, "{} is not {format}", path.display())
            }
            Self::MissingBinary { path } => {
                write!(f, "{} has no plugin binary", path.display())
            }
            Self::Load { message } => write!(f, "couldn't load the plugin binary: {message}"),
            Self::NoEntry => f.write_str("the binary exports no clap_entry"),
            Self::IncompatibleVersion {
                major,
                minor,
                revision,
            } => write!(
                f,
                "built for CLAP {major}.{minor}.{revision}, which this host can't run"
            ),
            Self::InitFailed => f.write_str("clap_entry.init failed"),
            Self::NoFactory => f.write_str("the plugin has no plugin factory"),
            Self::BadDescriptor { index, message } => {
                write!(f, "plugin descriptor {index} is invalid: {message}")
            }
            Self::Crashed(crash) => {
                f.write_str("the plugin crashed the scanner")?;
                crash.write_details(f)
            }
            Self::TimedOut { millis } => {
                write!(f, "scanning took longer than {millis} ms and was stopped")
            }
            Self::Skipped => f.write_str("skipped while it was being scanned"),
            Self::Stopped => f.write_str("the scan was stopped before it finished"),
            Self::Scanner { message } => write!(f, "scanner process: {message}"),
            Self::Io { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for ScanError {}

impl From<std::io::Error> for ScanError {
    fn from(error: std::io::Error) -> Self {
        Self::Io {
            message: error.to_string(),
        }
    }
}

/// Why a host operation on a plugin instance failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostError {
    /// Loading the plugin's library failed.
    Scan(ScanError),
    /// The library has no plugin with this ID.
    UnknownPlugin(String),
    /// `create_plugin` returned null.
    CreateFailed(String),
    /// `plugin.init` returned false.
    InitFailed,
    /// The plugin doesn't offer the extension this needs (`clap.state`, `clap.gui`...).
    Unsupported(&'static str),
    /// The plugin refused (returned false from) the named call.
    Refused(&'static str),
    /// Only allowed while the plugin is inactive.
    Active,
    /// Only allowed while the plugin is active.
    Inactive,
    /// The processor belongs to another instance.
    ForeignProcessor,
    /// Text or a value the plugin can't take (an interior NUL, an unknown parameter).
    InvalidArgument(String),
    /// A state stream ended early or wasn't fully read.
    State(String),
    /// Called from a thread other than the instance's main thread.
    WrongThread,
    /// An Audio Unit call failed with this `OSStatus`; shown as its four-character code
    /// or number and, when known, its `kAudioUnitErr_*` name ([`os_status_text`]).
    Status {
        /// The Audio Unit API call that failed.
        call: &'static str,
        /// The `OSStatus` it returned.
        status: i32,
    },
    /// The plugin answered something no working plugin would (too many ports, a port it
    /// can't describe, a latency of minutes): the call is refused rather than trusted.
    Misbehaved(Misbehavior),
    /// The plugin's process (out-of-process hosting) died during or before the call.
    Crashed(CrashInfo),
    /// The plugin's process didn't answer in time and was stopped.
    TimedOut {
        /// The call that went unanswered.
        call: String,
        /// The time limit it overran, in milliseconds.
        millis: u64,
    },
    /// The plugin's process reported an error: the child's own [`HostError`], as text.
    Remote(String),
    /// The recursion guard refused the load: the plugin would host itself too deep
    /// ([`crate::nesting`]).
    Recursion(crate::nesting::RecursionError),
}

/// What a plugin answered that made the host refuse it ([`HostError::Misbehaved`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Misbehavior {
    /// More audio or note ports on one side than any host could route.
    TooManyPorts {
        /// True for the input side, false for the output side.
        input: bool,
        /// The port count it reported.
        count: u32,
    },
    /// A port with more channels than any layout has.
    TooManyChannels {
        /// True for an input port, false for an output port.
        input: bool,
        /// The port's index on its side.
        port: u32,
        /// The channel count it reported.
        channels: u32,
    },
    /// More channels on one side, over all its ports, than
    /// [`MAX_CHANNELS`](crate::MAX_CHANNELS).
    TooManyChannelsInAll {
        /// True for the input side, false for the output side.
        input: bool,
        /// The channel total over that side's ports.
        channels: u32,
    },
    /// `audio_ports.get` failed for a port it counted: processing would hand it fewer
    /// buffers than it expects.
    PortInfo {
        /// True for an input port, false for an output port.
        input: bool,
        /// The port's index on its side.
        index: u32,
    },
    /// A latency longer than [`MAX_LATENCY_SECONDS`](crate::MAX_LATENCY_SECONDS).
    Latency {
        /// The latency it reported, in samples.
        samples: u32,
    },
}

impl fmt::Display for Misbehavior {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = |input: bool| if input { "input" } else { "output" };
        match self {
            Self::TooManyPorts { input, count } => {
                write!(f, "it reports {count} {} ports", side(*input))
            }
            Self::TooManyChannels {
                input,
                port,
                channels,
            } => write!(f, "{} port {port} has {channels} channels", side(*input)),
            Self::TooManyChannelsInAll { input, channels } => {
                write!(
                    f,
                    "its {} ports have {channels} channels in all",
                    side(*input)
                )
            }
            Self::PortInfo { input, index } => {
                write!(f, "it can't describe {} port {index}", side(*input))
            }
            Self::Latency { samples } => write!(f, "it reports a latency of {samples} samples"),
        }
    }
}

/// How a plugin's process ended ([`HostError::Crashed`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CrashInfo {
    /// The signal that ended it (Unix).
    pub signal: Option<i32>,
    /// Its exit code, if it exited.
    pub code: Option<i32>,
    /// The end of what it wrote to stderr (a panic message, an abort reason).
    pub stderr: String,
}

impl fmt::Display for CrashInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the plugin's process died")?;
        self.write_details(f)
    }
}

impl CrashInfo {
    /// The signal, exit code and stderr, after a sentence saying what died.
    fn write_details(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(signal) = self.signal {
            write!(f, " (signal {signal})")?;
        }
        if let Some(code) = self.code {
            write!(f, " (exit code {code})")?;
        }
        let stderr = self.stderr.trim();
        if !stderr.is_empty() {
            write!(f, ": {stderr}")?;
        }
        Ok(())
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scan(error) => error.fmt(f),
            Self::UnknownPlugin(id) => write!(f, "no plugin with ID {id:?} in this file"),
            Self::CreateFailed(id) => write!(f, "the factory couldn't create {id:?}"),
            Self::InitFailed => f.write_str("plugin.init failed"),
            Self::Unsupported(extension) => write!(f, "the plugin doesn't support {extension}"),
            Self::Refused(call) => write!(f, "the plugin refused {call}"),
            Self::Active => f.write_str("not allowed while the plugin is active"),
            Self::Inactive => f.write_str("the plugin isn't active"),
            Self::ForeignProcessor => f.write_str("that processor belongs to another instance"),
            Self::InvalidArgument(message) => f.write_str(message),
            Self::State(message) => write!(f, "plugin state: {message}"),
            Self::WrongThread => f.write_str("called off the instance's main thread"),
            Self::Status { call, status } => {
                write!(
                    f,
                    "the Audio Unit refused {call}: {}",
                    os_status_text(*status)
                )
            }
            Self::Misbehaved(what) => write!(f, "the plugin misbehaved: {what}"),
            Self::Crashed(crash) => crash.fmt(f),
            Self::TimedOut { call, millis } => write!(
                f,
                "the plugin's process didn't answer {call} within {millis} ms and was stopped"
            ),
            Self::Remote(message) => f.write_str(message),
            Self::Recursion(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for HostError {}

impl From<ScanError> for HostError {
    fn from(error: ScanError) -> Self {
        Self::Scan(error)
    }
}

/// A duration as the whole milliseconds an error or a report carries.
pub(crate) fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// `Ok` if the plugin accepted `call` (returned true), [`HostError::Refused`] otherwise.
pub(crate) fn accepted(ok: bool, call: &'static str) -> Result<(), HostError> {
    if ok {
        Ok(())
    } else {
        Err(HostError::Refused(call))
    }
}

/// Core Audio and Audio Unit `OSStatus` values with a name (from the macOS SDK's
/// `AUComponent.h`, `AudioComponent.h` and `CoreAudioBaseTypes.h`).
const OS_STATUS_NAMES: &[(i32, &str)] = &[
    (-4, "kAudio_UnimplementedError"),
    (-42, "kAudio_TooManyFilesOpenError"),
    (-43, "kAudio_FileNotFoundError"),
    (-50, "kAudio_ParamError"),
    (-54, "kAudio_FilePermissionError"),
    (-108, "kAudio_MemFullError"),
    (0x2170_7468, "kAudio_BadFilePathError"),
    (-10847, "kAudioUnitErr_Unauthorized"),
    (-10848, "kAudioUnitErr_InvalidOfflineRender"),
    (-10849, "kAudioUnitErr_Initialized"),
    (-10850, "kAudioUnitErr_PropertyNotInUse"),
    (-10851, "kAudioUnitErr_InvalidPropertyValue"),
    (-10863, "kAudioUnitErr_CannotDoInCurrentContext"),
    (-10865, "kAudioUnitErr_PropertyNotWritable"),
    (-10866, "kAudioUnitErr_InvalidScope"),
    (-10867, "kAudioUnitErr_Uninitialized"),
    (-10868, "kAudioUnitErr_FormatNotSupported"),
    (-10869, "kAudioUnitErr_FileNotSpecified"),
    (-10870, "kAudioUnitErr_UnknownFileType"),
    (-10871, "kAudioUnitErr_InvalidFile"),
    (-10872, "kAudioUnitErr_InstrumentTypeNotFound"),
    (-10873, "kAudioUnitErr_IllegalInstrument"),
    (-10874, "kAudioUnitErr_TooManyFramesToProcess"),
    (-10875, "kAudioUnitErr_FailedInitialization"),
    (-10876, "kAudioUnitErr_NoConnection"),
    (-10877, "kAudioUnitErr_InvalidElement"),
    (-10878, "kAudioUnitErr_InvalidParameter"),
    (-10879, "kAudioUnitErr_InvalidProperty"),
    (-66635, "kAudioUnitErr_MultipleVoiceProcessors"),
    (-66740, "kAudioUnitErr_ComponentManagerNotSupported"),
    (-66741, "kAudioUnitErr_MissingKey"),
    (-66742, "kAudioUnitErr_InvalidFilePath"),
    (-66743, "kAudioUnitErr_InvalidParameterValue"),
    (-66744, "kAudioUnitErr_ExtensionNotFound"),
    (-66745, "kAudioUnitErr_RenderTimeout"),
    (-66746, "kAudioComponentErr_InvalidFormat"),
    (-66747, "kAudioComponentErr_InitializationTimedOut"),
    (-66748, "kAudioComponentErr_NotPermitted"),
    (-66749, "kAudioComponentErr_InstanceInvalidated"),
    (-66750, "kAudioComponentErr_TooManyInstances"),
    (-66751, "kAudioComponentErr_UnsupportedType"),
    (-66752, "kAudioComponentErr_DuplicateDescription"),
    (-66753, "kAudioUnitErr_MIDIOutputBufferFull"),
    (-66754, "kAudioComponentErr_InstanceTimedOut"),
];

/// An `OSStatus` as Apple's tools show it: the four-character code when all four bytes
/// are printable ASCII (`'fmt?' (1718449215)`), the number otherwise (`-10867`), followed
/// by the constant's name when it is a known Core Audio or Audio Unit error
/// (`-10867 kAudioUnitErr_Uninitialized`).
pub fn os_status_text(status: i32) -> String {
    let bytes = status.to_be_bytes();
    let mut text = if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        format!(
            "'{}' ({status})",
            bytes.iter().map(|b| *b as char).collect::<String>()
        )
    } else {
        status.to_string()
    };
    if let Some((_, name)) = OS_STATUS_NAMES.iter().find(|(code, _)| *code == status) {
        text.push(' ');
        text.push_str(name);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{CrashInfo, HostError, ScanError, os_status_text};

    #[test]
    fn a_failure_sums_itself_up_in_a_few_words_and_displays_in_full() {
        let load = ScanError::Load {
            message: "couldn't load /Library/Audio/Plug-Ins/Components/Old.component".into(),
        };
        assert_eq!(load.summary(), "Couldn't be loaded");
        assert!(load.to_string().ends_with("Old.component"));
        assert_eq!(
            ScanError::TimedOut { millis: 30_000 }.summary(),
            "Took too long to scan"
        );
        assert_eq!(ScanError::Skipped.summary(), "Skipped");
    }

    #[test]
    fn a_scan_crash_reads_and_saves_as_its_fields_beside_the_kind() {
        let crash = ScanError::Crashed(CrashInfo {
            signal: Some(6),
            code: None,
            stderr: "abort\n".into(),
        });
        let saved = serde_json::to_value(&crash).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({"kind": "crashed", "signal": 6, "code": null, "stderr": "abort\n"})
        );
        assert_eq!(serde_json::from_value::<ScanError>(saved).unwrap(), crash);
        assert_eq!(
            crash.to_string(),
            "the plugin crashed the scanner (signal 6): abort"
        );
    }

    #[test]
    fn a_file_that_is_no_plugin_is_named_after_the_format_its_name_claims() {
        let message = |path: &str| ScanError::NotAPlugin { path: path.into() }.to_string();
        assert_eq!(message("/p/a.clap"), "/p/a.clap is not a CLAP plugin");
        assert_eq!(message("/p/a.vst3"), "/p/a.vst3 is not a VST3 plugin");
        assert_eq!(
            message("/p/a.component"),
            "/p/a.component is not an Audio Unit"
        );
        assert_eq!(
            message("/p/a.txt"),
            "/p/a.txt is not a plugin this host can load"
        );
    }

    #[test]
    fn os_status_shows_a_four_character_code_or_number_and_its_name() {
        assert_eq!(os_status_text(-10867), "-10867 kAudioUnitErr_Uninitialized");
        assert_eq!(
            os_status_text(0x2170_7468),
            "'!pth' (561017960) kAudio_BadFilePathError"
        );
        // 'fmt?' is AudioFormat's kAudioFormatUnsupportedDataFormatError: a code, no name.
        assert_eq!(os_status_text(0x666d_743f), "'fmt?' (1718449215)");
        assert_eq!(os_status_text(-1), "-1");
        assert_eq!(os_status_text(12345), "12345");
        assert_eq!(
            HostError::Status {
                call: "AudioUnitInitialize",
                status: -10875
            }
            .to_string(),
            "the Audio Unit refused AudioUnitInitialize: -10875 kAudioUnitErr_FailedInitialization"
        );
    }
}
