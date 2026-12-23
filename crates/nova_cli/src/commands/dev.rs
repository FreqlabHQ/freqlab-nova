//! `nova dev` and `nova replay`: the editor in a browser on Vite's dev server, with
//! optional rebuilds of the DSP for a debug build open in a DAW.

use std::path::{Path, PathBuf};
use std::process::Command;

use nova_build_ops::{BuildConfig, BuildContext};
use nova_cli::errors::{CliError, CliResult, ErrorCode, classify};
use nova_cli::process::run_tool;
use nova_cli::project::{newest_source, require_pnpm};
use serde_json::{Value, json};

use crate::announce;

/// Copies a recording into the editor's public/recordings and returns its replay name.
pub(crate) fn install_recording(recording: &Path, gui: &Path) -> CliResult<String> {
    let text = std::fs::read_to_string(recording)?;
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        CliError::new(
            ErrorCode::RecordingInvalid,
            format!("{}: {error}", recording.display()),
        )
    })?;
    if value.get("format").and_then(Value::as_str) != Some("nova-recording") {
        return Err(CliError::new(
            ErrorCode::RecordingInvalid,
            format!("{} is not a nova-recording", recording.display()),
        ));
    }
    let name = recording
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| {
            stem.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect::<String>()
        })
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "replay".into());
    let directory = gui.join("public").join("recordings");
    std::fs::create_dir_all(&directory)?;
    std::fs::write(directory.join(format!("{name}.json")), text)?;
    Ok(name)
}

/// `nova dev --hot`: rebuilds the library the plugin's debug builds watch whenever
/// src-plugin changes, as `nova install` built it (and with `features`, for a build made
/// with `nova build --features`). A debug build open in a DAW loads the new library and
/// asks its host for a restart.
pub(crate) fn spawn_dsp_rebuilds(
    config: &BuildConfig,
    package: &str,
    plugin_dir: PathBuf,
    features: Vec<String>,
) -> CliResult<()> {
    let ctx = BuildContext::new(config, package)
        .map_err(|error| classify(ErrorCode::ProjectNotFound, error))?
        .with_cargo_features(features);
    let library = nova_build_ops::hot_reload_library(&ctx);
    std::thread::Builder::new()
        .name("nova-dev-hot".into())
        .spawn(move || {
            let sources = [plugin_dir.join("src"), plugin_dir.join("plugin.toml")];
            let stamp = || sources.iter().filter_map(|path| newest_source(path)).max();
            let mut seen = stamp();
            eprintln!(
                "Hot reload: rebuilding {} when {} changes",
                library.display(),
                plugin_dir.display()
            );
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let now = stamp();
                if now == seen {
                    continue;
                }
                seen = now;
                eprintln!("Hot reload: building {}…", ctx.package_name);
                match nova_build_ops::rebuild_hot_reload_library(&ctx) {
                    Ok(()) => eprintln!(
                        "Hot reload: built; debug instances reload their DSP when the host restarts them"
                    ),
                    Err(error) => eprintln!("Hot reload: {error}; keeping the last good DSP"),
                }
            }
        })?;
    Ok(())
}

/// Where the editor's Vite dev server answers: the port its `vite.config.ts` fixes
/// (`strictPort`, so it fails rather than move).
const DEV_SERVER_URL: &str = "http://127.0.0.1:5173/";

/// Runs the Vite dev server in `gui` until interrupted.
pub(crate) fn serve(
    gui: &Path,
    replay: Option<&str>,
    open: bool,
    json_mode: bool,
) -> CliResult<Value> {
    require_pnpm()?;
    let url = match replay {
        Some(name) => format!("{DEV_SERVER_URL}?replay={name}"),
        None => DEV_SERVER_URL.to_string(),
    };
    if json_mode {
        // The server runs until interrupted, so announce it first, as a JSON line.
        announce(
            if replay.is_some() { "replay" } else { "dev" },
            &json!({ "url": url, "gui": gui, "running": true }),
        );
    } else {
        eprintln!("Browser mode: {url}  (Ctrl-C to stop)");
    }
    if open {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else if cfg!(windows) {
            "explorer"
        } else {
            "xdg-open"
        };
        // Only a warning: the URL above still works.
        if let Err(error) = Command::new(opener).arg(&url).spawn() {
            eprintln!("warning: could not open a browser ({opener}: {error})");
        }
    }
    run_tool(
        nova_build_ops::tool_command("pnpm")
            .args(["run", "dev"])
            .current_dir(gui),
        "the dev server",
        ErrorCode::BuildFailed,
        json_mode,
    )?;
    Ok(json!({ "url": url, "summary": "dev server stopped" }))
}
