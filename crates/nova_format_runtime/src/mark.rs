//! A mark that stands for the length of a call.

/// Sets a mark now and takes it down when dropped, so it comes down even when the call it
/// stands around panics (the panic is caught further out, at the foreign boundary, and the
/// instance lives on).
///
/// ```
/// # use std::cell::Cell;
/// # use nova_format_runtime::Marked;
/// let scanning = Cell::new(false);
/// {
///     let _scanning = Marked::new(|on| scanning.set(on));
///     assert!(scanning.get());
/// }
/// assert!(!scanning.get());
/// ```
#[must_use = "the mark comes down when this is dropped"]
pub struct Marked<F: FnMut(bool)>(F);

impl<F: FnMut(bool)> std::fmt::Debug for Marked<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Marked").finish_non_exhaustive()
    }
}

impl<F: FnMut(bool)> Marked<F> {
    /// Calls `set(true)` now; `set(false)` follows on drop.
    pub fn new(mut set: F) -> Self {
        set(true);
        Self(set)
    }
}

impl<F: FnMut(bool)> Drop for Marked<F> {
    fn drop(&mut self) {
        (self.0)(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn the_mark_comes_down_when_the_call_panics() {
        let mark = Cell::new(false);
        let seen_inside = Cell::new(false);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _marked = Marked::new(|on| mark.set(on));
            seen_inside.set(mark.get());
            panic!("the plugin");
        }));
        assert!(result.is_err());
        assert!(seen_inside.get());
        assert!(!mark.get());
    }
}
