//! Running other programs: cargo, cmake, codesign, the validators, pnpm.
//!
//! Every program that does a step's work goes through [`Run`], so they are all started
//! without a shell, announced the same way, and fail with one error type,
//! [`CommandError`], that says which program and how it ended. Silent probes whose failure
//! is itself the answer (`rustc -vV`, `lipo -archs`, `rustup target list`) call `Command`
//! directly, also without a shell.

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::targets::Platform;

#[cfg(unix)]
mod interrupt;

/// How a program failed to run to a successful end.
#[derive(Debug)]
pub enum CommandError {
    /// The program didn't start; `source.kind()` is `NotFound` when it isn't installed.
    NotStarted {
        /// The program as it was named to `Command::new`.
        program: String,
        /// Why it didn't start.
        source: io::Error,
    },
    /// The program started, then waiting for it or reading its output failed.
    Io {
        /// The program as it was named to `Command::new`.
        program: String,
        /// What failed; `Interrupted` when a signal stopped [`Run::output_within`].
        source: io::Error,
    },
    /// The program ended with a failing status. `lines` is what it printed, when the
    /// run captured it ([`Run::lines`]).
    Failed {
        /// The command line, or the text [`Run::shown_as`] gave instead.
        command: String,
        /// How it ended.
        status: ExitStatus,
        /// Its stdout lines then its stderr lines; empty unless the run captured them.
        lines: Vec<String>,
    },
    /// The program was still running after `after` and was stopped; `output` is what it
    /// had printed by then.
    TimedOut {
        /// The command line, or the text [`Run::shown_as`] gave instead.
        command: String,
        /// The timeout it overran.
        after: Duration,
        /// Its status once stopped, and what it printed.
        output: Output,
    },
}

impl CommandError {
    /// Whether the program isn't installed (or isn't on `PATH`).
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotStarted { source, .. } if source.kind() == io::ErrorKind::NotFound)
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The bare `io::Error` (`Os { code: 2, kind: NotFound }`) doesn't say which
            // program was missing.
            Self::NotStarted { program, .. } if self.is_not_found() => write!(
                formatter,
                "command not found: `{program}`. Install it or add it to PATH"
            ),
            Self::NotStarted { program, source } => {
                write!(formatter, "failed to start `{program}`: {source}")
            }
            Self::Io { program, source } => write!(formatter, "`{program}`: {source}"),
            Self::Failed {
                command, status, ..
            } => write!(formatter, "command failed with status {status}: {command}"),
            Self::TimedOut { command, after, .. } => write!(
                formatter,
                "command timed out after {} seconds: {command}",
                after.as_secs()
            ),
        }
    }
}

impl std::error::Error for CommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotStarted { source, .. } | Self::Io { source, .. } => Some(source),
            Self::Failed { .. } | Self::TimedOut { .. } => None,
        }
    }
}

/// One run of a program. By default the command line is printed first, in a form a
/// person can run again, and the program writes straight to this process's output.
pub struct Run<'a> {
    command: &'a mut Command,
    shown: Option<String>,
    announce: bool,
}

impl fmt::Debug for Run<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Only the program and the shown text: the arguments may carry secrets.
        formatter
            .debug_struct("Run")
            .field("program", &self.command.get_program())
            .field("shown", &self.shown)
            .field("announce", &self.announce)
            .finish_non_exhaustive()
    }
}

impl<'a> Run<'a> {
    /// A run of `command`, announced, with its output passed through until a method here
    /// says otherwise.
    pub fn new(command: &'a mut Command) -> Self {
        Self {
            command,
            shown: None,
            announce: true,
        }
    }

    /// Prints and reports `text` instead of the command line. For arguments that may
    /// carry secrets (signing passwords, account IDs), so they never reach a log.
    pub fn shown_as(mut self, text: impl Into<String>) -> Self {
        self.shown = Some(text.into());
        self
    }

    /// Doesn't print the command line first.
    pub fn quiet(mut self) -> Self {
        self.announce = false;
        self
    }

    /// Sends the program's stdout to this process's stderr, which keeps stdout for the
    /// one JSON document of `nova --json`.
    pub fn stdout_to_stderr(self, redirect: bool) -> Self {
        if redirect {
            self.command.stdout(Stdio::from(io::stderr()));
        }
        self
    }

    /// Runs to the end with the program's output passed through.
    ///
    /// # Errors
    ///
    /// [`CommandError::NotStarted`], [`CommandError::Io`] while waiting, or
    /// [`CommandError::Failed`] (with no lines) for a failing status.
    pub fn status(self) -> Result<(), CommandError> {
        self.announce();
        let status = self
            .command
            .status()
            .map_err(|source| self.not_started(source))?;
        self.check(status, Vec::new())
    }

    /// Runs to the end and returns what the program printed. A failed program's output
    /// is printed here, since the caller never sees it.
    ///
    /// # Errors
    ///
    /// [`CommandError::NotStarted`] or, for a failing status, [`CommandError::Failed`]
    /// (with no lines).
    pub fn output(self) -> Result<Output, CommandError> {
        self.announce();
        let output = self
            .command
            .output()
            .map_err(|source| self.not_started(source))?;
        if !output.status.success() {
            print!("{}", String::from_utf8_lossy(&output.stdout));
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
        }
        self.check(output.status, Vec::new())?;
        Ok(output)
    }

    /// As [`Run::output`], but stops a program that is still running after `timeout`
    /// ([`CommandError::TimedOut`], with what it printed). A program that fails is
    /// returned, not an error, so the caller can read the files it left first.
    ///
    /// On Unix the program runs in a process group of its own and the whole group is
    /// stopped: a script's own children hold its output pipes open, and reading them
    /// would otherwise go on until the last one ended. The terminal's Ctrl-C no longer
    /// reaches such a program, so SIGINT and SIGTERM are caught while it runs: the group
    /// is stopped, the signal is passed on to this process (which it normally ends), and
    /// if the process survives it the run fails as interrupted. A signal that lands as
    /// the program exits by itself is passed on too.
    ///
    /// # Errors
    ///
    /// - [`CommandError::NotStarted`].
    /// - [`CommandError::Io`]: waiting for or stopping the program failed, or (kind
    ///   `Interrupted`) this process survived a signal that stopped it.
    /// - [`CommandError::TimedOut`].
    pub fn output_within(self, timeout: Duration) -> Result<Output, CommandError> {
        self.announce();
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut *self.command, 0);
        #[cfg(unix)]
        let interrupts = interrupt::Watch::start();
        let mut child = self
            .command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| self.not_started(source))?;
        // Both pipes are drained while waiting: a program that fills one would
        // otherwise block until the timeout.
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let started = Instant::now();
        let end = loop {
            if let Some(status) = child.try_wait().map_err(|source| self.io(source))? {
                break End::Exited(status);
            }
            #[cfg(unix)]
            if interrupts.interrupted() {
                break End::Interrupted;
            }
            if started.elapsed() >= timeout {
                break End::TimedOut;
            }
            thread::sleep(Duration::from_millis(100));
        };
        let status = match end {
            End::Exited(status) => status,
            _ => stop(&mut child).map_err(|source| self.io(source))?,
        };
        let output = Output {
            status,
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        };
        match end {
            End::Exited(_) => Ok(output),
            End::TimedOut => Err(CommandError::TimedOut {
                command: self.display(),
                after: timeout,
                output,
            }),
            #[cfg(unix)]
            End::Interrupted => {
                // Passes the signal on; the error is for a process that survives it.
                drop(interrupts);
                Err(self.io(io::ErrorKind::Interrupted.into()))
            }
        }
    }

    /// Runs to the end, echoing each line the program prints to stderr and keeping it:
    /// stdout's lines, then stderr's. A failure carries them
    /// ([`CommandError::Failed::lines`]), for diagnostics.
    ///
    /// # Errors
    ///
    /// [`CommandError::NotStarted`], [`CommandError::Io`] while waiting, or
    /// [`CommandError::Failed`] with the lines for a failing status.
    pub fn lines(self) -> Result<Vec<String>, CommandError> {
        self.announce();
        let mut child = self
            .command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| self.not_started(source))?;
        let stdout = echo_lines(child.stdout.take());
        let stderr = echo_lines(child.stderr.take());
        let status = child.wait().map_err(|source| self.io(source))?;
        let mut lines = stdout.join().unwrap_or_default();
        lines.extend(stderr.join().unwrap_or_default());
        self.check(status, lines.clone())?;
        Ok(lines)
    }

    /// Runs to the end with stdout and stderr piped through `formatter`, a program on
    /// `PATH` that reads build output on stdin and prints it tidied (`xcbeautify`).
    /// Without it installed, the same as [`Run::status`].
    ///
    /// # Errors
    ///
    /// - [`CommandError::NotStarted`] for the program or for `formatter` (the program is
    ///   then stopped).
    /// - [`CommandError::Io`] while waiting for the program.
    /// - [`CommandError::Failed`] when either ends with a failing status.
    pub fn formatted_by(self, formatter: &str) -> Result<(), CommandError> {
        if !is_on_path(formatter) {
            return self.status();
        }
        if self.announce {
            println!("  $ {} 2>&1 | {formatter}", self.display());
        }
        let mut child = self
            .command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| self.not_started(source))?;
        let formatter_error = |source| CommandError::NotStarted {
            program: formatter.to_string(),
            source,
        };
        let mut formatting = match Command::new(formatter).stdin(Stdio::piped()).spawn() {
            Ok(formatting) => formatting,
            Err(source) => {
                // Nothing would read the build's output, so it is stopped and reaped.
                let _ = child.kill();
                let _ = child.wait();
                return Err(formatter_error(source));
            }
        };
        let input = formatting.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // One writer for both streams, so their lines don't interleave mid-line.
        let forward = thread::spawn(move || {
            let (Some(mut input), Some(stdout), Some(stderr)) = (input, stdout, stderr) else {
                return;
            };
            let (sender, receiver) = std::sync::mpsc::channel::<Vec<u8>>();
            let readers = [
                Box::new(stdout) as Box<dyn Read + Send>,
                Box::new(stderr) as Box<dyn Read + Send>,
            ]
            .map(|stream| {
                let sender = sender.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let mut line = Vec::new();
                    while reader
                        .read_until(b'\n', &mut line)
                        .is_ok_and(|read| read > 0)
                    {
                        if sender.send(std::mem::take(&mut line)).is_err() {
                            break;
                        }
                    }
                })
            });
            drop(sender);
            for line in receiver {
                if input.write_all(&line).is_err() {
                    break;
                }
            }
            for reader in readers {
                let _ = reader.join();
            }
        });
        let status = child.wait().map_err(|source| self.io(source))?;
        let _ = forward.join();
        let formatted = formatting.wait().map_err(formatter_error)?;
        self.check(status, Vec::new())?;
        if !formatted.success() {
            return Err(CommandError::Failed {
                command: formatter.to_string(),
                status: formatted,
                lines: Vec::new(),
            });
        }
        Ok(())
    }

    fn announce(&self) {
        if self.announce {
            println!("  $ {}", self.display());
        }
    }

    fn display(&self) -> String {
        self.shown
            .clone()
            .unwrap_or_else(|| command_line(self.command))
    }

    fn program(&self) -> String {
        self.command.get_program().to_string_lossy().into_owned()
    }

    fn not_started(&self, source: io::Error) -> CommandError {
        CommandError::NotStarted {
            program: self.program(),
            source,
        }
    }

    fn io(&self, source: io::Error) -> CommandError {
        CommandError::Io {
            program: self.program(),
            source,
        }
    }

    fn check(&self, status: ExitStatus, lines: Vec<String>) -> Result<(), CommandError> {
        if status.success() {
            return Ok(());
        }
        Err(CommandError::Failed {
            command: self.display(),
            status,
            lines,
        })
    }
}

/// Runs `command` to the end, announced, with its output passed through.
///
/// # Errors
///
/// As [`Run::status`].
pub fn run(command: &mut Command) -> Result<(), CommandError> {
    Run::new(command).status()
}

/// Whether a program named `name` is in a `PATH` folder.
pub fn is_on_path(name: &str) -> bool {
    let platform = Platform::detect().unwrap_or(Platform::Linux);
    std::env::var_os("PATH").is_some_and(|paths| {
        matches!(
            command_in_paths(name, std::env::split_paths(&paths), platform),
            Ok(Some(_))
        )
    })
}

/// The program `command` in the first of `paths` that has it, made absolute because the
/// child process may run in another working directory. On Windows its `.cmd` and `.exe`
/// shims count too, PATH order before extension order, so a later Corepack shim can't
/// shadow an earlier managed executable.
///
/// # Errors
///
/// The working directory can't be read to make a relative path absolute.
pub(crate) fn command_in_paths(
    command: &str,
    paths: impl IntoIterator<Item = PathBuf>,
    platform: Platform,
) -> io::Result<Option<PathBuf>> {
    let candidates = if platform == Platform::Windows {
        vec![
            format!("{command}.cmd"),
            format!("{command}.exe"),
            command.to_owned(),
        ]
    } else {
        vec![command.to_owned()]
    };
    for directory in paths {
        for candidate in &candidates {
            let path = directory.join(candidate);
            if path.is_file() {
                return std::path::absolute(path).map(Some);
            }
        }
    }
    Ok(None)
}

/// The command line as a person would type it (arguments with spaces quoted).
fn command_line(command: &Command) -> String {
    let quoted = |value: &OsStr| {
        let text = value.to_string_lossy();
        if text.contains(' ') {
            format!("\"{text}\"")
        } else {
            text.into_owned()
        }
    };
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(quoted)
        .collect::<Vec<_>>()
        .join(" ")
}

fn drain(stream: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stream) = stream {
            // What was read before an error is still worth returning.
            let _ = stream.read_to_end(&mut bytes);
        }
        bytes
    })
}

fn echo_lines(stream: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<String>> {
    thread::spawn(move || {
        let mut lines = Vec::new();
        for line in stream
            .into_iter()
            .flat_map(|stream| BufReader::new(stream).lines().map_while(Result::ok))
        {
            let _ = writeln!(io::stderr(), "{line}");
            lines.push(line);
        }
        lines
    })
}

/// How the wait of [`Run::output_within`] ended.
enum End {
    Exited(ExitStatus),
    TimedOut,
    /// By a signal sent to this process.
    #[cfg(unix)]
    Interrupted,
}

/// Kills a program started by [`Run::output_within`] and, on Unix, everything else in
/// its process group.
fn stop(child: &mut Child) -> io::Result<ExitStatus> {
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        // SAFETY: `child` has not been waited for, so its ID still names it and the group it
        // leads (`process_group(0)`), not a reused one.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    child.kill()?;
    child.wait()
}

/// Splits a command line the way a shell would, without running one:
/// whitespace separates words, `'…'` and `"…"` group (quotes are removed), and inside
/// `"…"` a backslash escapes `"` or `\`. Backslashes elsewhere are literal, so Windows
/// paths (`C:\Program Files\…`) need no doubling.
pub(crate) fn split_command_line(line: &str) -> crate::Result<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("unterminated ' in command line".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"' | '\\')) => {
                            word.extend(chars.next());
                        }
                        Some(c) => word.push(c),
                        None => return Err("unterminated \" in command line".into()),
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    if words.is_empty() {
        return Err("empty command line".into());
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        command.args([if cfg!(windows) { "/C" } else { "-c" }, script]);
        command
    }

    #[test]
    fn a_program_that_is_not_installed_is_not_found_and_named() {
        let error = run(&mut Command::new("nova-test-no-such-program-4b1d")).unwrap_err();
        assert!(error.is_not_found());
        assert_eq!(
            error.to_string(),
            "command not found: `nova-test-no-such-program-4b1d`. Install it or add it to PATH"
        );
    }

    #[test]
    fn a_failing_program_reports_its_status_and_command_line() {
        let error = run(&mut shell("exit 3")).unwrap_err();
        assert!(!error.is_not_found());
        let text = error.to_string();
        assert!(text.starts_with("command failed with status "), "{text}");
        assert!(text.ends_with("\"exit 3\""), "{text}");
    }

    #[test]
    fn a_redacted_run_never_names_its_arguments() {
        // `&&` separates commands in both sh and cmd.
        let error = Run::new(&mut shell("echo hunter2 && exit 1"))
            .shown_as("$SIGN_COMMAND file")
            .status()
            .unwrap_err();
        let text = error.to_string();
        assert!(text.ends_with(": $SIGN_COMMAND file"), "{text}");
        assert!(!text.contains("hunter2"));
    }

    #[cfg(unix)]
    #[test]
    fn captured_lines_come_back_on_failure_too() {
        let lines = Run::new(&mut shell("echo one; echo two >&2"))
            .quiet()
            .lines()
            .unwrap();
        assert_eq!(lines, ["one", "two"]);
        let error = Run::new(&mut shell("echo broken; exit 1"))
            .quiet()
            .lines()
            .unwrap_err();
        assert!(matches!(error, CommandError::Failed { lines, .. } if lines == ["broken"]));
    }

    #[cfg(unix)]
    #[test]
    fn output_larger_than_a_pipe_buffer_does_not_stall_a_timed_run() {
        // 1 MiB on each stream: far past a pipe's buffer, so an undrained pipe would
        // block the program until the timeout.
        let script = "head -c 1048576 /dev/zero; head -c 1048576 /dev/zero >&2";
        let started = Instant::now();
        let output = Run::new(&mut shell(script))
            .quiet()
            .output_within(Duration::from_secs(30))
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 1 << 20);
        assert_eq!(output.stderr.len(), 1 << 20);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_past_its_timeout_is_stopped_and_its_output_kept() {
        let error = Run::new(&mut shell("echo started; exec sleep 30"))
            .quiet()
            .output_within(Duration::from_millis(300))
            .unwrap_err();
        match error {
            CommandError::TimedOut { output, .. } => {
                assert_eq!(String::from_utf8_lossy(&output.stdout), "started\n");
            }
            other => panic!("{other}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_timeout_also_stops_what_the_program_started() {
        // The shell's child inherits both pipes; left running, it would keep the readers
        // waiting for its 30 seconds.
        let started = Instant::now();
        let error = Run::new(&mut shell("echo started; sleep 30 & wait"))
            .quiet()
            .output_within(Duration::from_millis(300))
            .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "returned after {:?}",
            started.elapsed()
        );
        match error {
            CommandError::TimedOut { output, .. } => {
                assert_eq!(String::from_utf8_lossy(&output.stdout), "started\n");
            }
            other => panic!("{other}"),
        }
    }

    #[test]
    fn windows_command_resolution_respects_path_order_across_extensions() {
        let temp_dir = std::env::temp_dir().join(format!(
            "nova_build_ops_command_path_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let managed = temp_dir.join("managed");
        let corepack = temp_dir.join("corepack");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::create_dir_all(&corepack).unwrap();
        std::fs::write(managed.join("pnpm.exe"), "").unwrap();
        std::fs::write(corepack.join("pnpm.cmd"), "").unwrap();

        // Model competing installations without changing the process-wide PATH.
        assert_eq!(
            command_in_paths(
                "pnpm",
                [managed.clone(), corepack.clone()],
                Platform::Windows
            )
            .unwrap(),
            Some(managed.join("pnpm.exe"))
        );
        assert_eq!(
            command_in_paths(
                "pnpm",
                [corepack.clone(), managed.clone()],
                Platform::Windows
            )
            .unwrap(),
            Some(corepack.join("pnpm.cmd"))
        );
        std::fs::write(managed.join("pnpm.cmd"), "").unwrap();
        assert_eq!(
            command_in_paths("pnpm", [managed.clone()], Platform::Windows).unwrap(),
            Some(managed.join("pnpm.cmd"))
        );
        assert_eq!(
            command_in_paths("missing", [managed], Platform::Windows).unwrap(),
            None
        );

        std::fs::remove_dir_all(temp_dir).unwrap();
    }

    #[test]
    fn path_lookup_finds_installed_programs_only() {
        assert!(is_on_path("cargo"));
        assert!(!is_on_path("nova-test-no-such-program-4b1d"));
    }

    #[test]
    fn split_command_line_keeps_quoted_paths_and_windows_backslashes() {
        assert_eq!(
            split_command_line(r#""C:\Program Files\Signer\signtool.exe" sign /f 'my cert.pfx' /p "pa ss\"word" /tr http://ts"#)
                .unwrap(),
            vec![
                r"C:\Program Files\Signer\signtool.exe",
                "sign",
                "/f",
                "my cert.pfx",
                "/p",
                "pa ss\"word",
                "/tr",
                "http://ts",
            ]
        );
        assert_eq!(
            split_command_line(r"C:\tools\sign.exe  --flag").unwrap(),
            vec![r"C:\tools\sign.exe", "--flag"]
        );
        assert_eq!(split_command_line(r#"a "" b"#).unwrap(), vec!["a", "", "b"]);
    }

    #[test]
    fn split_command_line_rejects_unterminated_quotes_and_empty_lines() {
        assert!(split_command_line("sign \"unterminated").is_err());
        assert!(split_command_line("sign 'unterminated").is_err());
        assert!(split_command_line("   ").is_err());
    }
}
