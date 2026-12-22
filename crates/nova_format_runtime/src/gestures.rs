//! Which of the plugin's parameter gestures the host has heard begin.

/// The parameter gestures a plugin has open, as its host knows them.
///
/// A plugin's gesture events leave the audio thread through a queue to the host's own
/// thread, and that queue can be full. This keeps the two ends of every gesture paired
/// whatever fits: a begin that can't be sent is not opened, so the backend drops its end
/// too and the host never hears half a gesture; an end that can't be sent is owed and
/// offered again ([`retry_owed_ends`](Self::retry_owed_ends)) until it goes, so a gesture
/// the host heard begin always ends.
///
/// Each method takes the backend's own `send`, which answers whether the host's queue
/// took the edit. Nothing here allocates after [`with_capacity`](Self::with_capacity).
#[derive(Debug)]
pub struct OpenGestures {
    open: Vec<u32>,
    owed_ends: Vec<u32>,
}

impl OpenGestures {
    /// Room for `capacity` gestures the host has not heard end. `[non-realtime]`
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            open: Vec::with_capacity(capacity),
            // An owed end was an open gesture, and `begin` counts both against the room.
            owed_ends: Vec::with_capacity(capacity),
        }
    }

    /// Whether the plugin has a gesture open on `id`.
    pub fn is_open(&self, id: u32) -> bool {
        self.open.contains(&id)
    }

    /// The gestures the host heard begin and has not heard end.
    pub fn unfinished(&self) -> impl Iterator<Item = u32> + '_ {
        self.open.iter().chain(&self.owed_ends).copied()
    }

    /// Takes the unfinished gestures out, leaving none open or owed: the caller ends them
    /// in the host by a path that can't be full.
    pub fn take_unfinished(&mut self) -> impl Iterator<Item = u32> + '_ {
        self.open.drain(..).chain(self.owed_ends.drain(..))
    }

    /// The plugin begins a gesture on `id`. False, with the gesture not open, when there
    /// is no room to remember it or `send` could not pass the begin on; `send` is not
    /// asked without room.
    ///
    /// The host hears one begin per gesture it has open: a begin on an `id` whose end is
    /// still owed takes that end back instead of sending (the host never heard the
    /// gesture stop, so the owed end would otherwise land in the middle of this one), and
    /// a begin on an `id` already open changes nothing. `[realtime-safe]`
    pub fn begin(&mut self, id: u32, send: impl FnOnce() -> bool) -> bool {
        if self.is_open(id) {
            return true;
        }
        if let Some(at) = self.owed_ends.iter().position(|&owed| owed == id) {
            self.owed_ends.swap_remove(at);
            self.open.push(id);
            return true;
        }
        let room = self.open.len() + self.owed_ends.len() < self.open.capacity();
        let opened = room && send();
        if opened {
            self.open.push(id);
        }
        opened
    }

    /// The plugin ends its gesture on `id`. False, with `send` not asked, when none was
    /// open (its begin never reached the host); otherwise the gesture is over for the
    /// plugin, and an end `send` could not pass on is owed. `[realtime-safe]`
    pub fn end(&mut self, id: u32, send: impl FnOnce() -> bool) -> bool {
        let Some(at) = self.open.iter().position(|&open| open == id) else {
            return false;
        };
        self.open.swap_remove(at);
        if !send() {
            self.owed_ends.push(id);
        }
        true
    }

    /// Ends every gesture the plugin has open, each as [`end`](Self::end) does, and
    /// answers how many: for a point no gesture is carried past. `[realtime-safe]`
    pub fn end_all(&mut self, mut send: impl FnMut(u32) -> bool) -> usize {
        let ended = self.open.len();
        for id in self.open.drain(..) {
            if !send(id) {
                self.owed_ends.push(id);
            }
        }
        ended
    }

    /// Offers the host every end it is still owed; those `send` passes on are settled.
    /// For the start of each block. `[realtime-safe]`
    pub fn retry_owed_ends(&mut self, mut send: impl FnMut(u32) -> bool) {
        self.owed_ends.retain(|&id| !send(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_begin_that_is_not_sent_takes_its_end_with_it() {
        let mut gestures = OpenGestures::with_capacity(8);
        assert!(gestures.begin(1, || true));
        assert!(!gestures.begin(2, || false));
        assert!(!gestures.is_open(2));
        let mut end_sent = false;
        assert!(!gestures.end(2, || {
            end_sent = true;
            true
        }));
        assert!(!end_sent, "the host never heard this gesture begin");
        assert_eq!(gestures.unfinished().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn an_end_that_is_not_sent_is_owed_until_it_goes() {
        let mut gestures = OpenGestures::with_capacity(8);
        assert!(gestures.begin(7, || true));
        assert!(gestures.end(7, || false));
        assert!(!gestures.is_open(7), "the plugin's gesture is over");
        assert_eq!(gestures.unfinished().collect::<Vec<_>>(), [7]);

        gestures.retry_owed_ends(|_| false);
        assert_eq!(gestures.unfinished().collect::<Vec<_>>(), [7]);
        let mut sent = Vec::new();
        gestures.retry_owed_ends(|id| {
            sent.push(id);
            true
        });
        assert_eq!(sent, [7]);
        assert_eq!(gestures.unfinished().count(), 0);
    }

    #[test]
    fn a_begin_on_an_owed_end_carries_the_hosts_gesture_on() {
        let mut gestures = OpenGestures::with_capacity(8);
        let mut sent = Vec::new();
        assert!(gestures.begin(7, || {
            sent.push("begin");
            true
        }));
        assert!(gestures.end(7, || false));

        assert!(gestures.begin(7, || {
            sent.push("begin");
            true
        }));
        assert!(gestures.is_open(7));
        gestures.retry_owed_ends(|_| {
            sent.push("end");
            true
        });
        assert!(gestures.end(7, || {
            sent.push("end");
            true
        }));
        assert_eq!(sent, ["begin", "end"], "one gesture, as the host hears it");
        assert_eq!(gestures.unfinished().count(), 0);
    }

    #[test]
    fn a_begin_on_an_open_gesture_is_not_sent_again() {
        let mut gestures = OpenGestures::with_capacity(8);
        assert!(gestures.begin(3, || true));
        let mut asked = false;
        assert!(gestures.begin(3, || {
            asked = true;
            true
        }));
        assert!(!asked);
        assert_eq!(gestures.unfinished().collect::<Vec<_>>(), [3]);
        assert!(gestures.end(3, || true));
        assert!(!gestures.end(3, || true), "one end closes it");
    }

    #[test]
    fn open_and_owed_gestures_share_the_room() {
        let mut gestures = OpenGestures::with_capacity(2);
        assert!(gestures.begin(1, || true));
        assert!(gestures.end(1, || false));
        assert!(gestures.begin(2, || true));
        let mut asked = false;
        assert!(!gestures.begin(3, || {
            asked = true;
            true
        }));
        assert!(!asked, "a begin there is no room for is not sent");
        assert_eq!(gestures.unfinished().collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn ending_all_ends_each_open_gesture_and_owes_what_is_not_sent() {
        let mut gestures = OpenGestures::with_capacity(4);
        assert!(gestures.begin(1, || true));
        assert!(gestures.begin(2, || true));
        let mut sent = Vec::new();
        let ended = gestures.end_all(|id| {
            sent.push(id);
            id == 1
        });
        assert_eq!(ended, 2);
        assert_eq!(sent, [1, 2]);
        assert!(!gestures.is_open(1) && !gestures.is_open(2));
        assert_eq!(gestures.unfinished().collect::<Vec<_>>(), [2], "owed");
    }

    #[test]
    fn taking_the_unfinished_gestures_leaves_none() {
        let mut gestures = OpenGestures::with_capacity(4);
        assert!(gestures.begin(1, || true));
        assert!(gestures.begin(2, || true));
        assert!(gestures.end(2, || false));
        assert_eq!(gestures.take_unfinished().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(gestures.unfinished().count(), 0);
        assert!(!gestures.is_open(1));
    }
}
