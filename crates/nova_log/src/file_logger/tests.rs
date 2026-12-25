use super::*;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn timestamps_are_utc_to_the_millisecond() {
    let timestamp = utc_timestamp();
    assert_eq!(timestamp.len(), 20);
    assert_eq!(timestamp.chars().nth(8).unwrap(), '_');
    assert_eq!(timestamp.chars().nth(15).unwrap(), '_');
    assert!(timestamp.ends_with('Z'));
}

#[test]
fn records_written_from_many_threads_reach_the_file_whole() {
    let _drain = lock(&crate::rt::TEST_DRAIN_LOCK);
    let temp = TempDir::new("nova_log_threads");
    let path = temp.path().join("threads.log");
    let writer = RetainedWriter::new(file_config("Threads", &path));

    let threads = (0..10)
        .map(|thread| {
            let mut writer = writer.0.clone();
            std::thread::spawn(move || {
                for record in 0..100 {
                    // One `write` a record, as the logger makes.
                    let line = format!("thread {thread} record {record}\n");
                    writer.write_all(line.as_bytes()).unwrap();
                }
            })
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().unwrap();
    }
    writer.0.flush_pending_blocking().unwrap();

    let mut written = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    written.sort();
    let mut expected = (0..10)
        .flat_map(|thread| (0..100).map(move |record| format!("thread {thread} record {record}")))
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(written, expected);
}

/// `LogOutput::File` names a file to append to, whatever it is called: only a session log
/// the logger named itself is archived.
#[test]
fn a_named_file_is_appended_to_even_when_it_is_called_like_a_session_log() {
    let temp = TempDir::new("nova_log_named_file");
    let path = temp.path().join("Mine Latest.log");
    std::fs::write(&path, "last session\n").unwrap();
    let config = file_config("Mine", &path);
    assert_eq!(
        resolve_log_file(&config),
        Some(LogFile::Appended(path.clone()))
    );

    let mut writer = LazyFileWriter::new(config, StderrCopy::Never);
    writer.write_all(b"this session\n").unwrap();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "last session\nthis session\n"
    );
    assert_eq!(log_files(temp.path()), std::slice::from_ref(&path));
    assert_eq!(
        collect_recent_log_files_from_current(
            &LogFile::Appended(path.clone()),
            &RecentLogFilesOptions::default()
        )
        .unwrap(),
        [path]
    );
}

#[test]
fn a_session_log_archives_the_last_session_and_starts_afresh() {
    let temp = TempDir::new("nova_log_session_file");
    let dir: &'static str = Box::leak(temp.path().to_str().unwrap().to_string().into_boxed_str());
    let config = LogConfig::with_output("Mine", LogOutput::Directory(dir));
    let latest = temp.path().join("Mine Latest.log");
    std::fs::write(&latest, "last session\n").unwrap();
    assert_eq!(
        resolve_log_file(&config),
        Some(LogFile::Session {
            path: latest.clone(),
            stem: "Mine".to_string()
        })
    );

    let mut writer = LazyFileWriter::new(config, StderrCopy::Never);
    writer.write_all(b"this session\n").unwrap();

    assert_eq!(std::fs::read_to_string(&latest).unwrap(), "this session\n");
    let files = log_files(temp.path());
    assert_eq!(files.len(), 2);
    let archive = files.iter().find(|path| **path != latest).unwrap();
    assert_eq!(std::fs::read_to_string(archive).unwrap(), "last session\n");
}

/// A plugin's file log stays off the host's stderr, which may be a pipe nobody drains.
#[test]
fn only_a_standalone_file_log_is_copied_to_stderr() {
    let temp = TempDir::new("nova_log_stderr_copy");
    let config = file_config("Copy", &temp.path().join("copy.log"));
    for (stderr_copy, copied) in [(StderrCopy::Never, false), (StderrCopy::Always, true)] {
        let destination = initialize_log_destination(config, stderr_copy);
        assert!(
            matches!(destination, LogDestination::File { copy_to_stderr, .. } if copy_to_stderr == copied),
            "{stderr_copy:?}"
        );
    }
}

/// A write that finds the writer thread gone (the last guard is being dropped) writes the
/// record itself and leaves the mode to the code that starts and stops the thread: were
/// it to set blocking mode here, a thread started meanwhile would idle for good.
#[test]
fn a_write_that_finds_the_thread_gone_leaves_the_mode_alone() {
    let _drain = lock(&crate::rt::TEST_DRAIN_LOCK);
    let temp = TempDir::new("nova_log_mode");
    let path = temp.path().join("mode.log");
    let mut writer = RetainedWriter::new(file_config("Mode", &path));
    // As a release would, after the write below has read the mode.
    let stopping = lock(&writer.0.shared.async_writer).take();

    writer.0.write_all(b"written directly\n").unwrap();

    assert_eq!(writer.0.shared.mode.load(Ordering::Acquire), ASYNC_MODE);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "written directly\n"
    );
    *lock(&writer.0.shared.async_writer) = stopping;
}

#[test]
fn log_file_stem_replaces_path_unsafe_characters() {
    assert_eq!(log_file_stem("TestApp"), "TestApp");
    assert_eq!(log_file_stem("Bad/Name:Plugin"), "Bad_Name_Plugin");
    assert_eq!(log_file_stem("   "), "Application");
}

#[test]
fn archive_existing_latest_log_moves_latest_to_timestamped_log() {
    let temp_dir = TempDir::new("nova_log_archive_latest");
    let latest = temp_dir.path().join("TestApp Latest.log");
    std::fs::write(&latest, "previous session").unwrap();

    archive_existing_latest_log(&latest, "TestApp").unwrap();

    assert!(!latest.exists());
    let archived = log_files(temp_dir.path());
    assert_eq!(archived.len(), 1);
    let archived_name = archived[0].file_name().unwrap().to_string_lossy();
    assert!(archived_name.starts_with("TestApp "));
    assert!(archived_name.ends_with(".log"));
    assert_ne!(archived_name, "TestApp Latest.log");
    assert_eq!(
        std::fs::read_to_string(&archived[0]).unwrap(),
        "previous session",
    );
}

#[test]
fn collect_recent_log_files_includes_latest_first_and_respects_limit() {
    let temp_dir = TempDir::new("nova_log_collect_recent");
    let latest = temp_dir.path().join("TestApp Latest.log");
    let archived1 = temp_dir.path().join("TestApp 20260101_000000_000.log");
    let archived2 = temp_dir.path().join("TestApp 20260102_000000_000.log");
    let other = temp_dir.path().join("Other 20260103_000000_000.log");
    std::fs::write(&latest, "latest").unwrap();
    std::fs::write(&archived1, "archived1").unwrap();
    std::fs::write(&archived2, "archived2").unwrap();
    std::fs::write(&other, "other").unwrap();

    let files = collect_recent_log_files_from_current(
        &LogFile::Session {
            path: latest.clone(),
            stem: "TestApp".to_string(),
        },
        &RecentLogFilesOptions {
            max_files: 2,
            max_total_bytes: 1024,
        },
    )
    .unwrap();

    assert_eq!(files.len(), 2);
    assert_eq!(files[0], latest);
    assert!(files[1] == archived1 || files[1] == archived2);
    assert!(!files.contains(&other));
}

#[test]
fn rotate_logs_keeps_max_archived_logs() {
    let temp_dir = TempDir::new("nova_log_rotate");
    for index in 0..(MAX_LOG_FILES + 2) {
        let file = temp_dir
            .path()
            .join(format!("TestApp 20260101_000000_{index:03}.log"));
        std::fs::write(&file, format!("log {index}")).unwrap();
        // Give every archive a distinct age without relying on filesystem clock resolution.
        std::fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(index as u64)),
            )
            .unwrap();
    }
    std::fs::write(temp_dir.path().join("TestApp Latest.log"), "latest").unwrap();

    rotate_logs(temp_dir.path(), "TestApp");

    let archived = log_files(temp_dir.path())
        .into_iter()
        .filter(|path| path.file_name().unwrap().to_string_lossy() != "TestApp Latest.log")
        .collect::<Vec<_>>();
    assert_eq!(archived.len(), MAX_LOG_FILES);
    for index in 0..(MAX_LOG_FILES + 2) {
        let path = temp_dir
            .path()
            .join(format!("TestApp 20260101_000000_{index:03}.log"));
        assert_eq!(path.exists(), index >= 2);
    }
    assert!(temp_dir.path().join("TestApp Latest.log").exists());
}

#[test]
fn parse_dotenv_rust_log_reads_last_non_empty_rust_log() {
    let content = r#"
            # nova_log reads this only in development builds
            OTHER=value
            export RUST_LOG="nova_gain=debug,nova_log=trace"
            RUST_LOG=nova_gain=info # the last definition wins
        "#;

    assert_eq!(
        parse_dotenv_rust_log(content).as_deref(),
        Some("nova_gain=info"),
    );
}

#[test]
fn parse_dotenv_rust_log_ignores_empty_rust_log() {
    assert_eq!(parse_dotenv_rust_log("RUST_LOG=\n"), None);
}

#[test]
fn debug_dotenv_path_prefers_repository_root() {
    let temp_dir = TempDir::new("nova_log_dotenv_root");
    std::fs::create_dir(temp_dir.path().join(".git")).unwrap();
    std::fs::write(temp_dir.path().join(".env"), "RUST_LOG=info").unwrap();

    let crate_dir = temp_dir.path().join("plugins").join("gain");
    std::fs::create_dir_all(&crate_dir).unwrap();
    std::fs::write(crate_dir.join(".env"), "RUST_LOG=trace").unwrap();

    let expected = temp_dir.path().join(".env");
    assert_eq!(
        debug_dotenv_path(&crate_dir).as_deref(),
        Some(expected.as_path()),
    );
}

#[test]
fn debug_dotenv_path_falls_back_to_nearest_dotenv_when_repository_root_has_none() {
    let temp_dir = TempDir::new("nova_log_dotenv_fallback");
    std::fs::create_dir(temp_dir.path().join(".git")).unwrap();

    let crate_dir = temp_dir.path().join("plugins").join("gain");
    std::fs::create_dir_all(&crate_dir).unwrap();
    std::fs::write(crate_dir.join(".env"), "RUST_LOG=trace").unwrap();

    let expected = crate_dir.join(".env");
    assert_eq!(
        debug_dotenv_path(&crate_dir).as_deref(),
        Some(expected.as_path()),
    );
}

#[test]
fn parse_dotenv_rust_log_strips_comment_after_quoted_value() {
    assert_eq!(
        parse_dotenv_rust_log(r#"RUST_LOG="debug" # comment"#).as_deref(),
        Some("debug"),
    );
    assert_eq!(
        parse_dotenv_rust_log("RUST_LOG='nova_gain=trace' # comment").as_deref(),
        Some("nova_gain=trace"),
    );
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}_{nanos}"));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A configuration that appends to `path`.
fn file_config(app_name: &'static str, path: &Path) -> LogConfig {
    let path: &'static str = Box::leak(path.to_str().unwrap().to_string().into_boxed_str());
    LogConfig::with_output(app_name, LogOutput::File(path))
}

/// A writer with its thread running, stopped when the test ends.
struct RetainedWriter(LazyFileWriter);

impl RetainedWriter {
    fn new(config: LogConfig) -> Self {
        let writer = LazyFileWriter::new(config, StderrCopy::Never);
        writer.retain();
        Self(writer)
    }
}

impl Drop for RetainedWriter {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn log_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "log"))
        .collect::<Vec<_>>();
    files.sort();
    files
}

// A completed flush must include queued records and allow subsequent writes.
#[test]
fn flush_waits_for_queued_records_and_keeps_writer_active() {
    let _drain = lock(&crate::rt::TEST_DRAIN_LOCK);
    let temp = TempDir::new("nova-log-flush-barrier");
    let path = temp.path().join("barrier.log");
    let mut writer = RetainedWriter::new(file_config("Barrier", &path));
    writer.0.write_all(b"before flush\n").unwrap();
    writer.0.flush_pending_blocking().unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("before flush")
    );
    writer.0.write_all(b"after flush\n").unwrap();
    writer.0.flush_pending_blocking().unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("after flush")
    );
}

#[test]
fn the_debugger_target_is_chosen_by_config_or_environment() {
    assert!(wants_debugger(&LogOutput::Debugger, None));
    assert!(wants_debugger(&LogOutput::Stderr, Some("debugger")));
    assert!(wants_debugger(&LogOutput::File("x.log"), Some(" WinDbg ")));
    assert!(!wants_debugger(&LogOutput::Stderr, Some("stderr")));
    assert!(!wants_debugger(&LogOutput::Stderr, None));
    // The debugger target has no log file.
    let config = LogConfig::with_output("debugger-test", LogOutput::Debugger);
    assert_eq!(resolve_log_file(&config), None);
    // Writing to it works everywhere (stderr off Windows).
    let mut destination = LogDestination::Debugger;
    write_log_bytes_blocking(&mut destination, b"[nova_log] debugger target test\n").unwrap();
    flush_log_outputs(&mut destination).unwrap();
}

#[test]
fn debugger_records_are_nul_terminated_utf16_without_interior_nuls() {
    let wide = debugger::wide_record(b"gain \xff 0.5\0dB\n");
    assert_eq!(wide.last(), Some(&0));
    assert_eq!(wide.iter().filter(|&&unit| unit == 0).count(), 1);
    let text = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
    assert_eq!(text, "gain \u{fffd} 0.5dB\n");
    assert_eq!(debugger::wide_record(b""), vec![0]);
    assert_eq!(debugger::wide_record("é".as_bytes()), vec![0xe9, 0]);
}

#[test]
fn records_use_env_loggers_default_layout() {
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let sink = Sink::default();
    let logger = Builder::new()
        .format(write_record)
        .filter_level(LevelFilter::Trace)
        .target(Target::Pipe(Box::new(sink.clone())))
        .build();
    logger.log(
        &Record::builder()
            .level(Level::Warn)
            .target("nova_gain::dsp")
            .args(format_args!("first\nsecond"))
            .build(),
    );
    logger.flush();

    let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    // [YYYY-MM-DDTHH:MM:SSZ WARN  nova_gain::dsp] first
    let (timestamp, rest) = text.strip_prefix('[').unwrap().split_at(20);
    assert_eq!(timestamp.len(), 20);
    assert_eq!(&timestamp[4..5], "-");
    assert_eq!(&timestamp[10..11], "T");
    assert!(timestamp.ends_with('Z'));
    assert_eq!(rest, " WARN  nova_gain::dsp] first\n    second\n");
}

#[test]
fn real_time_records_start_like_regular_ones() {
    let _drain = lock(&crate::rt::TEST_DRAIN_LOCK);
    crate::rt::start_rt_log_drain();
    crate::rt::write_rt_log(Level::Warn, "nova_gain::dsp", format_args!("late block"));
    crate::rt::stop_rt_log_drain();
    let mut lines = Vec::new();
    crate::rt::drain_rt_logs_to(|record| lines.push(rt_drain::rt_line(record)));
    let text = String::from_utf8(lines.concat()).unwrap();
    // [YYYY-MM-DDTHH:MM:SSZ WARN  nova_gain::dsp] [rt] seq=<n> late block
    let (timestamp, rest) = text.strip_prefix('[').unwrap().split_at(20);
    assert_eq!(&timestamp[4..5], "-");
    assert_eq!(&timestamp[10..11], "T");
    assert!(timestamp.ends_with('Z'));
    assert!(
        rest.starts_with(" WARN  nova_gain::dsp] [rt] seq="),
        "{text}"
    );
    assert!(rest.ends_with(" late block\n"), "{text}");
}

/// A thread that panicked while it held the destination must not take the writer thread,
/// and with it the host, down when the next real-time record is drained.
#[test]
fn draining_real_time_records_survives_a_poisoned_destination() {
    let _drain = lock(&crate::rt::TEST_DRAIN_LOCK);
    let writer = LazyFileWriter::new(
        LogConfig::with_output("PoisonTest", LogOutput::Stderr),
        StderrCopy::Never,
    );
    let shared = writer.shared;
    let poisoner = shared.clone();
    let _ = std::thread::spawn(move || {
        let _held = poisoner.destination.lock().unwrap();
        panic!("poison the destination lock");
    })
    .join();
    assert!(shared.destination.is_poisoned());

    crate::rt::start_rt_log_drain();
    crate::rt::write_rt_log(Level::Warn, "test", format_args!("after the poison"));
    crate::rt::stop_rt_log_drain();
    drain_rt_records_to_destination(&shared);
}

#[test]
fn only_the_default_output_searches_for_a_debug_dotenv() {
    assert_eq!(
        LogConfig::new("App", Some("/work/plugin/.log")).debug_dotenv_search_dir(),
        Some(Path::new("/work/plugin/.log"))
    );
    assert_eq!(LogConfig::new("App", None).debug_dotenv_search_dir(), None);
    for output in [
        LogOutput::Directory("/logs"),
        LogOutput::File("/logs/app.log"),
        LogOutput::Stderr,
        LogOutput::Debugger,
    ] {
        let config = LogConfig::with_output("App", output);
        assert_eq!(config.debug_dotenv_search_dir(), None);
    }
}

#[test]
fn an_archive_is_the_stem_and_a_timestamp_only() {
    for archived in [
        "Gain 20260101_000000_000Z.log",
        "Gain 20260101_000000_000Z-3.log",
        "Gain 20260101_000000_000.log",
    ] {
        assert!(
            recent_logs::is_archived_log_file_name(archived, "Gain"),
            "{archived}"
        );
    }
    for other in [
        "Gain Latest.log",
        "Gain Pro 20260101_000000_000Z.log",
        "Gain Pro Latest.log",
        "Gain 2 20260101_000000_000Z.log",
        "Gain 20260101_000000_000Z.txt",
        "Gainer 20260101_000000_000Z.log",
    ] {
        assert!(
            !recent_logs::is_archived_log_file_name(other, "Gain"),
            "{other}"
        );
    }
}

/// The guard count and the writer thread change under one lock, so the thread runs exactly
/// while a guard is alive however the guards' lifetimes interleave.
#[test]
fn the_writer_thread_runs_while_any_guard_is_alive() {
    let _drain = lock(&crate::rt::TEST_DRAIN_LOCK);
    let writer = LazyFileWriter::new(
        LogConfig::with_output("Guards", LogOutput::Stderr),
        StderrCopy::Never,
    );
    let running = |writer: &LazyFileWriter| lock(&writer.shared.async_writer).is_some();

    let first = start_async_file_logger(writer.clone());
    let second = start_async_file_logger(writer.clone());
    assert!(running(&writer));
    drop(first);
    assert!(running(&writer), "the second guard still holds it");
    assert_eq!(*lock(&writer.shared.guards), 1);
    drop(second);
    assert!(!running(&writer));
    assert_eq!(writer.shared.mode.load(Ordering::Acquire), BLOCKING_MODE);

    let third = start_async_file_logger(writer.clone());
    assert!(running(&writer));
    assert_eq!(writer.shared.mode.load(Ordering::Acquire), ASYNC_MODE);
    drop(third);
    assert_eq!(*lock(&writer.shared.guards), 0);
}
