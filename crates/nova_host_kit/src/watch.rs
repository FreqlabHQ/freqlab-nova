//! Watching a plugin under development for new builds.
//!
//! Polls the bundle's modification time (its binary's, for a bundle: see
//! `nova_plugin_host::modified_time`) rather than using file-system events: a build writes
//! the binary in several steps (link, then `nova build`'s bundling and signing), and what
//! matters is when it has stopped changing. A change is reported once the time has been
//! stable for the settle period, so a half-written binary is never loaded.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a new build must stay unchanged before it is reported.
pub const DEFAULT_SETTLE: Duration = Duration::from_millis(700);

/// Watches one bundle or file.
#[derive(Debug, Clone)]
pub struct BundleWatcher {
    path: PathBuf,
    settle: Duration,
    /// The modification time last reported (or seen when watching started).
    reported: Option<u64>,
    /// A newer time seen, and when it was first seen at its current value.
    pending: Option<(Option<u64>, Instant)>,
}

/// What [`BundleWatcher::poll`] saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WatchEvent {
    /// A new build, settled: reload it.
    Changed,
    /// The file is gone (a clean build in progress, or deleted).
    Missing,
}

impl BundleWatcher {
    /// Watches `path`; its current build counts as seen, so only a later one is reported.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let reported = nova_plugin_host::modified_time(&path);
        Self {
            path,
            settle: DEFAULT_SETTLE,
            reported,
            pending: None,
        }
    }

    /// Reports a change only after it has been stable for `settle` (default
    /// [`DEFAULT_SETTLE`]).
    pub fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// The file or bundle watched.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Checks the file (cheap: one or two `stat`s); call it a few times a second.
    pub fn poll(&mut self) -> Option<WatchEvent> {
        self.poll_at(nova_plugin_host::modified_time(&self.path), Instant::now())
    }

    fn poll_at(&mut self, modified: Option<u64>, now: Instant) -> Option<WatchEvent> {
        if modified == self.reported {
            self.pending = None;
            return None;
        }
        match self.pending {
            Some((seen, since)) if seen == modified => {
                if now.duration_since(since) < self.settle {
                    return None;
                }
                self.pending = None;
                self.reported = modified;
                Some(if modified.is_some() {
                    WatchEvent::Changed
                } else {
                    WatchEvent::Missing
                })
            }
            _ => {
                self.pending = Some((modified, now));
                None
            }
        }
    }
}

/// Where `nova build` and `nova dev` put a project's bundles: for the project folder
/// `project` (the one holding `src-plugin`), the `.clap`, `.vst3` and `.component`
/// bundles under its workspace's `target/nova-plugins/<project>/nova/plugins/{debug,release}`
/// and `target/bundled`, newest first.
pub fn nova_build_outputs(project: &Path) -> Vec<PathBuf> {
    let name = project
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    let mut folders = Vec::new();
    for target in project
        .ancestors()
        .map(|dir| dir.join("target"))
        .filter(|t| t.is_dir())
    {
        if let Some(name) = &name {
            for profile in ["debug", "release"] {
                folders.push(
                    target
                        .join("nova-plugins")
                        .join(name)
                        .join("nova")
                        .join("plugins")
                        .join(profile),
                );
            }
        }
        folders.push(target.join("bundled"));
    }
    let mut found: Vec<(Option<u64>, PathBuf)> = nova_plugin_host::find_plugins(&folders)
        .into_iter()
        .map(|path| (nova_plugin_host::modified_time(&path), path))
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, path)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watcher(start: Option<u64>) -> BundleWatcher {
        BundleWatcher {
            path: PathBuf::from("/nowhere"),
            settle: Duration::from_millis(500),
            reported: start,
            pending: None,
        }
    }

    #[test]
    fn a_change_is_reported_once_it_has_settled() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut w = watcher(Some(10));
        assert_eq!(w.poll_at(Some(10), at(0)), None);
        // The linker writes, then bundling touches it again: still settling.
        assert_eq!(w.poll_at(Some(11), at(100)), None);
        assert_eq!(w.poll_at(Some(12), at(400)), None);
        assert_eq!(w.poll_at(Some(12), at(800)), None);
        assert_eq!(w.poll_at(Some(12), at(950)), Some(WatchEvent::Changed));
        assert_eq!(w.poll_at(Some(12), at(2000)), None);
    }

    #[test]
    fn a_vanished_bundle_is_reported_and_its_return_too() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut w = watcher(Some(10));
        assert_eq!(w.poll_at(None, at(0)), None);
        assert_eq!(w.poll_at(None, at(600)), Some(WatchEvent::Missing));
        assert_eq!(w.poll_at(Some(20), at(700)), None);
        assert_eq!(w.poll_at(Some(20), at(1300)), Some(WatchEvent::Changed));
    }

    #[test]
    fn a_file_on_disk_is_watched() {
        let dir = std::env::temp_dir().join(format!("nova-host-kit-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Plugin.clap");
        std::fs::write(&file, b"one").unwrap();
        let mut w = BundleWatcher::new(&file).with_settle(Duration::ZERO);
        assert_eq!(w.poll(), None);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(w.poll(), None, "seen, settling");
        assert_eq!(w.poll(), Some(WatchEvent::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_outputs_are_found_newest_first() {
        let root =
            std::env::temp_dir().join(format!("nova-host-kit-outputs-{}", std::process::id()));
        let project = root.join("my-synth");
        let release = root.join("target/nova-plugins/my-synth/nova/plugins/release");
        std::fs::create_dir_all(project.join("src-plugin")).unwrap();
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join("My Synth.clap"), b"x").unwrap();
        let found = nova_build_outputs(&project);
        assert_eq!(found, vec![release.join("My Synth.clap")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
