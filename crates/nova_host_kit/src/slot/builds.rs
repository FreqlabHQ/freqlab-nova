//! New builds of the hosted plugin: the running build's state carried into the next (or,
//! when the next refuses it, its parameter values, matched as the macros are), and the
//! last build that worked kept, bundle and state, to go back to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use nova_plugin_host::PluginDescription;
use serde::Serialize;

use super::{Slot, SlotError, StartState};
use crate::copies::BundleCopy;
use crate::diagnostics::Level;
use crate::plugin::LoadedPlugin;
use crate::rematch::{MappingHint, ParamShape, carry, rematch};
use crate::source::Resolved;

/// What a load's plugin started from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum StateOutcome {
    /// Its own defaults.
    #[default]
    Fresh,
    /// The state it was given.
    Restored,
    /// It refused the previous build's state; `values` parameters were set from the
    /// previous build's values instead (the refused state is kept as the previous state).
    Rebuilt {
        /// How many parameters were set.
        values: usize,
    },
    /// It refused the state it was given, and there were no values to fall back on.
    Refused,
}

/// The build a newer one replaced, kept to roll back to.
#[derive(Debug, Clone, PartialEq)]
pub struct LastGood {
    /// Its description points at a copy of its bundle (the original is the new build's
    /// now), when copies are kept ([`Slot::set_build_copies`]).
    pub resolved: Resolved,
    /// The name of the source it came from.
    pub source: String,
    /// Its state when it was replaced.
    pub state: Vec<u8>,
}

/// What a new build starts from: the running build's state and parameter values.
pub(super) struct Carried {
    pub(super) state: Vec<u8>,
    /// Each parameter of the running build with its value.
    pub(super) values: Vec<(ParamShape, f64)>,
    pub(super) hint: Option<MappingHint>,
}

impl Slot {
    /// Keeps a copy of each build loaded from now on under `dir`, so the last one that
    /// worked can be loaded again after its bundle was rebuilt (`None` stops).
    pub fn set_build_copies(&mut self, dir: Option<PathBuf>) {
        self.build_copies = dir;
    }

    /// Copies the running build's bundle now (before a rebuild overwrites it), if copies
    /// are kept and it has none yet.
    pub fn keep_build(&mut self) {
        if self.current_copy.is_some() || self.build_copies.is_none() {
            return;
        }
        let Some(path) = self
            .current
            .as_ref()
            .map(|current| current.plugin.description().path.clone())
        else {
            return;
        };
        if self.is_build_copy(&path) {
            // Loaded from one of this slot's copies already (a rollback).
            self.current_copy = Some(path);
            return;
        }
        if let Err(error) = self.copy_bundle(&path) {
            self.log.push(
                Level::Warning,
                format!("couldn't keep a copy of {}: {error}", path.display()),
            );
        }
    }

    /// Copies `bundle` into the copies folder as the running build's copy, remembering the
    /// folder as one this slot made.
    fn copy_bundle(&mut self, bundle: &Path) -> std::io::Result<()> {
        let dir = self
            .build_copies
            .as_ref()
            .ok_or_else(|| std::io::Error::other("no folder for copies"))?;
        let copy = BundleCopy::make(bundle, dir)?;
        self.current_copy = Some(copy.path().to_path_buf());
        self.made_copies.insert(copy.folder().to_path_buf(), copy);
        Ok(())
    }

    /// The folder of `path` when `path` is one of this slot's copies: `<copies>/<folder>/
    /// <bundle>`, with nothing but plain names after the copies folder, the folder (once
    /// symlinks are resolved) directly inside it, and made by this slot. Anything else,
    /// such as a path from a project that steps out with `..`, is not a copy.
    fn copy_folder_of(&self, path: &Path) -> Option<PathBuf> {
        use std::path::Component;
        let dir = self.build_copies.as_ref()?;
        let rest = path.strip_prefix(dir).ok()?;
        let parts: Vec<Component<'_>> = rest.components().collect();
        let [Component::Normal(folder), Component::Normal(_)] = parts.as_slice() else {
            return None;
        };
        let folder = dir.join(folder);
        let real_dir = dir.canonicalize().ok()?;
        let real_folder = folder.canonicalize().ok()?;
        (real_folder.parent() == Some(real_dir.as_path()) && self.made_copies.contains_key(&folder))
            .then_some(folder)
    }

    /// Whether `path` is one of the build copies this slot made.
    pub fn is_build_copy(&self, path: &Path) -> bool {
        self.copy_folder_of(path).is_some()
    }

    /// The build to roll back to, if a newer one replaced a working one.
    pub fn last_good(&self) -> Option<&LastGood> {
        self.last_good.as_ref()
    }

    /// The state the running build was given when it replaced the previous one (kept
    /// whether or not it was accepted).
    pub fn previous_state(&self) -> Option<&[u8]> {
        self.previous_state.as_deref()
    }

    /// What the running build started from.
    pub fn state_outcome(&self) -> StateOutcome {
        self.state_outcome
    }

    /// Loads the last build that worked again, with the state it had.
    ///
    /// # Errors
    ///
    /// [`SlotError::NoEarlierBuild`] when there is no earlier build; otherwise as
    /// [`Slot::load`], and the earlier build stays available to roll back to.
    pub fn roll_back(&mut self) -> Result<(), SlotError> {
        let good = self.last_good.take().ok_or(SlotError::NoEarlierBuild)?;
        let state = StartState::Bytes(good.state.clone());
        match self.load(&good.resolved, &good.source, state) {
            Ok(()) => {
                self.log.push(
                    Level::Info,
                    format!("rolled back to {}", good.resolved.version),
                );
                Ok(())
            }
            Err(error) => {
                self.last_good = Some(good);
                Err(error)
            }
        }
    }

    /// The running build's state and values, for the next build.
    pub(super) fn carried(&mut self, hint: Option<MappingHint>) -> Carried {
        let state = self.plugin_state();
        let values = match &self.current {
            Some(current) if self.crash.is_none() => current
                .plugin
                .params()
                .iter()
                .filter_map(|info| {
                    let value = current.plugin.param_value(info.id)?;
                    Some((ParamShape::of(info), value))
                })
                .collect(),
            _ => Vec::new(),
        };
        Carried {
            state,
            values,
            hint,
        }
    }

    /// Starts `plugin` (a new build) from `carried`: its state, else its values matched to
    /// the build's parameters and carried in their own units.
    pub(super) fn start_new_build(
        &mut self,
        plugin: &mut LoadedPlugin,
        carried: &Carried,
    ) -> StateOutcome {
        if carried.state.is_empty() && carried.values.is_empty() {
            return StateOutcome::Fresh;
        }
        let refusal = if carried.state.is_empty() {
            "no state".to_owned()
        } else {
            match plugin.load_state(&carried.state) {
                Ok(()) => return StateOutcome::Restored,
                Err(error) => error.to_string(),
            }
        };
        if carried.values.is_empty() {
            self.log.push(
                Level::Warning,
                format!("the new build refused the state: {refusal}"),
            );
            return StateOutcome::Refused;
        }
        let new: Vec<ParamShape> = plugin.params().iter().map(ParamShape::of).collect();
        let new_by_id: HashMap<u32, &ParamShape> = new.iter().map(|p| (p.id, p)).collect();
        let old: Vec<ParamShape> = carried.values.iter().map(|(s, _)| s.clone()).collect();
        let mut values = 0;
        for ((shape, plain), matched) in
            carried
                .values
                .iter()
                .zip(rematch(&old, &new, carried.hint.as_ref()))
        {
            let Some(&to) = matched.id().and_then(|id| new_by_id.get(&id)) else {
                continue;
            };
            let (normalized, _) = carry(shape.to_normalized(*plain), shape, to);
            if plugin.set_param(to.id, to.to_plain(normalized)).is_ok() {
                values += 1;
            }
        }
        self.log.push(
            Level::Warning,
            format!(
                "the new build refused the state ({refusal}): {values} parameters set from the last build's values"
            ),
        );
        StateOutcome::Rebuilt { values }
    }

    /// After a new build replaced `old` (its description, version, source and state):
    /// `old` becomes the build to roll back to, unless it had crashed (the last good one
    /// stays) or its bundle is gone with no copy kept.
    pub(super) fn retire_build(
        &mut self,
        old: (PluginDescription, String, String),
        old_copy: Option<PathBuf>,
        state: Vec<u8>,
        crashed: bool,
    ) {
        let (mut description, version, source) = old;
        if crashed {
            self.drop_copy(old_copy);
            return;
        }
        match old_copy {
            Some(copy) => description.path = copy,
            // The original bundle is the new build now: nothing to load the old one from.
            None if self
                .current
                .as_ref()
                .is_some_and(|c| c.plugin.description().path == description.path) =>
            {
                return;
            }
            None => {}
        }
        if let Some(previous) = self.last_good.take() {
            self.drop_copy(Some(previous.resolved.description.path));
        }
        self.last_good = Some(LastGood {
            resolved: Resolved {
                description,
                version,
            },
            source,
            state,
        });
    }

    /// Deletes a copy this slot made; anything else is left alone.
    pub(super) fn drop_copy(&mut self, copy: Option<PathBuf>) {
        let Some(folder) = copy.and_then(|copy| self.copy_folder_of(&copy)) else {
            return;
        };
        // Dropping the copy deletes it.
        self.made_copies.remove(&folder);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use crate::plugin::LoadOptions;
    use crate::slot::{LatencyMode, Slot, SlotConfig};
    use crate::testing::{scratch, shapes};

    fn slot_with_copies(dir: &Path) -> Slot {
        let mut slot = Slot::new(
            SlotConfig {
                inputs: shapes(&[2]),
                outputs: shapes(&[2]),
                crossfade: Duration::from_millis(5),
                latency: LatencyMode::Exact,
            },
            LoadOptions::default(),
        );
        slot.set_build_copies(Some(dir.join("copies")));
        slot
    }

    /// A folder with a file in it, standing for a user's folder or a bundle.
    fn folder(path: &Path) -> std::path::PathBuf {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("keep.txt"), b"mine").unwrap();
        path.to_path_buf()
    }

    #[test]
    fn only_copies_the_slot_made_are_deleted() {
        let dir = scratch("copies");
        let mut slot = slot_with_copies(&dir);
        let copies = dir.join("copies");
        std::fs::create_dir_all(&copies).unwrap();
        let documents = folder(&dir.join("Documents/foo"));
        // A project's path stepping out of the copies folder.
        let escaping = copies.join("../Documents/foo/x.clap");
        // A folder inside the copies folder that the slot didn't make, and one that is a
        // symlink pointing out of it.
        let planted = folder(&copies.join("planted"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&documents, copies.join("link")).unwrap();
        for path in [
            escaping,
            planted.join("x.clap"),
            copies.join("link/x.clap"),
            copies.join("x.clap"),
            copies.clone(),
        ] {
            assert!(
                !slot.is_build_copy(&path),
                "{} isn't a copy",
                path.display()
            );
            slot.drop_copy(Some(path));
        }
        assert!(documents.join("keep.txt").exists());
        assert!(planted.join("keep.txt").exists());
        assert!(copies.exists());

        // A copy the slot made is cleaned up.
        let bundle = folder(&dir.join("Build.clap"));
        slot.copy_bundle(&bundle).unwrap();
        let copy = slot.current_copy.take().unwrap();
        assert!(slot.is_build_copy(&copy));
        assert!(copy.join("keep.txt").exists());
        slot.drop_copy(Some(copy.clone()));
        assert!(!copy.exists());
        assert!(!slot.is_build_copy(&copy), "forgotten once deleted");
        assert!(bundle.join("keep.txt").exists(), "the original stays");
    }
}
