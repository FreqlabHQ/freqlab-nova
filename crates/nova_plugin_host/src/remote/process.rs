//! A helper process: starting it with its channel (on Unix a socket on a known descriptor,
//! on Windows two pipes it opens by name), and ending it.

#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use nova_files::PrivateTempDir;

use super::{REMOTE_ARG, RemoteOptions, child};
use crate::ipc::Channel;
use crate::{CrashInfo, HostError};

/// How long ending a helper waits for it, the kill included: one that closed its socket
/// is killed if it hasn't exited by then. Bounded because the system may still be writing
/// its crash report, and this is the application's main thread.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// A running helper: the child process, the socket to it, and the directory holding its
/// stderr.
pub(super) struct Process {
    pub(super) child: std::process::Child,
    pub(super) channel: Channel,
    dir: PrivateTempDir,
}

/// The helper's stderr: a file of its own in a private folder. Appending, so the helper can
/// empty the file when a plugin's logging has filled it and go on writing from its start.
fn stderr_file() -> Result<(PrivateTempDir, std::fs::File), HostError> {
    let dir = PrivateTempDir::new(crate::scan::SCAN_DIR_PREFIX).map_err(io_error)?;
    let stderr = std::fs::OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(dir.path().join("stderr.txt"))
        .map_err(io_error)?;
    Ok((dir, stderr))
}

/// The helper's command: the program, its arguments and environment, and stdio.
fn command(options: &RemoteOptions, stderr: std::fs::File) -> Command {
    let mut command = Command::new(&options.program);
    command
        .args(&options.args)
        .envs(options.envs.iter().map(|(key, value)| (key, value)))
        .arg(REMOTE_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    command
}

impl Process {
    #[cfg(unix)]
    pub(super) fn spawn(options: &RemoteOptions) -> Result<Self, HostError> {
        let (dir, stderr) = stderr_file()?;
        let (host_end, child_end) = UnixStream::pair().map_err(io_error)?;
        // A helper that takes no byte of a request for a call's whole time limit is hung
        // (its main thread stuck in the plugin). Without this a request larger than the
        // socket's buffer would hold the host's main thread in the send for good; one that
        // reads slowly but steadily is never stopped by it.
        host_end
            .set_write_timeout(Some(options.call_timeout))
            .map_err(io_error)?;
        let fd = child_end.as_raw_fd();
        let mut command = command(options, stderr);
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                let target = child::CHANNEL_FD;
                let ok = if fd == target {
                    libc::fcntl(fd, libc::F_SETFD, 0) == 0
                } else {
                    // dup2 leaves the new descriptor open across exec.
                    libc::dup2(fd, target) == target
                };
                if ok {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            })
        };
        let mut child = command.spawn().map_err(|error| {
            HostError::Remote(format!(
                "couldn't start {}: {error}",
                options.program.display()
            ))
        })?;
        drop(child_end);
        match Channel::from_stream(host_end) {
            Ok(channel) => Ok(Self {
                child,
                channel,
                dir,
            }),
            Err(error) => {
                crate::scan::kill_and_reap(&mut child);
                Err(io_error(error))
            }
        }
    }

    /// Starts the helper with the names of two pipes this host made, and accepts it when it
    /// connects (it alone: the pipe checks the connecting process). A helper that doesn't
    /// connect within the load's time limit, or exits first, is a failed start.
    #[cfg(windows)]
    pub(super) fn spawn(options: &RemoteOptions) -> Result<Self, HostError> {
        use std::os::windows::io::AsHandle;
        use std::os::windows::process::CommandExt;
        /// `CREATE_NO_WINDOW`: the helper is a console program, and a DAW has no console
        /// to share, so without it a window would open for it.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let (dir, stderr) = stderr_file()?;
        let listener = crate::ipc::Listener::new().map_err(io_error)?;
        let mut command = command(options, stderr);
        command
            .env(child::PIPES_ENV, listener.names())
            .env(child::HOST_PROCESS_ENV, std::process::id().to_string())
            .creation_flags(CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|error| {
            HostError::Remote(format!(
                "couldn't start {}: {error}",
                options.program.display()
            ))
        })?;
        let connected = child
            .as_handle()
            .try_clone_to_owned()
            .and_then(|process| listener.accept(process, options.load_timeout))
            .and_then(|mut channel| {
                // As on Unix: a helper that takes no byte of a request for a call's whole
                // time limit is hung.
                channel.set_write_timeout(Some(options.call_timeout))?;
                Ok(channel)
            });
        match connected {
            Ok(channel) => Ok(Self {
                child,
                channel,
                dir,
            }),
            Err(error) => {
                crate::scan::kill_and_reap(&mut child);
                Err(io_error(error))
            }
        }
    }

    /// Stops the process and says how it ended, waiting [`EXIT_GRACE`] at most.
    pub(super) fn end(mut self, kill: bool) -> CrashInfo {
        // A process that closed its socket is about to exit; give it the grace before
        // killing it.
        let kill_after = if kill { Duration::ZERO } else { EXIT_GRACE };
        let status = crate::scan::reap_within(&mut self.child, kill_after, EXIT_GRACE);
        CrashInfo {
            signal: status.as_ref().and_then(crate::scan::signal),
            code: status.and_then(|status| status.code()),
            stderr: crate::files::ends_of_text(
                &self.dir.path().join("stderr.txt"),
                crate::scan::STDERR_EXCERPT,
            ),
        }
    }
}

pub(super) fn io_error(error: std::io::Error) -> HostError {
    HostError::Remote(error.to_string())
}
