//! `nova record`: asks a running debug build of the plugin to record its signals and
//! parameter changes, and waits for the file.

use std::path::Path;

use nova_cli::errors::{CliError, CliResult, ErrorCode};
use serde_json::{Value, json};

use super::packages::PluginPackage;

/// The longest `nova record --seconds`.
const MAX_RECORD_SECONDS: f64 = 3600.0;

pub(crate) fn record(plugin: &PluginPackage, seconds: f64, out: Option<&Path>) -> CliResult<Value> {
    if !(seconds.is_finite() && seconds > 0.0 && seconds <= MAX_RECORD_SECONDS) {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!(
                "--seconds {seconds}: give a number of seconds above 0 and at most {MAX_RECORD_SECONDS}"
            ),
        ));
    }
    let out = match out {
        Some(path) => std::path::absolute(path)?,
        None => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |time| time.as_secs());
            plugin
                .root
                .join("src-gui/public/recordings")
                .join(format!("recording-{stamp}.json"))
        }
    };
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // An existing file stays until a plugin writes the new one (a request nobody answers
    // must not cost the user their old recording); the wait below looks for a newer file.
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    let previous = modified(&out);
    let dir = nova_signal::record_request_dir()
        .ok_or_else(|| CliError::new(ErrorCode::Io, "no home directory for record requests"))?;
    std::fs::create_dir_all(&dir)?;
    let request = nova_signal::record_request_file(&dir, &plugin.id);
    // Whole at its name or not there: an instance claims the file by renaming it the
    // moment it appears, and one half written would be claimed and found unreadable.
    nova_files::write_atomically(
        &request,
        json!({ "out": out, "seconds": seconds })
            .to_string()
            .as_bytes(),
    )?;
    eprintln!(
        "Asking a running debug build of {} to record {seconds} s…",
        plugin.name
    );
    // Instances look every half second; give them a few to claim it.
    let claim_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while request.exists() {
        if std::time::Instant::now() > claim_deadline {
            let _ = std::fs::remove_file(&request);
            return Err(CliError::new(
                ErrorCode::RecordTimeout,
                format!(
                    "no running debug build of {} answered. Open it in a DAW (debug build: `nova install`) or run `nova launch`, then try again.",
                    plugin.name
                ),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let done_deadline =
        std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds + 15.0);
    while modified(&out).is_none() || modified(&out) == previous {
        if std::time::Instant::now() > done_deadline {
            return Err(CliError::new(
                ErrorCode::RecordTimeout,
                format!(
                    "the plugin claimed the request but wrote no recording to {}",
                    out.display()
                ),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(json!({
        "out": out,
        "seconds": seconds,
        "summary": format!("recorded {seconds} s to {}\nReplay it: nova replay {}", out.display(), out.display()),
    }))
}
