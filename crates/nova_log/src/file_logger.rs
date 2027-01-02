//! The process's `log` logger: regular records queue to a writer thread, which also
//! drains the real-time buffer, and nothing touches the file system until that thread (or
//! the first blocking write) opens the destination.

use env_logger::{Builder, Logger, Target};
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use time::{OffsetDateTime, macros::format_description};

mod debugger;
mod destination;
mod dotenv;
mod format;
mod recent_logs;
mod rt_drain;

use destination::{
    LogDestination, StderrCopy, flush_log_outputs, initialize_log_destination,
    write_log_bytes_blocking,
};
#[cfg(test)]
use destination::{resolve_log_file, wants_debugger};
use dotenv::rust_log_from_debug_dotenv;
#[cfg(test)]
use dotenv::{debug_dotenv_path, parse_dotenv_rust_log};
use format::write_record;
use recent_logs::{
    DEFAULT_RECENT_LOG_MAX_FILES, DEFAULT_RECENT_LOG_MAX_TOTAL_BYTES, LogFile,
    collect_recent_log_files_from_current,
};
#[cfg(test)]
use recent_logs::{MAX_LOG_FILES, archive_existing_latest_log, log_file_stem, rotate_logs};
use rt_drain::drain_rt_records_to_destination;

const ASYNC_LOG_QUEUE_CAPACITY: usize = 4096;
const ASYNC_WORKER_RT_DRAIN_INTERVAL: Duration = Duration::from_millis(20);
const ASYNC_MODE: u8 = 0;
const BLOCKING_MODE: u8 = 1;

static INIT: Once = Once::new();
/// The open log file, `None` when records go elsewhere. Set when the destination opens.
static CURRENT_LOG: OnceLock<Option<LogFile>> = OnceLock::new();
/// The logger handed to `log`, which keeps a `'static` reference to it.
static NOVA_LOGGER: OnceLock<NovaLogger> = OnceLock::new();
/// [`NOVA_LOGGER`] once `log` has accepted it. Unset when another logger was installed
/// first: the real-time filter must not call through a logger this crate doesn't own.
static RT_SAFE_LOGGER: OnceLock<&'static NovaLogger> = OnceLock::new();
static FILE_WRITER: OnceLock<LazyFileWriter> = OnceLock::new();

/// Locks a logger mutex whether or not a thread panicked while holding it. Every value
/// these mutexes guard is valid after any partial update, and the logger runs inside a
/// host, where a second panic would do more harm than a lost record.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a process logs as and where its records go.
#[derive(Clone, Copy, Debug)]
pub struct LogConfig {
    /// Names the log file (`<app_name> Latest.log`) and the release log folder.
    pub app_name: &'static str,
    /// Where records go.
    pub output: LogOutput,
}

/// Where records go.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum LogOutput {
    /// `NOVA_LOG_DIR` if set; else `debug_log_dir` in debug builds and the platform's log
    /// folder in release builds. Debug builds also read `RUST_LOG` from a `.env` found
    /// from `debug_log_dir` upwards.
    DefaultPluginLogDir {
        /// Where debug builds write, usually next to the plugin's sources.
        debug_log_dir: Option<&'static str>,
    },
    /// `<app_name> Latest.log` in this folder, with earlier sessions archived beside it.
    Directory(&'static str),
    /// This file, appended to.
    File(&'static str),
    /// Standard error only. A write blocks while whatever reads the process's stderr
    /// doesn't, so in a plugin this is for a host run from a terminal.
    Stderr,
    /// The Windows debugger (`OutputDebugStringW`: Visual Studio's output pane, WinDbg,
    /// DebugView); stderr on other platforms. Setting `NOVA_LOG_TARGET=debugger` (or
    /// `windbg`) selects it at run time whatever the configuration says. A file log also
    /// copies each record to the debugger while one is attached (Windows).
    Debugger,
}

impl LogConfig {
    /// The usual plugin configuration: [`LogOutput::DefaultPluginLogDir`].
    pub const fn new(app_name: &'static str, debug_log_dir: Option<&'static str>) -> Self {
        Self::with_output(app_name, LogOutput::DefaultPluginLogDir { debug_log_dir })
    }

    /// A configuration that writes to `output`.
    pub const fn with_output(app_name: &'static str, output: LogOutput) -> Self {
        Self { app_name, output }
    }

    /// Where a debug build looks for a `.env` holding `RUST_LOG`.
    fn debug_dotenv_search_dir(&self) -> Option<&'static Path> {
        match self.output {
            LogOutput::DefaultPluginLogDir { debug_log_dir } => debug_log_dir.map(Path::new),
            _ => None,
        }
    }
}

/// Configures logging for a plugin managed by a host adapter.
///
/// Installs the logger without touching the file system. A file log goes to the file
/// only: the host's stderr may be a pipe nobody reads, and a write to it would block.
pub fn configure_plugin(config: &'static LogConfig) -> PluginLogRuntime {
    PluginLogRuntime {
        writer: configure_logger(config, StderrCopy::Never),
    }
}

/// Configures logging for a standalone app or service.
///
/// The file log is written while the returned runtime is held. Its records are also
/// copied to stderr.
pub fn configure_standalone(config: &'static LogConfig) -> StandaloneLogRuntime {
    let writer = configure_logger(config, StderrCopy::Always);
    StandaloneLogRuntime {
        _guard: writer.map(start_async_file_logger),
    }
}

/// The first call in a process installs the logger; later calls share it, whatever they ask for.
fn configure_logger(config: &'static LogConfig, stderr_copy: StderrCopy) -> Option<LazyFileWriter> {
    INIT.call_once(|| {
        if let Some(writer) = install_logger(LazyFileWriter::new(*config, stderr_copy)) {
            let _ = FILE_WRITER.set(writer);
        }
        crate::rt::init_rt_buffer();
    });
    FILE_WRITER.get().cloned()
}

/// Returns the directory currently used for file logging.
pub fn current_log_dir() -> Option<PathBuf> {
    current_log()
        .and_then(|log_file| log_file.path().parent())
        .map(Path::to_path_buf)
}

/// Returns the current session log file.
pub fn current_log_file() -> Option<PathBuf> {
    current_log().map(|log_file| log_file.path().to_path_buf())
}

/// The log file, opening the destination if the writer thread hasn't yet.
fn current_log() -> Option<&'static LogFile> {
    if let Some(writer) = FILE_WRITER.get() {
        writer.ensure_initialized();
    }
    CURRENT_LOG.get()?.as_ref()
}

/// Limits used when collecting recent log files for diagnostics.
#[derive(Clone, Debug)]
pub struct RecentLogFilesOptions {
    /// Maximum number of files to include, including the current log.
    pub max_files: usize,
    /// Maximum total byte size to include. The current log is always included.
    pub max_total_bytes: u64,
}

impl Default for RecentLogFilesOptions {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_RECENT_LOG_MAX_FILES,
            max_total_bytes: DEFAULT_RECENT_LOG_MAX_TOTAL_BYTES,
        }
    }
}

/// Blocks until the regular records queued before the call are written, then flushes the
/// file without stopping logging.
///
/// Call only from a non-real-time thread: this waits on file I/O without a timeout and can
/// delay other regular logging and logger shutdown. The real-time path never blocks.
///
/// Success means the file was flushed, not that it reached the disk. Earlier dropped records
/// and write errors aren't reported. A no-op when no file writer is configured.
///
/// # Errors
///
/// The file's flush error, or an error saying the writer thread has gone (its channel
/// is closed).
pub fn flush_pending_logs_blocking() -> std::io::Result<()> {
    match FILE_WRITER.get() {
        Some(writer) => writer.flush_pending_blocking(),
        None => Ok(()),
    }
}

/// Returns the current log and recent archived logs, newest first.
///
/// # Errors
///
/// An error when logging isn't going to a file, or the log directory can't be listed.
pub fn collect_recent_log_files(options: RecentLogFilesOptions) -> std::io::Result<Vec<PathBuf>> {
    let current = current_log()
        .ok_or_else(|| std::io::Error::other("nova_log is not writing to a log file"))?;
    collect_recent_log_files_from_current(current, &options)
}

/// Plugin logger runtime returned by [`configure_plugin`].
pub struct PluginLogRuntime {
    writer: Option<LazyFileWriter>,
}

impl std::fmt::Debug for PluginLogRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginLogRuntime")
            .field("writes_to_file", &self.writer.is_some())
            .finish_non_exhaustive()
    }
}

impl PluginLogRuntime {
    /// Keeps async file logging active while the returned instance guard is alive.
    pub fn retain_instance(&self) -> PluginLogInstanceGuard {
        PluginLogInstanceGuard {
            _guard: self.writer.clone().map(start_async_file_logger),
        }
    }
}

/// Keeps plugin async file logging active for one plugin instance.
pub struct PluginLogInstanceGuard {
    _guard: Option<AsyncFileLoggerGuard>,
}

impl std::fmt::Debug for PluginLogInstanceGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginLogInstanceGuard")
            .finish_non_exhaustive()
    }
}

/// Keeps standalone async file logging active.
pub struct StandaloneLogRuntime {
    _guard: Option<AsyncFileLoggerGuard>,
}

impl std::fmt::Debug for StandaloneLogRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StandaloneLogRuntime")
            .finish_non_exhaustive()
    }
}

/// Keeps the asynchronous file writer running while this guard is alive.
struct AsyncFileLoggerGuard {
    writer: LazyFileWriter,
}

fn start_async_file_logger(writer: LazyFileWriter) -> AsyncFileLoggerGuard {
    writer.retain();
    AsyncFileLoggerGuard { writer }
}

impl Drop for AsyncFileLoggerGuard {
    fn drop(&mut self) {
        self.writer.release();
    }
}

/// The filter (`RUST_LOG`, else the debug `.env`, else the default level) and the line format.
fn configure_builder(builder: &mut Builder, dotenv_rust_log: Option<&str>) {
    builder.format(write_record);
    if std::env::var("RUST_LOG").is_ok() {
        return;
    }
    match dotenv_rust_log.filter(|value| !value.trim().is_empty()) {
        Some(rust_log) => builder.parse_filters(rust_log),
        None => builder.filter_level(default_level_filter()),
    };
}

fn build_file_logger(writer: LazyFileWriter) -> Logger {
    let dotenv_rust_log =
        rust_log_from_debug_dotenv(writer.shared.config.debug_dotenv_search_dir());
    let mut builder = Builder::from_default_env();
    configure_builder(&mut builder, dotenv_rust_log.as_deref());
    builder.target(Target::Pipe(Box::new(writer)));
    builder.build()
}

/// Makes a [`NovaLogger`] over `writer` the process's logger. Returns the writer when it
/// is in use: `None` means another logger was installed first, so nothing will reach it.
fn install_logger(writer: LazyFileWriter) -> Option<LazyFileWriter> {
    // Only `configure_logger` calls this, inside `INIT`, so the cell is empty.
    let logger = NOVA_LOGGER.get_or_init(|| NovaLogger {
        logger: OnceLock::new(),
        writer: writer.clone(),
        fallback_max_level: default_level_filter(),
    });
    if log::set_logger(logger).is_err() {
        return None;
    }
    let _ = RT_SAFE_LOGGER.set(logger);
    // Every record reaches the logger until its filter is known (see `NovaLogger::logger`).
    log::set_max_level(LevelFilter::Trace);
    Some(writer)
}

/// Whether the installed logger's filter passes a real-time record. False when this crate's
/// logger isn't the process's.
pub(crate) fn rt_logger_enabled(level: Level, target: &'static str) -> bool {
    let Some(logger) = RT_SAFE_LOGGER.get() else {
        return false;
    };
    let metadata = Metadata::builder().level(level).target(target).build();
    logger.rt_enabled(&metadata)
}

fn default_level_filter() -> LevelFilter {
    if cfg!(debug_assertions) {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    }
}

/// The `Write` end the logger formats records into: a queue to the writer thread while
/// one runs, the destination itself otherwise.
#[derive(Clone)]
struct LazyFileWriter {
    shared: Arc<LazyFileWriterShared>,
}

enum FileLogMessage {
    Write(Vec<u8>),
    Flush(mpsc::SyncSender<std::io::Result<()>>),
}

/// The writer thread and the queue that feeds it.
struct AsyncWriter {
    sender: mpsc::SyncSender<FileLogMessage>,
    thread: JoinHandle<()>,
}

struct LazyFileWriterShared {
    config: LogConfig,
    stderr_copy: StderrCopy,
    /// `Uninitialized` until [`LazyFileWriter::ensure_initialized`] opens it, which
    /// happens under this lock.
    destination: Mutex<LogDestination>,
    async_writer: Mutex<Option<AsyncWriter>>,
    /// How many guards keep the writer thread running. The lock serializes starting and
    /// stopping the thread with the count, and blocking writes against both. Never taken
    /// on the writer thread: it is held while joining that thread.
    guards: Mutex<u32>,
    /// [`ASYNC_MODE`] while the writer thread runs. Stored only under `guards`, by the
    /// code that starts and stops the thread.
    mode: AtomicU8,
    dropped_records: AtomicU64,
    initialized: AtomicBool,
}

impl LazyFileWriter {
    fn new(config: LogConfig, stderr_copy: StderrCopy) -> Self {
        let shared = Arc::new(LazyFileWriterShared {
            config,
            stderr_copy,
            destination: Mutex::new(LogDestination::Uninitialized),
            async_writer: Mutex::new(None),
            guards: Mutex::new(0),
            mode: AtomicU8::new(BLOCKING_MODE),
            dropped_records: AtomicU64::new(0),
            initialized: AtomicBool::new(false),
        });
        Self { shared }
    }

    /// Opens the destination once, on whichever thread first needs it.
    fn ensure_initialized(&self) {
        if self.shared.initialized.load(Ordering::Acquire) {
            return;
        }
        let mut destination = lock(&self.shared.destination);
        if matches!(*destination, LogDestination::Uninitialized) {
            *destination = initialize_log_destination(self.shared.config, self.shared.stderr_copy);
            self.shared.initialized.store(true, Ordering::Release);
        }
    }

    /// Counts one more guard; the first starts the writer thread. That thread opens the
    /// destination (creating the folder, archiving and pruning old logs), so the host's thread
    /// creating the first instance doesn't wait on that I/O. Records sent meanwhile queue in
    /// order.
    fn retain(&self) {
        let mut guards = lock(&self.shared.guards);
        *guards += 1;
        if *guards > 1 {
            return;
        }

        let (sender, receiver) = mpsc::sync_channel(ASYNC_LOG_QUEUE_CAPACITY);
        let worker = self.clone();
        match std::thread::Builder::new()
            .name("nova-log-writer".to_string())
            .spawn(move || {
                worker.ensure_initialized();
                async_file_writer_worker(worker.shared, receiver);
            }) {
            Ok(thread) => {
                *lock(&self.shared.async_writer) = Some(AsyncWriter { sender, thread });
                crate::rt::start_rt_log_drain();
                self.shared.mode.store(ASYNC_MODE, Ordering::Release);
            }
            Err(error) => {
                let message =
                    format!("[nova_log] failed to start async file log worker: {error}\n");
                self.ensure_initialized();
                let _ = self.write_blocking(message.as_bytes());
                self.shared.mode.store(BLOCKING_MODE, Ordering::Release);
            }
        }
    }

    /// Drops one guard; the last one stops the writer thread once it has written its queue.
    fn release(&self) {
        let mut guards = lock(&self.shared.guards);
        *guards = guards.saturating_sub(1);
        if *guards > 0 {
            return;
        }
        crate::rt::stop_rt_log_drain();
        self.shared.mode.store(BLOCKING_MODE, Ordering::Release);
        // Taken out first, so the lock isn't held while the thread finishes its queue.
        let async_writer = lock(&self.shared.async_writer).take();
        if let Some(AsyncWriter { sender, thread }) = async_writer {
            // The thread exits when the last sender is gone.
            drop(sender);
            let _ = thread.join();
        }
    }

    fn write_blocking(&self, buf: &[u8]) -> std::io::Result<()> {
        write_log_bytes_blocking(&mut lock(&self.shared.destination), buf)
    }

    fn flush_pending_blocking(&self) -> std::io::Result<()> {
        self.ensure_initialized();
        // Serializing against shutdown keeps the consumer alive until the barrier completes.
        let _guards = lock(&self.shared.guards);
        let sender = lock(&self.shared.async_writer)
            .as_ref()
            .map(|writer| writer.sender.clone());
        if let Some(sender) = sender {
            let (reply, result) = mpsc::sync_channel(1);
            sender
                .send(FileLogMessage::Flush(reply))
                .map_err(|_| std::io::Error::other("log writer disconnected"))?;
            result
                .recv()
                .map_err(|_| std::io::Error::other("log flush reply disconnected"))?
        } else {
            self.flush_blocking()
        }
    }

    fn flush_blocking(&self) -> std::io::Result<()> {
        flush_log_outputs(&mut lock(&self.shared.destination))
    }
}

/// The logger `log` calls. Its filter is built on the first record, not at installation:
/// building reads the environment and, in debug builds, a `.env` file, which the host's
/// thread loading the plugin shouldn't wait on.
struct NovaLogger {
    logger: OnceLock<Logger>,
    writer: LazyFileWriter,
    /// The real-time filter until `logger` is built.
    fallback_max_level: LevelFilter,
}

impl NovaLogger {
    fn logger(&self) -> &Logger {
        self.logger.get_or_init(|| {
            let logger = build_file_logger(self.writer.clone());
            let max_level = logger.filter();
            log::set_max_level(max_level);
            logger
        })
    }

    fn rt_enabled(&self, metadata: &Metadata<'_>) -> bool {
        match self.logger.get() {
            Some(logger) => logger.enabled(metadata),
            None => metadata.level() <= self.fallback_max_level,
        }
    }
}

impl Log for NovaLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.logger().enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        let logger = self.logger();
        if logger.enabled(record.metadata()) {
            crate::forward::forward(record);
        }
        logger.log(record);
    }

    fn flush(&self) {
        self.logger().flush();
    }
}

impl Write for LazyFileWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.shared.mode.load(Ordering::Acquire) == ASYNC_MODE {
            let send_result = lock(&self.shared.async_writer)
                .as_ref()
                .map(|writer| writer.sender.try_send(FileLogMessage::Write(buf.to_vec())));
            match send_result {
                Some(Ok(())) => return Ok(buf.len()),
                Some(Err(mpsc::TrySendError::Full(_))) => {
                    self.shared.dropped_records.fetch_add(1, Ordering::Relaxed);
                    return Ok(buf.len());
                }
                // The thread is stopping, or has died. `mode` isn't this path's to change:
                // a thread started since would be left idle behind blocking writes.
                Some(Err(mpsc::TrySendError::Disconnected(_))) | None => {}
            }
        }

        self.ensure_initialized();
        let _guards = lock(&self.shared.guards);
        self.write_blocking(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.shared.mode.load(Ordering::Acquire) == ASYNC_MODE {
            return Ok(());
        }
        self.flush_blocking()
    }
}

fn async_file_writer_worker(
    shared: Arc<LazyFileWriterShared>,
    receiver: mpsc::Receiver<FileLogMessage>,
) {
    loop {
        match receiver.recv_timeout(ASYNC_WORKER_RT_DRAIN_INTERVAL) {
            Ok(FileLogMessage::Write(buf)) => {
                write_dropped_record_notice_if_needed(&shared);
                let _ = write_log_bytes_blocking(&mut lock(&shared.destination), &buf);
                drain_rt_records_to_destination(&shared);
            }
            Ok(FileLogMessage::Flush(reply)) => {
                write_dropped_record_notice_if_needed(&shared);
                drain_rt_records_to_destination(&shared);
                let result = flush_log_outputs(&mut lock(&shared.destination));
                // The caller may have stopped waiting for the flush result.
                let _ = reply.send(result);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                write_dropped_record_notice_if_needed(&shared);
                drain_rt_records_to_destination(&shared);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    write_dropped_record_notice_if_needed(&shared);
    drain_rt_records_to_destination(&shared);
    let _ = flush_log_outputs(&mut lock(&shared.destination));
}

fn write_dropped_record_notice_if_needed(shared: &LazyFileWriterShared) {
    let dropped = shared.dropped_records.swap(0, Ordering::AcqRel);
    if dropped == 0 {
        return;
    }
    let message = format!("[nova_log] dropped {dropped} async file log records\n");
    let _ = write_log_bytes_blocking(&mut lock(&shared.destination), message.as_bytes());
}

/// The time now in UTC, `20261121_014302_096Z`, for archived log names. UTC like the
/// records' timestamps, and cheap: a process's first local time loads the time zone
/// database.
fn utc_timestamp() -> String {
    let now = OffsetDateTime::now_utc();
    let format = format_description!("[year][month][day]_[hour][minute][second]");
    let timestamp = now
        .format(format)
        .unwrap_or_else(|_| now.unix_timestamp().to_string());
    format!("{timestamp}_{:03}Z", now.millisecond())
}

#[cfg(test)]
mod tests;
