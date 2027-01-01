//! MIDI learn for a macro bank: MIDI controllers (CCs) bound to macros, set by "learning"
//! (the next controller that moves is bound to the macro being learnt) and kept with the
//! host's state.
//!
//! The table is read and, while learning, written on the audio thread, lock-free: one
//! atomic per channel and controller. The main thread arms learning and hears what was
//! learnt.

use std::sync::atomic::{AtomicI32, AtomicU16, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

const CHANNELS: usize = 16;
const CONTROLLERS: usize = 128;
/// No macro is being learnt.
const NOT_LEARNING: i32 = -1;

/// One controller bound to one macro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiBinding {
    /// MIDI channel, 0..15.
    pub channel: u8,
    /// Controller number, 0..127.
    pub controller: u8,
    /// The macro's index in the bank.
    pub index: usize,
}

/// What [`MidiLearn::control_change`] made of a controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MacroMove {
    /// The macro's index.
    pub index: usize,
    /// Its new value, 0..1.
    pub value: f64,
}

/// The bindings, and the macro being learnt (see the module).
#[derive(Debug)]
pub struct MidiLearn {
    /// By channel and controller: the bound macro's index plus one, 0 for none.
    table: Box<[AtomicU16]>,
    /// The macro being learnt, or [`NOT_LEARNING`].
    learning: AtomicI32,
    /// What was learnt last: channel, controller and macro, packed, with a count so each
    /// learn is told once (0: nothing yet).
    learnt: AtomicU64,
    macros: usize,
}

impl MidiLearn {
    /// No bindings, for a bank of `macros` macros.
    pub fn new(macros: usize) -> Self {
        Self {
            table: (0..CHANNELS * CONTROLLERS)
                .map(|_| AtomicU16::new(0))
                .collect(),
            learning: AtomicI32::new(NOT_LEARNING),
            learnt: AtomicU64::new(0),
            macros: macros.min(u16::MAX as usize - 1),
        }
    }

    /// `[main-thread]` The next controller that moves is bound to macro `index` (replacing
    /// what it was bound to). Nothing for an index outside the bank.
    pub fn learn(&self, index: usize) {
        if index < self.macros {
            self.learning.store(index as i32, Ordering::Release);
        }
    }

    /// `[main-thread]` Stops learning.
    pub fn cancel(&self) {
        self.learning.store(NOT_LEARNING, Ordering::Release);
    }

    /// The macro being learnt.
    pub fn learning(&self) -> Option<usize> {
        usize::try_from(self.learning.load(Ordering::Acquire)).ok()
    }

    /// `[audio-thread]` A controller moved: while learning it is bound to the macro being
    /// learnt first; a bound controller moves its macro. Lock-free.
    pub fn control_change(&self, channel: u8, controller: u8, value: u8) -> Option<MacroMove> {
        let cell = self.table.get(slot(channel, controller)?)?;
        let learning = self.learning.swap(NOT_LEARNING, Ordering::AcqRel);
        if let Ok(index) = usize::try_from(learning) {
            self.unbind(index);
            cell.store(index as u16 + 1, Ordering::Release);
            let count = (self.learnt.load(Ordering::Relaxed) >> 48) + 1;
            self.learnt.store(
                count << 48 | u64::from(channel) << 40 | u64::from(controller) << 32 | index as u64,
                Ordering::Release,
            );
        }
        let bound = cell.load(Ordering::Acquire);
        (bound > 0).then(|| MacroMove {
            index: usize::from(bound - 1),
            value: f64::from(value.min(127)) / 127.0,
        })
    }

    /// `[main-thread]` What was learnt since `seen` (the count it returned last, 0 at
    /// first): the new count and the binding.
    pub fn learnt_since(&self, seen: u64) -> Option<(u64, MidiBinding)> {
        let packed = self.learnt.load(Ordering::Acquire);
        let count = packed >> 48;
        let binding = MidiBinding {
            channel: (packed >> 40) as u8,
            controller: (packed >> 32) as u8,
            index: (packed & 0xffff_ffff) as usize,
        };
        (count != seen && count > 0).then_some((count, binding))
    }

    /// `[main-thread]` Forgets the controllers bound to macro `index`.
    pub fn unbind(&self, index: usize) {
        for cell in self.table.iter() {
            let _ = cell.compare_exchange(index as u16 + 1, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }

    /// Every binding, for the host's state.
    pub fn bindings(&self) -> Vec<MidiBinding> {
        self.table
            .iter()
            .enumerate()
            .filter_map(|(at, cell)| {
                let bound = cell.load(Ordering::Acquire);
                (bound > 0).then(|| MidiBinding {
                    channel: (at / CONTROLLERS) as u8,
                    controller: (at % CONTROLLERS) as u8,
                    index: usize::from(bound - 1),
                })
            })
            .collect()
    }

    /// `[main-thread]` Replaces the bindings with `bindings`; ones outside the channels,
    /// the controllers or the bank are skipped.
    pub fn restore(&self, bindings: &[MidiBinding]) {
        for cell in self.table.iter() {
            cell.store(0, Ordering::Release);
        }
        for binding in bindings {
            if binding.index < self.macros
                && let Some(cell) =
                    slot(binding.channel, binding.controller).and_then(|at| self.table.get(at))
            {
                cell.store(binding.index as u16 + 1, Ordering::Release);
            }
        }
    }
}

fn slot(channel: u8, controller: u8) -> Option<usize> {
    let (channel, controller) = (usize::from(channel), usize::from(controller));
    (channel < CHANNELS && controller < CONTROLLERS).then_some(channel * CONTROLLERS + controller)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_controller_that_moves_is_learnt_and_then_drives_its_macro() {
        let learn = MidiLearn::new(8);
        assert_eq!(learn.control_change(0, 74, 64), None, "nothing bound");
        learn.learn(3);
        assert_eq!(learn.learning(), Some(3));
        let moved = learn.control_change(2, 74, 127).unwrap();
        assert_eq!((moved.index, moved.value), (3, 1.0));
        assert_eq!(learn.learning(), None, "learnt once");
        let (count, binding) = learn.learnt_since(0).unwrap();
        assert_eq!(
            binding,
            MidiBinding {
                channel: 2,
                controller: 74,
                index: 3
            }
        );
        assert_eq!(learn.learnt_since(count), None, "told once");
        assert_eq!(learn.control_change(2, 74, 0).unwrap().value, 0.0);
        assert_eq!(learn.control_change(1, 74, 0), None, "another channel");
    }

    #[test]
    fn learning_a_macro_again_moves_it_to_the_new_controller() {
        let learn = MidiLearn::new(8);
        learn.learn(1);
        learn.control_change(0, 1, 10);
        learn.learn(1);
        learn.control_change(0, 7, 10);
        assert_eq!(
            learn.bindings(),
            [MidiBinding {
                channel: 0,
                controller: 7,
                index: 1
            }]
        );
        learn.unbind(1);
        assert!(learn.bindings().is_empty());
    }

    #[test]
    fn bindings_restore_within_the_bank() {
        let learn = MidiLearn::new(4);
        learn.restore(&[
            MidiBinding {
                channel: 0,
                controller: 10,
                index: 2,
            },
            MidiBinding {
                channel: 16,
                controller: 10,
                index: 1,
            },
            MidiBinding {
                channel: 0,
                controller: 11,
                index: 9,
            },
        ]);
        assert_eq!(learn.bindings().len(), 1);
        learn.learn(9);
        assert_eq!(learn.learning(), None, "outside the bank");
    }
}
