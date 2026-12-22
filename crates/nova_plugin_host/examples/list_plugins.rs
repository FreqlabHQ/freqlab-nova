//! Scans CLAP folders, each file in a child process (this same program, re-run as the
//! scanner), caches the result, and lists the plugins found:
//!
//! ```text
//! cargo run -p nova_plugin_host --example list_plugins -- [folder...]
//! ```
//!
//! Without folders it scans the CLAP spec's folders and `CLAP_PATH`. A second run reads the
//! cache and only scans files that changed.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line example: the terminal is its output"
)]

use std::path::PathBuf;

use nova_plugin_host::{KnownPluginList, OutOfProcessScanner, SortOrder, default_search_paths};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // When re-run as the scanner child, scan one file and exit.
    if let Some(code) = nova_plugin_host::helper_main() {
        std::process::exit(code);
    }
    let folders: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let folders = if folders.is_empty() {
        default_search_paths()
    } else {
        folders
    };
    let cache = std::env::temp_dir().join("nova-list-plugins.json");
    let mut list = KnownPluginList::load(&cache).unwrap_or_else(|error| {
        eprintln!("ignoring the cache ({error}); rescanning");
        KnownPluginList::new()
    });
    let scanner = OutOfProcessScanner::current_exe()?;
    let report = list.scan(&scanner, &folders, |file, done, total| {
        eprintln!("[{}/{total}] {}", done + 1, file.display());
    });
    list.save(&cache)?;
    for plugin in list.sorted(SortOrder::Category) {
        let ports = plugin.ports.as_ref().map_or(String::new(), |ports| {
            format!(
                " {:?} in, {:?} out, {} params{}",
                ports.audio_inputs,
                ports.audio_outputs,
                ports.params,
                if ports.has_gui { ", editor" } else { "" }
            )
        });
        println!(
            "{:<12} {} ({}) {}{ports}",
            format!("{:?}", plugin.category()),
            plugin.name,
            plugin.vendor,
            plugin.id
        );
    }
    for (file, error) in &report.failed {
        eprintln!("failed: {}: {error}", file.display());
    }
    for file in list.blocked() {
        eprintln!("blocked: {}", file.display());
    }
    eprintln!(
        "{} scanned, {} unchanged, cache at {}",
        report.scanned.len(),
        report.skipped.len(),
        cache.display()
    );
    Ok(())
}
