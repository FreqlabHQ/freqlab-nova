//! The parent run: scan every bundle, check each plugin in a child process, write the
//! report.

use nova_plugin_host::{
    OutOfProcessScanner, PluginDescription, PluginFormat, Scanner, find_plugins,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::shared::STEPS;

pub(crate) fn run(args: &[String]) -> i32 {
    let mut scanner_path = None;
    let mut out = None;
    let mut timeout = 240u64;
    let mut presets = None;
    let mut folders = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--scanner" => scanner_path = iter.next().map(PathBuf::from),
            "--out" => out = iter.next().map(PathBuf::from),
            "--timeout" => timeout = iter.next().and_then(|t| t.parse().ok()).unwrap_or(240),
            "--presets" => presets = iter.next().map(PathBuf::from),
            _ => folders.push(PathBuf::from(arg)),
        }
    }
    let (Some(scanner_path), Some(out)) = (scanner_path, out) else {
        eprintln!("usage: plugin_zoo --scanner <nova-plugin-scanner> --out <dir> folder...");
        return 2;
    };
    let _ = std::fs::create_dir_all(out.join("logs"));
    // A crash inside a plugin's own scan is the plugin's, and the scanner child absorbs it.
    let scanner = OutOfProcessScanner::new(scanner_path).with_timeout(Duration::from_secs(60));
    let mut rows = Vec::new();
    for bundle in find_plugins(&folders) {
        eprintln!("scanning {}", bundle.display());
        let started = Instant::now();
        let scanned = scanner.scan(&bundle);
        let ms = started.elapsed().as_millis() as u64;
        let descriptions = match scanned {
            Ok(descriptions) if !descriptions.is_empty() => descriptions,
            Ok(_) => {
                rows.push(unscanned(&bundle, ms, "the scan found no plugins".into()));
                continue;
            }
            Err(error) => {
                rows.push(unscanned(&bundle, ms, error.to_string()));
                continue;
            }
        };
        for description in descriptions {
            eprintln!(
                "checking {} ({}, {})",
                description.name,
                description.format.name(),
                description.id
            );
            let scan = json!({
                "step": "scan", "status": "pass", "ms": ms,
                "detail": scan_detail(&description),
            });
            let mut steps = vec![scan];
            steps.extend(check_in_child(
                &description,
                &out,
                timeout,
                presets.as_deref(),
            ));
            rows.push(json!({
                "plugin": description.name,
                "vendor": description.vendor,
                "version": description.version,
                "format": description.format.name(),
                "id": description.id,
                "bundle": bundle,
                "steps": steps,
            }));
        }
    }
    let all: Vec<&str> = std::iter::once("scan").chain(STEPS).collect();
    let results = json!({ "steps": all, "rows": rows });
    let written = std::fs::write(
        out.join("results.json"),
        serde_json::to_string_pretty(&results).unwrap_or_default(),
    )
    .and_then(|()| std::fs::write(out.join("results.md"), markdown(&rows)));
    if let Err(error) = written {
        eprintln!("couldn't write the report: {error}");
        return 1;
    }
    eprintln!("results in {}", out.display());
    0
}

fn scan_detail(description: &PluginDescription) -> String {
    let ports = description
        .ports
        .as_ref()
        .map_or("not instantiated".into(), |p| {
            format!(
                "in {:?}, out {:?}, notes in {}, {} params{}",
                p.audio_inputs,
                p.audio_outputs,
                p.note_inputs,
                p.params,
                if p.has_gui { ", editor" } else { "" }
            )
        });
    format!("{} {}: {ports}", description.vendor, description.version)
}

fn unscanned(bundle: &Path, ms: u64, error: String) -> Value {
    let mut steps = vec![json!({"step": "scan", "status": "fail", "ms": ms, "detail": error})];
    steps.extend(
        STEPS
            .iter()
            .map(|step| json!({"step": step, "status": "not run"})),
    );
    json!({
        "plugin": bundle.file_stem().map(|s| s.to_string_lossy().into_owned()),
        "format": PluginFormat::from_path(bundle).map_or("?", PluginFormat::name),
        "bundle": bundle,
        "steps": steps,
    })
}

/// Runs the checks for one plugin in a child process and turns its step log (and how it
/// ended) into step results.
///
/// `presets` holds states to load, named like the `.state` files this writes to `logs`
/// (`FORMAT-plugin.id.state`), so a plugin can be given a session.
fn check_in_child(
    description: &PluginDescription,
    out: &Path,
    timeout: u64,
    presets: Option<&Path>,
) -> Vec<Value> {
    let slug: String = format!("{}-{}", description.format.name(), description.id)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let description_file = out.join("logs").join(format!("{slug}.description.json"));
    let steps_file = out.join("logs").join(format!("{slug}.steps.jsonl"));
    let log_file = out.join("logs").join(format!("{slug}.log"));
    let _ = std::fs::remove_file(&steps_file);
    let prepared = serde_json::to_vec_pretty(description)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&description_file, bytes))
        .and_then(|()| std::fs::File::create(&log_file));
    let log = match prepared {
        Ok(log) => log,
        Err(error) => {
            return vec![
                json!({"step": "load", "status": "fail", "detail": format!("couldn't start the child: {error}")}),
            ];
        }
    };
    let spawned = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg("--check-one")
            .arg(&description_file)
            .arg(&steps_file)
            .args(
                presets
                    .map(|dir| dir.join(format!("{slug}.state")))
                    .filter(|file| file.exists()),
            )
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
    });
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return vec![
                json!({"step": "load", "status": "fail", "detail": format!("couldn't start the child: {error}")}),
            ];
        }
    };
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > Duration::from_secs(timeout) => {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };

    let text = std::fs::read_to_string(&steps_file).unwrap_or_default();
    let mut results: Vec<Value> = Vec::new();
    // The step begun last and not yet ended: the one the child died in, if it did.
    let mut open: Option<String> = None;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(step) = value.get("begin").and_then(Value::as_str) {
            open = Some(step.to_owned());
        } else {
            open = None;
            results.push(value);
        }
    }
    let ending = if timed_out {
        format!("timed out after {timeout} s (killed)")
    } else {
        match status {
            Some(status) => {
                use std::os::unix::process::ExitStatusExt;
                match (status.code(), status.signal()) {
                    (Some(0), _) => String::new(),
                    (_, Some(signal)) => format!("crashed with signal {signal}"),
                    (Some(code), _) => format!("exited with code {code}"),
                    _ => "ended abnormally".into(),
                }
            }
            None => "lost the child".into(),
        }
    };
    let tail = log_tail(&log_file, 800);
    if let Some(step) = open {
        let status = if timed_out { "timeout" } else { "crash" };
        results.push(
            json!({"step": step, "status": status, "detail": format!("{ending}; log: {tail}")}),
        );
    }
    let done: Vec<String> = results
        .iter()
        .filter_map(|r| r.get("step").and_then(Value::as_str).map(String::from))
        .collect();
    for step in STEPS {
        if step == "exit" {
            if !done.iter().any(|s| s == "exit") {
                let status = match (ending.is_empty(), timed_out) {
                    (true, _) => "pass",
                    (false, true) => "timeout",
                    (false, false) => "crash",
                };
                let detail = if ending.is_empty() {
                    "exited cleanly".to_owned()
                } else {
                    format!("{ending}; log: {tail}")
                };
                results.push(json!({"step": "exit", "status": status, "detail": detail}));
            }
        } else if !done.iter().any(|s| s == step) {
            results.push(json!({"step": step, "status": "not run"}));
        }
    }
    results.sort_by_key(|r| {
        let step = r.get("step").and_then(Value::as_str).unwrap_or("");
        STEPS.iter().position(|s| *s == step).unwrap_or(STEPS.len())
    });
    results
}

fn log_tail(path: &Path, limit: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let start = text.len().saturating_sub(limit);
    let start = (start..text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    text[start..].trim().replace('\n', " | ")
}

fn markdown(rows: &[Value]) -> String {
    let all: Vec<&str> = std::iter::once("scan").chain(STEPS).collect();
    let mut text = String::from("## Results\n\n| Plugin | Format |");
    for step in &all {
        text.push_str(&format!(" {step} |"));
    }
    text.push_str("\n|---|---|");
    text.push_str(&"---|".repeat(all.len()));
    text.push('\n');
    let mut details = String::new();
    for row in rows {
        let plugin = row["plugin"].as_str().unwrap_or("?");
        let format = row["format"].as_str().unwrap_or("?");
        text.push_str(&format!("| {plugin} | {format} |"));
        for step in &all {
            let result = row["steps"]
                .as_array()
                .and_then(|steps| steps.iter().find(|s| s["step"] == *step));
            let status = result
                .and_then(|r| r["status"].as_str())
                .unwrap_or("not run");
            let cell = match result.and_then(|r| r["ms"].as_u64()) {
                Some(ms) => format!("{status} {ms}ms"),
                None => status.to_owned(),
            };
            text.push_str(&format!(" {cell} |"));
            let detail = result.and_then(|r| r["detail"].as_str()).unwrap_or("");
            if !matches!(status, "pass" | "not run" | "skip") || detail.contains("note:") {
                details.push_str(&format!(
                    "- {plugin} ({format}) {step}: {status}: {detail}\n"
                ));
            }
        }
        text.push('\n');
    }
    text.push_str("\n### Not passing, and passes with notes\n\n");
    text.push_str(if details.is_empty() {
        "None.\n"
    } else {
        &details
    });
    text.push_str("\n### Skipped steps\n\n");
    for row in rows {
        for step in row["steps"].as_array().into_iter().flatten() {
            if step["status"] == "skip" {
                text.push_str(&format!(
                    "- {} ({}) {}: {}\n",
                    row["plugin"].as_str().unwrap_or("?"),
                    row["format"].as_str().unwrap_or("?"),
                    step["step"].as_str().unwrap_or("?"),
                    step["detail"].as_str().unwrap_or("")
                ));
            }
        }
    }
    text
}
