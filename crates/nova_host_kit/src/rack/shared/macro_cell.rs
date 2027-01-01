//! One macro as the processor sees it: a value, and the hosted parameter it drives.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::macros::MACRO_DEFAULT;
use crate::rematch::plain_value;
use crate::slot_graph::ParamTarget;

/// An `f64` in an atomic.
pub(crate) struct AtomicF64(AtomicU64);

impl AtomicF64 {
    pub(crate) fn new(value: f64) -> Self {
        Self(AtomicU64::new(value.to_bits()))
    }

    pub(crate) fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Acquire))
    }

    pub(crate) fn set(&self, value: f64) {
        self.0.store(value.to_bits(), Ordering::Release);
    }
}

/// The hosted parameter a macro drives, with its plain range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CellTarget {
    /// Where its slot's parameter changes go.
    pub(crate) to: ParamTarget,
    pub(crate) param_id: u32,
    pub(crate) min: f64,
    pub(crate) max: f64,
    pub(crate) stepped: bool,
}

/// A macro's value as the hosted parameter it drives: which slot, which parameter, and
/// the plain value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MacroValue {
    pub(crate) to: ParamTarget,
    pub(crate) param_id: u32,
    pub(crate) value: f64,
}

/// How often a reader looks again while the target is being rewritten. The rewrite is a
/// handful of stores, so a second look nearly always finds it done; the bound is for a
/// main thread preempted in the middle of one.
const READ_TRIES: usize = 4;

/// One macro: its value, and its target as one unit. The audio thread reads the target
/// while the main thread remaps it, and a parameter ID from one mapping with the range of
/// another would send the old parameter a value scaled for the new one.
pub(crate) struct MacroCell {
    pub(crate) value: AtomicF64,
    /// Odd while the main thread rewrites the target, and different after: a reader
    /// that saw it change looks again, and never waits.
    version: AtomicU32,
    mapped: AtomicBool,
    /// [`ParamTarget::to_bits`].
    to: AtomicU64,
    param_id: AtomicU32,
    min: AtomicF64,
    max: AtomicF64,
    stepped: AtomicBool,
    /// Changed without an event to carry it (a flush, a new mapping): sent next block.
    pub(crate) pending: AtomicBool,
}

impl MacroCell {
    pub(crate) fn new() -> Self {
        Self {
            value: AtomicF64::new(MACRO_DEFAULT),
            version: AtomicU32::new(0),
            mapped: AtomicBool::new(false),
            to: AtomicU64::new(0),
            param_id: AtomicU32::new(0),
            min: AtomicF64::new(0.0),
            max: AtomicF64::new(1.0),
            stepped: AtomicBool::new(false),
            pending: AtomicBool::new(false),
        }
    }

    /// `[main-thread]` Maps the macro to `target`, or to nothing. One writer at a time:
    /// the main thread. Set [`pending`](Self::pending) afterwards, so a block that looked
    /// during the rewrite sends the value at the next one.
    pub(crate) fn set_target(&self, target: Option<CellTarget>) {
        self.version.fetch_add(1, Ordering::AcqRel);
        self.mapped.store(target.is_some(), Ordering::Release);
        if let Some(target) = target {
            self.to.store(target.to.to_bits(), Ordering::Release);
            self.param_id.store(target.param_id, Ordering::Release);
            self.min.set(target.min);
            self.max.set(target.max);
            self.stepped.store(target.stepped, Ordering::Release);
        }
        self.version.fetch_add(1, Ordering::AcqRel);
    }

    /// The target as one mapping wrote it: `None` when unmapped, and when a rewrite
    /// outlasted [`READ_TRIES`] looks. Real-time safe.
    ///
    /// Every field is stored with `Release` and loaded with `Acquire`, so a reader that
    /// loaded any field of a rewrite also sees that rewrite's version when it looks again.
    fn target(&self) -> Option<CellTarget> {
        for _ in 0..READ_TRIES {
            let version = self.version.load(Ordering::Acquire);
            if version % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let target = self.mapped.load(Ordering::Acquire).then(|| CellTarget {
                to: ParamTarget::from_bits(self.to.load(Ordering::Acquire)),
                param_id: self.param_id.load(Ordering::Acquire),
                min: self.min.get(),
                max: self.max.get(),
                stepped: self.stepped.load(Ordering::Acquire),
            });
            if self.version.load(Ordering::Acquire) == version {
                return target;
            }
        }
        None
    }

    /// The hosted parameter and its plain value for the macro's value. Real-time safe.
    pub(crate) fn plain(&self) -> Option<MacroValue> {
        self.plain_at(self.value.get())
    }

    /// The hosted parameter and its plain value for the macro at `normalized`.
    pub(crate) fn plain_at(&self, normalized: f64) -> Option<MacroValue> {
        let target = self.target()?;
        Some(MacroValue {
            to: target.to,
            param_id: target.param_id,
            value: plain_value(target.min, target.max, target.stepped, normalized),
        })
    }

    /// The macro's 0..1 for the hosted parameter's plain value, when mapped.
    pub(crate) fn normalized_at(&self, plain: f64) -> Option<f64> {
        let CellTarget { min, max, .. } = self.target()?;
        (max > min && plain.is_finite()).then(|| ((plain - min) / (max - min)).clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{CellTarget, MacroCell, MacroValue};
    use crate::slot_graph::{ParamTarget, SlotId};

    /// The first slot's parameter lane.
    const FIRST: ParamTarget = ParamTarget::from_bits(1 << 32);
    /// Another slot's.
    const SECOND: ParamTarget = ParamTarget::from_bits((2 << 32) | 1);

    const CUTOFF: CellTarget = CellTarget {
        to: FIRST,
        param_id: 1,
        min: 20.0,
        max: 20_000.0,
        stepped: false,
    };
    const WAVE: CellTarget = CellTarget {
        to: SECOND,
        param_id: 2,
        min: 0.0,
        max: 3.0,
        stepped: true,
    };

    /// What the cell sends at `normalized`: the slot, the parameter and its plain value.
    fn sent(cell: &MacroCell, normalized: f64) -> Option<(SlotId, u32, f64)> {
        cell.plain_at(normalized).map(
            |MacroValue {
                 to,
                 param_id,
                 value,
             }| (to.slot(), param_id, value),
        )
    }

    #[test]
    fn a_target_keeps_its_slots_lane_as_bits() {
        for target in [FIRST, SECOND] {
            assert_eq!(ParamTarget::from_bits(target.to_bits()), target);
        }
        assert_eq!(FIRST.slot(), SlotId::FIRST);
        assert_eq!(SECOND.slot(), SlotId(2));
    }

    #[test]
    fn a_macro_scales_its_value_into_the_targets_range() {
        let cell = MacroCell::new();
        assert_eq!(cell.plain(), None);
        assert_eq!(cell.normalized_at(1.0), None);

        cell.set_target(Some(CUTOFF));
        assert_eq!(sent(&cell, 0.0), Some((SlotId::FIRST, 1, 20.0)));
        assert_eq!(sent(&cell, 2.0), Some((SlotId::FIRST, 1, 20_000.0)));
        assert_eq!(cell.normalized_at(10_010.0), Some(0.5));
        assert_eq!(cell.plain_at(1.0).map(|sent| sent.to), Some(FIRST));

        cell.set_target(Some(WAVE));
        assert_eq!(sent(&cell, 0.4), Some((SlotId(2), 2, 1.0)));
        assert_eq!(cell.plain_at(1.0).map(|sent| sent.to), Some(SECOND));
        // As a hosted parameter's shape reads one.
        assert_eq!(sent(&cell, f64::NAN), Some((SlotId(2), 2, 0.0)));

        cell.set_target(None);
        assert_eq!(cell.plain(), None);
    }

    #[test]
    fn a_target_being_rewritten_is_not_read() {
        let cell = MacroCell::new();
        cell.set_target(Some(CUTOFF));
        // As in the middle of `set_target`.
        cell.version.fetch_add(1, Ordering::AcqRel);
        cell.to.store(WAVE.to.to_bits(), Ordering::Release);
        cell.param_id.store(WAVE.param_id, Ordering::Release);
        assert_eq!(cell.plain_at(1.0), None);
    }

    /// A parameter ID never comes with another mapping's range or slot, however a remap
    /// interleaves with the reads.
    #[test]
    fn a_remap_is_read_whole_or_not_at_all() {
        let cell = MacroCell::new();
        cell.set_target(Some(CUTOFF));
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for round in 0..200_000 {
                    cell.set_target(Some(if round % 2 == 0 { WAVE } else { CUTOFF }));
                }
                done.store(true, Ordering::Release);
            });
            while !done.load(Ordering::Acquire) {
                match sent(&cell, 1.0) {
                    None => {}
                    Some(sent) => assert!(
                        sent == (SlotId::FIRST, 1, 20_000.0) || sent == (SlotId(2), 2, 3.0),
                        "{sent:?} was sent"
                    ),
                }
            }
        });
    }
}
