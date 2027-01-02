//! Warnings and errors a thread logs, also handed to whoever asked for them: a plugin
//! backend passes them on to its host's log while the host calls the plugin.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;

use log::{Level, Record};

/// Where a thread's warnings and errors also go: the level and the message.
pub type Forward = Arc<dyn Fn(Level, &str) + Send + Sync>;

thread_local! {
    static FORWARD: RefCell<Option<Forward>> = const { RefCell::new(None) };
}

/// Until the returned scope drops, the warnings and errors this thread logs also go to
/// `forward`. Scopes nest: the innermost one gets them until it drops.
pub fn forward_warnings(forward: Forward) -> ForwardScope {
    let previous = FORWARD
        .try_with(|slot| slot.replace(Some(forward)))
        .ok()
        .flatten();
    ForwardScope {
        previous,
        _thread: PhantomData,
    }
}

/// This thread's forward for the warnings and errors it logs, from [`forward_warnings`].
#[must_use = "records are forwarded only while the scope lives"]
pub struct ForwardScope {
    previous: Option<Forward>,
    /// A scope belongs to the thread that made it.
    _thread: PhantomData<*const ()>,
}

impl std::fmt::Debug for ForwardScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardScope").finish_non_exhaustive()
    }
}

impl Drop for ForwardScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        let _ = FORWARD.try_with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Hands `record` to this thread's forward when it is a warning or an error. Nova's
/// logger does it for each record it writes; a logger of another kind can call it too.
/// A forward that logs isn't handed its own records.
pub fn forward(record: &Record<'_>) {
    if record.level() > Level::Warn {
        return;
    }
    let Some(forward) = FORWARD
        .try_with(|slot| slot.borrow_mut().take())
        .ok()
        .flatten()
    else {
        return;
    };
    forward(record.level(), &record.args().to_string());
    let _ = FORWARD.try_with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(forward);
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn record(level: Level, message: &str) {
        forward(
            &Record::builder()
                .level(level)
                .args(format_args!("{message}"))
                .build(),
        );
    }

    type Kept = Arc<Mutex<Vec<(Level, String)>>>;

    /// A forward that keeps what it gets, and the list it keeps it in.
    fn keeper() -> (Forward, Kept) {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let into = kept.clone();
        let forward: Forward = Arc::new(move |level, message: &str| {
            into.lock().unwrap().push((level, message.to_owned()));
        });
        (forward, kept)
    }

    #[test]
    fn warnings_and_errors_reach_the_innermost_scope_while_it_lives() {
        let (outer, outer_kept) = keeper();
        let (inner, inner_kept) = keeper();
        record(Level::Warn, "before");
        {
            let _outer = forward_warnings(outer);
            record(Level::Warn, "outer warning");
            record(Level::Info, "outer info");
            {
                let _inner = forward_warnings(inner);
                record(Level::Error, "inner error");
            }
            record(Level::Error, "outer error");
        }
        record(Level::Warn, "after");
        assert_eq!(
            *outer_kept.lock().unwrap(),
            [
                (Level::Warn, "outer warning".to_owned()),
                (Level::Error, "outer error".to_owned()),
            ]
        );
        assert_eq!(
            *inner_kept.lock().unwrap(),
            [(Level::Error, "inner error".to_owned())]
        );
    }

    #[test]
    fn a_forward_that_logs_is_not_handed_its_own_records() {
        let calls = Arc::new(Mutex::new(0));
        let counted = calls.clone();
        let _scope = forward_warnings(Arc::new(move |_, _: &str| {
            *counted.lock().unwrap() += 1;
            record(Level::Warn, "from inside the forward");
        }));
        record(Level::Warn, "once");
        record(Level::Warn, "twice");
        assert_eq!(*calls.lock().unwrap(), 2);
    }
}
