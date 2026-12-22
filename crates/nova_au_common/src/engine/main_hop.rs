//! Activation and deactivation for a plugin that needs the main thread for them.
//!
//! AU hosts make the calls that activate a unit (`AudioUnitInitialize`,
//! `allocateRenderResources`) from whichever thread they like: pluginval initializes every
//! unit on a worker, and an out-of-process AUv3 is allocated on its XPC connection. A
//! plugin whose instance says its activation needs the main thread
//! (`PluginInstance::activation_needs_main_thread`, read once when the engine is created)
//! has both calls moved there.
//!
//! The hop is bounded ([`run_on_main_within`]): a host whose main thread is waiting for
//! the call that is being answered never takes the work up, and the call fails after
//! [`MAIN_THREAD_WAIT`]. The work on the main thread takes the front end's host lock only
//! if it is free, and the caller releases its own hold on it for the wait, so the two
//! threads can't wait for each other.

use std::sync::Arc;

use parking_lot::ReentrantMutexGuard;

use super::UnitHost;
use crate::main_thread::{MAIN_THREAD_WAIT, MainHop, is_main_thread, run_on_main_within};

/// Activates the unit for a call the host made on this thread: here, or on the main
/// thread for a plugin that needs it. `held` is the caller's hold on its host lock, its
/// only one, released while the main thread works. A failure is logged; false when the
/// plugin did not activate.
pub fn activate_from_host<U: UnitHost, T: ?Sized>(
    unit: &Arc<U>,
    held: &mut ReentrantMutexGuard<'_, T>,
) -> bool {
    let engine = unit.engine();
    if !engine.activates_on_main || is_main_thread() {
        return activate_logged(unit);
    }
    let on_main = unit.clone();
    let hopped = ReentrantMutexGuard::unlocked(held, || {
        run_on_main_within(MAIN_THREAD_WAIT, move || {
            on_main.with_host_lock_if_free(|| activate_logged(&on_main))
        })
    });
    match hopped {
        MainHop::Ran(Some(activated)) => activated,
        MainHop::Ran(None) => {
            log::warn!(
                "{}: activation failed: the main thread couldn't try, because another \
                 thread, or this one further up its stack, holds the unit",
                engine.label()
            );
            false
        }
        MainHop::NotTakenUp => {
            log::warn!(
                "{}: activation failed: the main thread didn't take it up within {} ms",
                engine.label(),
                MAIN_THREAD_WAIT.as_millis()
            );
            false
        }
        MainHop::Panicked => {
            log::warn!(
                "{}: activation failed: it panicked on the main thread",
                engine.label()
            );
            false
        }
    }
}

fn activate_logged<U: UnitHost>(unit: &Arc<U>) -> bool {
    let activated = unit.activate();
    if let Err(error) = &activated {
        unit.engine().log_activation_failure(error);
    }
    activated.is_ok()
}

/// Deactivates the unit for a call the host made on this thread: here, or on the main
/// thread for a plugin that needs it. `held` is the caller's only hold on its host lock.
///
/// A host's teardown can't fail, so when the main thread doesn't take the deactivation up
/// in time, or finds the unit held, the plugin is deactivated here after all, which such a
/// plugin may do incompletely; that is logged. A deactivation that panicked on the main
/// thread is not tried again.
pub fn deactivate_from_host<U: UnitHost, T: ?Sized>(
    unit: &Arc<U>,
    held: &mut ReentrantMutexGuard<'_, T>,
) {
    let engine = unit.engine();
    if !engine.activates_on_main || is_main_thread() {
        engine.deactivate();
        return;
    }
    let on_main = unit.clone();
    let hopped = ReentrantMutexGuard::unlocked(held, || {
        run_on_main_within(MAIN_THREAD_WAIT, move || {
            on_main.with_host_lock_if_free(|| on_main.engine().deactivate())
        })
    });
    let why = match hopped {
        MainHop::Ran(Some(())) => return,
        MainHop::Panicked => {
            log::warn!(
                "{}: the deactivation panicked on the main thread",
                engine.label()
            );
            return;
        }
        MainHop::Ran(None) => "found the unit held by another thread".to_owned(),
        MainHop::NotTakenUp => format!(
            "didn't take the deactivation up within {} ms",
            MAIN_THREAD_WAIT.as_millis()
        ),
    };
    log::warn!(
        "{}: the main thread {why}; deactivating a plugin that needs the main thread on \
         another thread",
        engine.label()
    );
    engine.deactivate();
}
