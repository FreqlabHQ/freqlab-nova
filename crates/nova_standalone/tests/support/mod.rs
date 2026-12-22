//! Launching a built standalone app and reading what it reports.

#![allow(dead_code, reason = "each test file uses part of it")]
#![expect(
    clippy::expect_used,
    clippy::print_stderr,
    reason = "test support: a launch that fails fails the test, and a skipped test says so"
)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The app an environment variable names, or `None` (the test is skipped, saying so).
pub(crate) fn app_from_env(variable: &str) -> Option<PathBuf> {
    let Some(path) = std::env::var_os(variable) else {
        eprintln!("{variable} not set: skipped");
        return None;
    };
    Some(executable(Path::new(&path)))
}

/// An `.app`'s executable, named after the bundle; any other path as it is.
pub(crate) fn executable(path: &Path) -> PathBuf {
    if path.extension().is_some_and(|extension| extension == "app") {
        let name = path.file_stem().unwrap_or_default();
        return path.join("Contents").join("MacOS").join(name);
    }
    path.to_path_buf()
}

pub(crate) fn temporary_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nova-standalone-test-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

pub(crate) struct Launch {
    command: Command,
    /// `--report-param` lines to wait for.
    params: usize,
}

/// What a run printed before it was asked to quit.
#[derive(Debug)]
pub(crate) struct Report {
    pub(crate) text: String,
    pub(crate) stderr: String,
    /// From launch until the report appeared.
    pub(crate) time_to_report: Duration,
    /// It quit on SIGTERM (Windows: it was killed) within five seconds.
    pub(crate) exited_cleanly: bool,
}

impl Launch {
    pub(crate) fn new(app: &Path, settings: &Path) -> Self {
        let mut command = Command::new(app);
        command
            .env("NOVA_STANDALONE_SETTINGS_DIR", settings)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Self { command, params: 0 }
    }

    pub(crate) fn args(mut self, args: &[&str]) -> Self {
        self.params += args.iter().filter(|arg| **arg == "--report-param").count();
        self.command.args(args);
        self
    }

    /// Runs until the `--report-param` lines are out (about a second of processing), then
    /// asks the app to quit.
    pub(crate) fn report(mut self) -> Report {
        let started = Instant::now();
        let mut child = self.command.spawn().expect("the app didn't start");
        let mut stdout = child.stdout.take().expect("piped");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(count) = stdout.read(&mut buffer) {
                if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        let stderr_thread = {
            let mut stderr = child.stderr.take().expect("piped");
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                text
            })
        };
        let mut text = String::new();
        let mut time_to_report = Duration::ZERO;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(bytes) = receiver.recv_timeout(Duration::from_millis(50)) {
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
            let params = text
                .lines()
                .filter(|line| line.starts_with("parameter \""))
                .count();
            if text.contains("blocks processed") && params >= self.params {
                time_to_report = started.elapsed();
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                panic!("the app exited with {status}:\n{text}");
            }
        }
        // Lines still in flight.
        std::thread::sleep(Duration::from_millis(100));
        while let Ok(bytes) = receiver.try_recv() {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
        let exited_cleanly = quit(&mut child);
        Report {
            text,
            stderr: stderr_thread.join().unwrap_or_default(),
            time_to_report,
            exited_cleanly,
        }
    }

    /// Runs to the end (`--list-audio-devices`), returning stdout.
    pub(crate) fn run_to_end(mut self, timeout: Duration) -> String {
        let mut child = self.command.spawn().expect("the app didn't start");
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                let mut text = String::new();
                let _ = child
                    .stdout
                    .take()
                    .expect("piped")
                    .read_to_string(&mut text);
                return text;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("the app didn't quit");
    }
}

/// SIGTERM, then five seconds to quit (it saves its settings first), then SIGKILL.
fn quit(child: &mut Child) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: a signal to our own child.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                return status.success();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    cfg!(windows)
}
