// [Freqlab Nova] Bookkeeping for sharing one WebView2 environment between webviews.
//
// Platform-free so it is unit-tested everywhere; `webview2::environment` drives it with COM
// objects on Windows.
//
// One environment serves every webview with the same data folder and options (Microsoft:
// a data folder has one browser process, and environments for it must use the same
// options). The environment lives while a webview holds a lease on it and is dropped with
// the last lease, so the browser process exits once every editor in the host has closed and
// the next editor starts on the newest installed runtime. A failed environment (its browser
// process died, or a controller couldn't be created on it) is forgotten at once: webviews
// still holding it keep their lease, new webviews get a fresh environment.

/// One lease on a shared environment, identified by its key and generation. Releasing a
/// lease for an environment that was forgotten in the meantime does nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeaseId<K> {
  pub(crate) key: K,
  pub(crate) generation: u64,
}

/// What [`SharedEnvironments::acquire`] asks of the caller.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Acquire<K, E> {
  /// The environment exists: use it, and release the lease when done.
  Ready(E, LeaseId<K>),
  /// Another webview is creating it; the waiter runs when it's done.
  Joined,
  /// Nobody is creating it: create it, then call [`SharedEnvironments::complete`] with this
  /// generation. The waiter runs then.
  Create(u64),
}

enum State<E, W> {
  Creating(Vec<W>),
  Ready { environment: E, leases: usize },
}

struct Slot<K, E, W> {
  key: K,
  generation: u64,
  state: State<E, W>,
}

/// Environments by key, generic over the environment type `E`, the creation error `F` and
/// the waiter `W` (a callback in the COM glue) so the rules can be tested without WebView2.
pub(crate) struct SharedEnvironments<K, E, W> {
  slots: Vec<Slot<K, E, W>>,
  next_generation: u64,
}

impl<K: Clone + PartialEq, E: Clone, W> SharedEnvironments<K, E, W> {
  pub(crate) const fn new() -> Self {
    Self {
      slots: Vec::new(),
      next_generation: 1,
    }
  }

  fn slot_mut(&mut self, key: &K) -> Option<&mut Slot<K, E, W>> {
    self.slots.iter_mut().find(|slot| &slot.key == key)
  }

  /// Asks for the environment for `key`. `waiter` is kept only for [`Acquire::Joined`] and
  /// [`Acquire::Create`]; with [`Acquire::Ready`] it's returned unused.
  pub(crate) fn acquire(&mut self, key: K, waiter: W) -> (Acquire<K, E>, Option<W>) {
    if let Some(slot) = self.slot_mut(&key) {
      let generation = slot.generation;
      return match &mut slot.state {
        State::Ready {
          environment,
          leases,
        } => {
          *leases += 1;
          (
            Acquire::Ready(environment.clone(), LeaseId { key, generation }),
            Some(waiter),
          )
        }
        State::Creating(waiters) => {
          waiters.push(waiter);
          (Acquire::Joined, None)
        }
      };
    }
    let generation = self.next_generation;
    self.next_generation += 1;
    self.slots.push(Slot {
      key,
      generation,
      state: State::Creating(vec![waiter]),
    });
    (Acquire::Create(generation), None)
  }

  /// Records the outcome of creating `key`'s environment `generation`. Returns every waiter
  /// with what to give it: the environment and a lease each, or the error.
  #[allow(clippy::type_complexity)]
  pub(crate) fn complete<F: Clone>(
    &mut self,
    key: &K,
    generation: u64,
    result: Result<E, F>,
  ) -> Vec<(W, Result<(E, LeaseId<K>), F>)> {
    let index = self
      .slots
      .iter()
      .position(|slot| &slot.key == key && slot.generation == generation);
    let Some(index) = index else {
      return Vec::new();
    };
    let State::Creating(waiters) =
      std::mem::replace(&mut self.slots[index].state, State::Creating(Vec::new()))
    else {
      return Vec::new();
    };
    match result {
      Ok(environment) => {
        self.slots[index].state = State::Ready {
          environment: environment.clone(),
          leases: waiters.len(),
        };
        let lease = LeaseId {
          key: key.clone(),
          generation,
        };
        waiters
          .into_iter()
          .map(|waiter| (waiter, Ok((environment.clone(), lease.clone()))))
          .collect()
      }
      Err(error) => {
        self.slots.remove(index);
        waiters
          .into_iter()
          .map(|waiter| (waiter, Err(error.clone())))
          .collect()
      }
    }
  }

  /// Gives a lease back. Returns the environment once its last lease is gone, for the caller
  /// to drop outside any borrow of this cache.
  pub(crate) fn release(&mut self, lease: &LeaseId<K>) -> Option<E> {
    let index = self
      .slots
      .iter()
      .position(|slot| slot.key == lease.key && slot.generation == lease.generation)?;
    let State::Ready { leases, .. } = &mut self.slots[index].state else {
      return None;
    };
    *leases = leases.saturating_sub(1);
    if *leases > 0 {
      return None;
    }
    match self.slots.remove(index).state {
      State::Ready { environment, .. } => Some(environment),
      State::Creating(_) => None,
    }
  }

  /// Forgets a ready environment so the next [`Self::acquire`] creates a new one. Leases
  /// already handed out stay valid; their release becomes a no-op. A creation in flight is
  /// left alone. Returns the forgotten environment, for the caller to drop outside any borrow
  /// of this cache.
  pub(crate) fn forget(&mut self, lease: &LeaseId<K>) -> Option<E> {
    let index = self.slots.iter().position(|slot| {
      slot.key == lease.key
        && slot.generation == lease.generation
        && matches!(slot.state, State::Ready { .. })
    })?;
    match self.slots.remove(index).state {
      State::Ready { environment, .. } => Some(environment),
      State::Creating(_) => None,
    }
  }

  #[cfg(test)]
  fn leases(&self, key: &K) -> Option<usize> {
    self.slots.iter().find_map(|slot| match &slot.state {
      State::Ready { leases, .. } if &slot.key == key => Some(*leases),
      _ => None,
    })
  }
}

/// [Freqlab Nova] Whether creating an environment failed because its data folder is held by
/// another browser process with different options, or can't be written:
/// `HRESULT_FROM_WIN32(ERROR_INVALID_STATE)`, `E_ACCESSDENIED`, or a sharing or lock
/// violation. Retrying in another folder can work; retrying in the same one can't.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_data_folder_conflict(hresult: i32) -> bool {
  const ERROR_INVALID_STATE: u32 = 0x8007_139F;
  const E_ACCESSDENIED: u32 = 0x8007_0005;
  const ERROR_SHARING_VIOLATION: u32 = 0x8007_0020;
  const ERROR_LOCK_VIOLATION: u32 = 0x8007_0021;
  matches!(
    hresult as u32,
    ERROR_INVALID_STATE | E_ACCESSDENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION
  )
}

/// [Freqlab Nova] The data folder this process falls back to when its own is held by another
/// process (two hosts of the same name, or a browser process that hasn't exited yet):
/// a sibling suffixed with the process ID, so no two live processes share it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn process_data_folder(data_folder: &str, process_id: u32) -> String {
  let trimmed = data_folder.trim_end_matches(['\\', '/']);
  format!("{trimmed}-pid{process_id}")
}

#[cfg(test)]
mod tests {
  use super::*;

  type Cache = SharedEnvironments<&'static str, u32, &'static str>;

  #[test]
  fn webviews_with_one_data_folder_share_one_environment() {
    let mut cache = Cache::new();
    let (first, _) = cache.acquire("gain", "editor 1");
    let Acquire::Create(generation) = first else {
      panic!("the first editor creates the environment");
    };
    assert_eq!(cache.acquire("gain", "editor 2"), (Acquire::Joined, None));

    let handed = cache.complete::<()>(&"gain", generation, Ok(7));
    assert_eq!(handed.len(), 2, "both waiting editors get it");
    assert!(handed
      .iter()
      .all(|(_, result)| matches!(result, Ok((7, _)))));
    assert_eq!(cache.leases(&"gain"), Some(2));

    let (third, unused) = cache.acquire("gain", "editor 3");
    assert!(matches!(third, Acquire::Ready(7, _)));
    assert_eq!(unused, Some("editor 3"));
    assert_eq!(cache.leases(&"gain"), Some(3));

    let (other, _) = cache.acquire("synth", "editor 4");
    assert!(
      matches!(other, Acquire::Create(_)),
      "another data folder gets its own environment"
    );
  }

  #[test]
  fn the_environment_is_dropped_with_its_last_lease() {
    let mut cache = Cache::new();
    let (Acquire::Create(generation), _) = cache.acquire("gain", "a") else {
      unreachable!()
    };
    let lease = cache.complete::<()>(&"gain", generation, Ok(1))[0]
      .1
      .clone()
      .unwrap()
      .1;
    let (Acquire::Ready(_, second), _) = cache.acquire("gain", "b") else {
      unreachable!()
    };
    assert_eq!(cache.release(&lease), None, "one editor is still open");
    assert_eq!(cache.release(&second), Some(1), "the last editor closed");
    assert_eq!(cache.leases(&"gain"), None);
    assert!(
      matches!(cache.acquire("gain", "c").0, Acquire::Create(_)),
      "the next editor starts a new environment (on the newest runtime)"
    );
  }

  #[test]
  fn a_failed_creation_fails_every_waiter_and_is_retried_fresh() {
    let mut cache = Cache::new();
    let (Acquire::Create(generation), _) = cache.acquire("gain", "a") else {
      unreachable!()
    };
    cache.acquire("gain", "b");
    let handed = cache.complete(&"gain", generation, Err("E_FAIL"));
    assert_eq!(handed.len(), 2);
    assert!(handed.iter().all(|(_, result)| result == &Err("E_FAIL")));
    let (Acquire::Create(next), _) = cache.acquire("gain", "c") else {
      panic!("a failed environment isn't kept");
    };
    assert_ne!(next, generation);
  }

  #[test]
  fn a_forgotten_environment_is_replaced_while_old_leases_stay_harmless() {
    let mut cache = Cache::new();
    let (Acquire::Create(generation), _) = cache.acquire("gain", "a") else {
      unreachable!()
    };
    let old = cache.complete::<()>(&"gain", generation, Ok(1))[0]
      .1
      .clone()
      .unwrap()
      .1;
    // Its browser process died, or a controller couldn't be created on it.
    assert_eq!(cache.forget(&old), Some(1));
    let (Acquire::Create(fresh), _) = cache.acquire("gain", "b") else {
      panic!("a fresh environment after forgetting");
    };
    let new = cache.complete::<()>(&"gain", fresh, Ok(2))[0]
      .1
      .clone()
      .unwrap()
      .1;
    assert_eq!(cache.release(&old), None, "the old lease releases nothing");
    assert_eq!(cache.forget(&old), None);
    assert_eq!(
      cache.leases(&"gain"),
      Some(1),
      "the new environment is untouched"
    );
    assert_eq!(cache.release(&new), Some(2));
  }

  #[test]
  fn a_creation_completed_after_being_superseded_is_ignored() {
    let mut cache = Cache::new();
    assert!(cache.complete::<()>(&"gain", 42, Ok(1)).is_empty());
  }

  #[test]
  fn data_folder_conflicts_are_told_from_other_failures() {
    assert!(is_data_folder_conflict(0x8007_139F_u32 as i32));
    assert!(is_data_folder_conflict(0x8007_0005_u32 as i32));
    assert!(is_data_folder_conflict(0x8007_0020_u32 as i32));
    assert!(!is_data_folder_conflict(0x8000_4005_u32 as i32), "E_FAIL");
    assert!(
      !is_data_folder_conflict(0x8007_0002_u32 as i32),
      "no runtime (file not found) isn't fixed by another folder"
    );
  }

  #[test]
  fn the_fallback_folder_is_a_per_process_sibling() {
    assert_eq!(
      process_data_folder(
        r"C:\Users\a\AppData\Local\Vendor\Gain\webview\REAPER\",
        4242
      ),
      r"C:\Users\a\AppData\Local\Vendor\Gain\webview\REAPER-pid4242"
    );
  }
}
