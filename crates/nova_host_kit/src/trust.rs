//! What this machine's user approved, kept apart from projects.
//!
//! A project (a DAW session, a preset) may come from anyone, so nothing in it may decide
//! what native code the host runs or how: a restored state loads only plugins a registered
//! source resolves (the scanned plugin folders, a bundle the user chose to watch here), and
//! runs a plugin in the host's own process only if the user allowed that plugin here. Those
//! approvals live in a small file in the product's data folder, never in a project.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::lock::UpdateLock;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Approvals {
    /// Bundles outside the standard folders the user loaded or watched here
    /// (canonical paths).
    bundles: BTreeSet<PathBuf>,
    /// Plugins (identifiers) the user chose to run in process here.
    in_process: BTreeSet<String>,
}

/// The approvals in `file`: none when there is no file, an error when it can't be read or
/// isn't an approvals file.
fn read(file: &Path) -> std::io::Result<Approvals> {
    match nova_files::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Approvals::default()),
        Err(error) => Err(error),
    }
}

/// The local approvals store.
#[derive(Debug, Clone, Default)]
pub struct LocalTrust {
    file: Option<PathBuf>,
    approvals: Approvals,
}

impl LocalTrust {
    /// Reads `file` (missing or unreadable: nothing approved).
    pub fn load(file: PathBuf) -> Self {
        let approvals = read(&file).unwrap_or_else(|error| {
            log::warn!("{}: {error}; nothing is approved", file.display());
            Approvals::default()
        });
        Self {
            approvals,
            file: Some(file),
        }
    }

    /// Nothing approved, nothing saved (tests, or no data folder).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Applies `change` to the approvals as they are on disk now (other instances of the
    /// host write the same file) and saves them when it changed anything. A file that
    /// can't be read is left as it is: the change then holds for this instance only.
    fn change(&mut self, change: impl FnOnce(&mut Approvals) -> bool) {
        let Some(file) = &self.file else {
            change(&mut self.approvals);
            return;
        };
        match Self::update(file, change) {
            Ok(approvals) => self.approvals = approvals,
            Err((error, change)) => {
                log::warn!("{}: {error}; the approval isn't saved", file.display());
                change(&mut self.approvals);
            }
        }
    }

    /// Reads `file`, applies `change` and writes the result back when it changed
    /// anything, holding the file's lock throughout (or none, where [`UpdateLock`] says
    /// so). When the file can't be read `change` comes back unapplied.
    fn update<F: FnOnce(&mut Approvals) -> bool>(
        file: &Path,
        change: F,
    ) -> Result<Approvals, (std::io::Error, F)> {
        let _lock = UpdateLock::acquire(file);
        let mut approvals = match read(file) {
            Ok(approvals) => approvals,
            Err(error) => return Err((error, change)),
        };
        if change(&mut approvals) {
            let written = serde_json::to_vec_pretty(&approvals)
                .map_err(std::io::Error::other)
                .and_then(|json| nova_files::write_atomically(file, &json));
            if let Err(error) = written {
                // Not saved, but applied here: the caller keeps what it was given.
                log::warn!("{}: {error}; the approval isn't saved", file.display());
            }
        }
        Ok(approvals)
    }

    /// Records that the user chose `bundle` here (a click, not a project).
    pub fn approve_bundle(&mut self, bundle: &Path) {
        if let Ok(canonical) = bundle.canonicalize() {
            self.change(|approvals| approvals.bundles.insert(canonical));
        }
    }

    /// Whether the user approved `bundle` here (compared by its canonical path; false when it
    /// doesn't resolve).
    pub fn is_approved_bundle(&self, bundle: &Path) -> bool {
        bundle
            .canonicalize()
            .is_ok_and(|canonical| self.approvals.bundles.contains(&canonical))
    }

    /// Records the user's choice to run `identifier` in process (or not).
    pub fn set_in_process(&mut self, identifier: &str, allowed: bool) {
        self.change(|approvals| {
            if allowed {
                approvals.in_process.insert(identifier.to_owned())
            } else {
                approvals.in_process.remove(identifier)
            }
        });
    }

    /// Whether the user allowed `identifier` to run in process here.
    pub fn allows_in_process(&self, identifier: &str) -> bool {
        self.approvals.in_process.contains(identifier)
    }

    /// Whether the user may load `bundle` by its path (from a placeholder's "load from"
    /// button): inside a standard plugin folder, or a bundle approved here.
    pub fn may_load_path(&self, bundle: &Path) -> bool {
        in_standard_location(bundle) || self.is_approved_bundle(bundle)
    }
}

/// Whether `path` is inside one of the standard plugin folders of this machine (every
/// format's), following links.
pub fn in_standard_location(path: &Path) -> bool {
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    nova_plugin_host::all_search_paths()
        .iter()
        .filter_map(|folder| folder.canonicalize().ok())
        .any(|folder| canonical.starts_with(&folder) && canonical != folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_persist_and_only_cover_what_was_approved() {
        let dir = crate::testing::scratch("trust-store");
        std::fs::create_dir_all(dir.join("builds/My.clap")).unwrap();
        let bundle = dir.join("builds/My.clap");
        let file = dir.join("trust.json");
        let mut trust = LocalTrust::load(file.clone());
        assert!(!trust.may_load_path(&bundle), "not until the user chose it");
        trust.approve_bundle(&bundle);
        trust.set_in_process("clap:com.me.synth", true);
        let reloaded = LocalTrust::load(file);
        assert!(reloaded.may_load_path(&bundle));
        assert!(
            reloaded.may_load_path(&dir.join("builds/../builds/My.clap")),
            "the same bundle"
        );
        assert!(!reloaded.may_load_path(&dir.join("builds")));
        assert!(reloaded.allows_in_process("clap:com.me.synth"));
        assert!(!reloaded.allows_in_process("clap:com.other"));
        assert!(!in_standard_location(&bundle));
        assert!(!in_standard_location(Path::new("/nowhere/X.clap")));
    }

    #[test]
    fn two_stores_on_one_file_keep_each_others_approvals() {
        let dir = crate::testing::scratch("trust-shared");
        let file = dir.join("trust.json");
        let (mut one, mut two) = (
            LocalTrust::load(file.clone()),
            LocalTrust::load(file.clone()),
        );
        one.set_in_process("clap:a", true);
        two.set_in_process("clap:b", true);
        let saved = LocalTrust::load(file);
        assert!(saved.allows_in_process("clap:a") && saved.allows_in_process("clap:b"));
    }

    #[test]
    fn stores_approving_at_once_lose_nothing() {
        let file = crate::testing::scratch("trust-race").join("trust.json");
        let instances: Vec<_> = (0..4)
            .map(|instance| {
                let mut trust = LocalTrust::load(file.clone());
                std::thread::spawn(move || {
                    for plugin in 0..25 {
                        trust.set_in_process(&format!("clap:{instance}.{plugin}"), true);
                    }
                })
            })
            .collect();
        for instance in instances {
            instance.join().unwrap();
        }
        let saved = LocalTrust::load(file);
        assert_eq!(saved.approvals.in_process.len(), 100);
    }

    #[test]
    fn an_approval_is_saved_where_the_lock_cant_be_taken() {
        let file = crate::testing::scratch("trust-unlocked").join("trust.json");
        std::fs::create_dir(file.with_file_name("trust.json.lock")).unwrap();
        LocalTrust::load(file.clone()).set_in_process("clap:a", true);
        assert!(LocalTrust::load(file).allows_in_process("clap:a"));
    }

    #[test]
    fn a_damaged_store_approves_nothing_and_is_left_as_it_is() {
        let file = crate::testing::scratch("trust-bad").join("trust.json");
        let damaged = b"{\"in_process\": 5";
        std::fs::write(&file, damaged).unwrap();
        let mut trust = LocalTrust::load(file.clone());
        assert!(!trust.allows_in_process("anything"));
        // An approval then holds here, without replacing what the file had.
        trust.set_in_process("clap:a", true);
        assert!(trust.allows_in_process("clap:a"));
        assert_eq!(std::fs::read(&file).unwrap(), damaged);
    }
}
