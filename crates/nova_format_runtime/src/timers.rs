//! IDs for the timers a plugin registers with its host's run loop.

/// The first ID a plugin's timer gets.
const FIRST_TIMER_ID: u32 = 1000;

/// The lowest timer ID that none of `taken` has: one more than the timers there are is
/// always free.
pub fn free_timer_id(taken: impl Iterator<Item = u32> + Clone) -> u32 {
    let mut id = FIRST_TIMER_ID;
    while taken.clone().any(|other| other == id) {
        id += 1;
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lowest_free_id_is_handed_out() {
        assert_eq!(free_timer_id([].into_iter()), 1000);
        assert_eq!(free_timer_id([1000, 1001].into_iter()), 1002);
        assert_eq!(free_timer_id([1000, 1002].into_iter()), 1001);
        assert_eq!(free_timer_id([1001].into_iter()), 1000);
    }
}
