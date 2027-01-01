//! Scanning plugin files for the plugins they contain, in this process or, safely, in a
//! child process: a plugin that crashes or hangs while being scanned takes down the child,
//! and the host records the file as bad.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nova_files::PrivateTempDir;

use crate::description::{PluginDescription, PluginFormat, PortSummary, modified_time};
use crate::error::{CrashInfo, HostError, ScanError, millis};
use crate::files::ends_of_text;
use crate::host::HostInfo;
use crate::instance::ClapInstance;
use crate::library::ClapLibrary;

/// Something that turns a plugin file into descriptions.
pub trait Scanner {
    /// The plugins in one file or bundle.
    ///
    /// # Errors
    ///
    /// A [`ScanError`] saying why the file couldn't be scanned: not a plugin, failing to
    /// load, or (out of process) crashing or hanging the scanner.
    fn scan(&self, path: &Path) -> Result<Vec<PluginDescription>, ScanError>;
}

/// Scans in this process. Fast, but a plugin that crashes during the scan crashes the
/// host: use it for files you trust (your own builds), or inside the scanner child.
#[derive(Debug, Clone, Default)]
pub struct InProcessScanner {
    instantiate: bool,
    pedal: Option<PathBuf>,
}

impl InProcessScanner {
    /// Reads descriptors only; [`instantiating`](Self::instantiating) also creates each
    /// plugin to learn its ports.
    pub fn new() -> Self {
        Self::default()
    }

    /// Also creates each plugin (without activating it) to learn its ports, parameter
    /// count and whether it has an editor and state ([`PortSummary`]).
    pub fn instantiating(mut self) -> Self {
        self.instantiate = true;
        self
    }

    /// Writes each file's path to `pedal` while scanning it and removes it after (a
    /// dead man's pedal): if the host crashes mid-scan, the next start finds the culprit
    /// with [`KnownPluginList::recover_dead_mans_pedal`](crate::KnownPluginList::recover_dead_mans_pedal).
    pub fn with_dead_mans_pedal(mut self, pedal: PathBuf) -> Self {
        self.pedal = Some(pedal);
        self
    }
}

impl Scanner for InProcessScanner {
    fn scan(&self, path: &Path) -> Result<Vec<PluginDescription>, ScanError> {
        if let Some(pedal) = &self.pedal {
            std::fs::write(pedal, path.to_string_lossy().as_bytes())?;
        }
        let result = scan_file(path, self.instantiate);
        if let Some(pedal) = &self.pedal {
            lift_dead_mans_pedal(pedal);
        }
        result
    }
}

/// Clears the pedal after a scan that returned. Left in place it would name this file as
/// the culprit at the next start, so where it can't be removed it is emptied: an empty
/// pedal names no one.
fn lift_dead_mans_pedal(pedal: &Path) {
    let Err(error) = std::fs::remove_file(pedal) else {
        return;
    };
    if error.kind() == std::io::ErrorKind::NotFound {
        return;
    }
    if let Err(error) = std::fs::write(pedal, "") {
        log::warn!(
            target: "nova_plugin_host::scan",
            "{}: the dead man's pedal couldn't be cleared, so the next start may blame the \
             last plugin scanned: {error}",
            pedal.display()
        );
    }
}

/// Scans one plugin file or bundle in this process (CLAP, VST3, or on macOS an Audio
/// Unit bundle), by its extension.
///
/// # Errors
///
/// [`ScanError::NotAPlugin`] for an extension this build doesn't scan; otherwise the
/// format's load error ([`ClapLibrary::load`](crate::ClapLibrary::load) and its
/// descriptors for CLAP).
pub fn scan_file(path: &Path, instantiate: bool) -> Result<Vec<PluginDescription>, ScanError> {
    match crate::PluginFormat::from_path(path) {
        Some(PluginFormat::Clap) => scan_clap(path, instantiate),
        #[cfg(feature = "vst3")]
        Some(PluginFormat::Vst3) => crate::vst3::scan_bundle(path, instantiate),
        // Described by its Turtle files: nothing is instantiated.
        Some(PluginFormat::Lv2) => crate::lv2::scan_bundle(path),
        #[cfg(target_os = "macos")]
        Some(PluginFormat::Au) => crate::au::scan_bundle(path, instantiate),
        _ => Err(ScanError::NotAPlugin {
            path: path.to_path_buf(),
        }),
    }
}

fn scan_clap(path: &Path, instantiate: bool) -> Result<Vec<PluginDescription>, ScanError> {
    let library = ClapLibrary::load(path)?;
    let modified = modified_time(path);
    let host = HostInfo {
        name: "Nova Plugin Scanner".into(),
        ..HostInfo::default()
    };
    library
        .descriptors()?
        .into_iter()
        .map(|descriptor| {
            let ports = instantiate
                .then(|| {
                    let created = ClapInstance::new(&library, &descriptor.id, &host);
                    created_for_ports(path, &descriptor.name, created)
                })
                .flatten()
                .map(|instance| PortSummary {
                    audio_inputs: instance
                        .audio_ports(true)
                        .iter()
                        .map(|port| port.channels)
                        .collect(),
                    audio_outputs: instance
                        .audio_ports(false)
                        .iter()
                        .map(|port| port.channels)
                        .collect(),
                    note_inputs: instance.note_ports(true).len() as u32,
                    note_outputs: instance.note_ports(false).len() as u32,
                    note_dialects_in: instance
                        .note_ports(true)
                        .iter()
                        .fold(0, |all, port| all | port.supported_dialects),
                    note_dialects_out: instance
                        .note_ports(false)
                        .iter()
                        .fold(0, |all, port| all | port.supported_dialects),
                    params: instance.params().len() as u32,
                    has_gui: instance.has_gui(),
                    has_state: instance.has_state(),
                });
            let (major, minor, revision) = descriptor.clap_version;
            Ok(PluginDescription {
                format: PluginFormat::Clap,
                id: descriptor.id,
                name: descriptor.name,
                vendor: descriptor.vendor,
                version: descriptor.version,
                description: descriptor.description,
                url: descriptor.url,
                manual_url: descriptor.manual_url,
                support_url: descriptor.support_url,
                features: descriptor.features,
                path: library.path().to_path_buf(),
                index: descriptor.index,
                clap_version: format!("{major}.{minor}.{revision}"),
                modified,
                ports,
            })
        })
        .collect()
}

/// A plugin a scan created to learn its ports. One that fails is listed without them;
/// the failure is logged.
pub(crate) fn created_for_ports<T>(
    path: &Path,
    name: &str,
    created: Result<T, HostError>,
) -> Option<T> {
    created
        .inspect_err(|error| {
            log::warn!(
                target: "nova_plugin_host::scan",
                "{}: {name} listed without ports: {error}",
                path.display()
            );
        })
        .ok()
}

/// The argument that makes a program a scanner child.
pub const SCAN_ARG: &str = "--nova-scan-plugin";

/// Scans each file in a fresh child process with a time limit.
///
/// The child is any program that calls [`helper_main`] at startup: this crate's
/// `nova-plugin-scanner` binary (ship it next to the host), or the host application itself
/// ([`OutOfProcessScanner::current_exe`]). The child writes its result to a file, so a
/// plugin printing to stdout can't corrupt it.
#[derive(Debug, Clone)]
pub struct OutOfProcessScanner {
    program: PathBuf,
    args: Vec<OsString>,
    timeout: Duration,
    instantiate: bool,
}

/// What the folders for a child's result and stderr are named after.
pub(crate) const SCAN_DIR_PREFIX: &str = "nova-scan";
/// About how many bytes of a crashed child's stderr an error carries.
pub(crate) const STDERR_EXCERPT: usize = 2000;

/// A host waits this long for one file by default.
pub const DEFAULT_SCAN_TIMEOUT: Duration = Duration::from_secs(30);

/// Stops a scan or skips files in it from another thread, and tells which files are being
/// scanned now. One for each scan ([`KnownPluginList::scan_parallel_with`](crate::KnownPluginList::scan_parallel_with)).
#[derive(Debug, Default)]
pub struct ScanControl {
    stopped: AtomicBool,
    skipped: Mutex<HashSet<PathBuf>>,
    scanning: Mutex<Vec<(PathBuf, Instant)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ScanControl {
    /// A scan neither stopped nor skipping anything.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stops the scan: no file starts after this, and the files being scanned are given
    /// up ([`ScanError::Stopped`]), to be scanned next time.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    /// Whether [`stop`](Self::stop) was called.
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Skips `path`: its scanner process is killed if it is being scanned, or it isn't
    /// started if it hasn't been yet ([`ScanError::Skipped`]).
    pub fn skip(&self, path: &Path) {
        lock(&self.skipped).insert(path.to_path_buf());
    }

    /// The files being scanned now, each with how long it has taken so far, longest first.
    pub fn scanning(&self) -> Vec<(PathBuf, Duration)> {
        lock(&self.scanning)
            .iter()
            .map(|(path, started)| (path.clone(), started.elapsed()))
            .collect()
    }

    /// Why `path` mustn't be scanned on, if it mustn't.
    fn interruption(&self, path: &Path) -> Option<ScanError> {
        if self.is_stopped() {
            Some(ScanError::Stopped)
        } else if lock(&self.skipped).contains(path) {
            Some(ScanError::Skipped)
        } else {
            None
        }
    }

    fn begin(&self, path: &Path) {
        lock(&self.scanning).push((path.to_path_buf(), Instant::now()));
    }

    fn end(&self, path: &Path) {
        lock(&self.scanning).retain(|(scanning, _)| scanning != path);
    }
}

impl OutOfProcessScanner {
    /// Runs `program` (which must call [`helper_main`]) for each file.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            timeout: DEFAULT_SCAN_TIMEOUT,
            instantiate: true,
        }
    }

    /// Re-runs the current executable as the scanner (it must call
    /// [`helper_main`] first thing in `main`).
    ///
    /// # Errors
    ///
    /// [`ScanError::Io`] if the executable's path can't be found.
    pub fn current_exe() -> Result<Self, ScanError> {
        Ok(Self::new(std::env::current_exe()?))
    }

    /// Arguments placed before the scan arguments (for a host whose command line needs
    /// them).
    pub fn with_args(mut self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// How long one file may take before the child is killed (and the file blocked).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Whether the child creates each plugin to learn its ports (on by default).
    pub fn instantiating(mut self, instantiate: bool) -> Self {
        self.instantiate = instantiate;
        self
    }
}

impl Scanner for OutOfProcessScanner {
    fn scan(&self, path: &Path) -> Result<Vec<PluginDescription>, ScanError> {
        let dir = PrivateTempDir::new(SCAN_DIR_PREFIX)?;
        self.run_child(path, dir.path(), None)
    }
}

impl OutOfProcessScanner {
    /// As [`Scanner::scan`], killing the scanner process if `control` stops the scan or
    /// skips the file meanwhile.
    ///
    /// # Errors
    ///
    /// As [`Scanner::scan`], and [`ScanError::Stopped`] or [`ScanError::Skipped`].
    pub fn scan_with(
        &self,
        path: &Path,
        control: &ScanControl,
    ) -> Result<Vec<PluginDescription>, ScanError> {
        if let Some(error) = control.interruption(path) {
            return Err(error);
        }
        let dir = PrivateTempDir::new(SCAN_DIR_PREFIX)?;
        control.begin(path);
        let result = self.run_child(path, dir.path(), Some(control));
        control.end(path);
        result
    }

    fn run_child(
        &self,
        path: &Path,
        dir: &Path,
        control: Option<&ScanControl>,
    ) -> Result<Vec<PluginDescription>, ScanError> {
        let out = dir.join("result.json");
        let stderr_path = dir.join("stderr.txt");
        let stderr = std::fs::File::create_new(&stderr_path)?;
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .arg(SCAN_ARG)
            .arg(path)
            .arg("--out")
            .arg(&out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        if self.instantiate {
            command.arg("--instantiate");
        }
        let mut child = command.spawn().map_err(|error| ScanError::Scanner {
            message: format!("couldn't start {}: {error}", self.program.display()),
        })?;
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if started.elapsed() >= self.timeout {
                kill_and_reap(&mut child);
                return Err(ScanError::TimedOut {
                    millis: millis(self.timeout),
                });
            }
            if let Some(error) = control.and_then(|control| control.interruption(path)) {
                kill_and_reap(&mut child);
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let crashed = || {
            ScanError::Crashed(CrashInfo {
                signal: signal(&status),
                code: status.code(),
                stderr: ends_of_text(&stderr_path, STDERR_EXCERPT),
            })
        };
        if !status.success() {
            return Err(crashed());
        }
        let text = std::fs::read_to_string(&out).map_err(|_| crashed())?;
        let result: ChildResult =
            serde_json::from_str(&text).map_err(|error| ScanError::Scanner {
                message: format!("unreadable result: {error}"),
            })?;
        result.result
    }
}

/// How long a killed child is waited for. A process the system is still writing a crash
/// report for can't finish dying until that is done, which can take minutes on a busy
/// machine: the host doesn't wait for it.
const REAP_GRACE: Duration = Duration::from_secs(2);

/// Kills `child` and collects its status if it ends within [`REAP_GRACE`]. Without one,
/// the child is left to finish by itself (it is reaped when this process ends).
pub(crate) fn kill_and_reap(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    reap_within(child, Duration::ZERO, REAP_GRACE)
}

/// Collects `child`'s status if it ends within `grace`, killing it once `kill_after` has
/// passed without it ending. `grace` bounds the whole wait, the kill included: without a
/// status by then, the child is left to finish by itself (it is reaped when this process
/// ends).
pub(crate) fn reap_within(
    child: &mut std::process::Child,
    kill_after: Duration,
    grace: Duration,
) -> Option<std::process::ExitStatus> {
    let started = Instant::now();
    let mut killed = false;
    loop {
        if !killed && started.elapsed() >= kill_after {
            let _ = child.kill();
            killed = true;
        }
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if started.elapsed() < grace => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                if !killed {
                    let _ = child.kill();
                }
                return None;
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn signal(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
pub(crate) fn signal(_status: &std::process::ExitStatus) -> Option<i32> {
    None
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ChildResult {
    result: Result<Vec<PluginDescription>, ScanError>,
}

/// Does what this process was started for, if it was started as a host's helper, and
/// returns the exit code to end with; `None` for a normal start. A helper either scans
/// one file (`--nova-scan-plugin <file> --out <result> [--instantiate]` anywhere in its
/// arguments, see [`OutOfProcessScanner`]) or serves one plugin to its host
/// (`--nova-host-plugin`, see `RemotePlugin`).
///
/// Call it first thing in `main` of a host that is its own helper
/// ([`OutOfProcessScanner::current_exe`], `RemoteOptions::current_exe`):
///
/// ```no_run
/// if let Some(code) = nova_plugin_host::helper_main() {
///     std::process::exit(code);
/// }
/// ```
pub fn helper_main() -> Option<i32> {
    helper_main_from(std::env::args_os().skip(1))
}

/// As [`helper_main`], with explicit arguments.
#[expect(
    clippy::print_stderr,
    reason = "this is the child program's main: its stderr is what the host reads back"
)]
pub fn helper_main_from(args: impl IntoIterator<Item = OsString>) -> Option<i32> {
    let args: Vec<OsString> = args.into_iter().collect();
    #[cfg(any(unix, windows))]
    if args.iter().any(|arg| arg == crate::REMOTE_ARG) {
        return Some(crate::remote::child::run());
    }
    let position = args.iter().position(|arg| arg == SCAN_ARG)?;
    let value = |name: &str| {
        args.iter()
            .position(|arg| arg == name)
            .and_then(|index| args.get(index + 1))
            .map(PathBuf::from)
    };
    let (Some(path), Some(out)) = (args.get(position + 1).map(PathBuf::from), value("--out"))
    else {
        eprintln!("usage: {SCAN_ARG} <plugin file> --out <result.json> [--instantiate]");
        return Some(2);
    };
    let instantiate = args.iter().any(|arg| arg == "--instantiate");
    let result = ChildResult {
        result: scan_file(&path, instantiate),
    };
    // Every instance the scan made is gone: let the modules shut down as a host quitting
    // would have them.
    #[cfg(feature = "vst3")]
    crate::vst3::unload_modules();
    let json = match serde_json::to_string(&result) {
        Ok(json) => json,
        Err(error) => {
            eprintln!("couldn't encode the result: {error}");
            return Some(3);
        }
    };
    // A plain write: the host reads the file only after this process has exited with 0,
    // from a folder of its own that it then deletes, so there is no half result to meet
    // and nothing worth a disk sync.
    match std::fs::write(&out, json.as_bytes()) {
        Ok(()) => Some(0),
        Err(error) => {
            eprintln!("couldn't write {}: {error}", out.display());
            Some(3)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_child_that_ends_in_time_isnt_killed() {
        let mut child = Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap();
        let status = reap_within(&mut child, Duration::from_secs(5), Duration::from_secs(5));
        assert_eq!(status.and_then(|status| status.code()), Some(3));
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_doesnt_end_is_killed_within_the_grace() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let started = Instant::now();
        let status = reap_within(
            &mut child,
            Duration::from_millis(50),
            Duration::from_secs(5),
        );
        assert_eq!(status.as_ref().and_then(signal), Some(libc::SIGKILL));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "reaped once killed, not after a second grace"
        );
    }

    #[test]
    fn a_normal_start_isnt_a_scanner_child() {
        assert_eq!(helper_main_from(["--verbose".into()]), None);
    }

    #[test]
    fn a_scanner_child_without_an_output_file_is_a_usage_error() {
        assert_eq!(
            helper_main_from([SCAN_ARG.into(), "x.clap".into()]),
            Some(2)
        );
    }

    #[test]
    fn a_scanner_child_reports_errors_through_its_result_file() {
        let dir = std::env::temp_dir().join(format!("nova-scan-child-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("result.json");
        let code = helper_main_from([
            SCAN_ARG.into(),
            dir.join("missing.clap").into(),
            "--out".into(),
            out.clone().into(),
        ]);
        assert_eq!(code, Some(0));
        let result: ChildResult =
            serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert!(matches!(result.result, Err(ScanError::NotAPlugin { .. })));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scanner_program_that_cant_start_is_reported() {
        let scanner = OutOfProcessScanner::new("/definitely/not/a/program");
        assert!(matches!(
            scanner.scan(Path::new("/x.clap")),
            Err(ScanError::Scanner { .. })
        ));
    }
}
