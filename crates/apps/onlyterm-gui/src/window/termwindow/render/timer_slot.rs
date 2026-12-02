//! The one timer that a window keeps pending for a repaint.
//!
//! A timer is started for a moment, and when it fires it asks the window to
//! repaint. The slot says whether a timer is to be started, and whether a timer
//! that fires is the one that is waited for: one that a sooner timer has
//! replaced is stale, and must neither repaint nor clear the slot of the timer
//! that came after it.

use std::time::Instant;

#[derive(Default)]
pub(crate) struct TimerSlot {
    pending: Option<Instant>,
}

impl TimerSlot {
    /// Asks for a timer that fires at `due`. True if the caller is to start
    /// one: none is pending, or the one that is pending is due later. A pending
    /// timer that is due at or before `due` is kept, and nothing is started.
    pub(crate) fn request(&mut self, due: Instant) -> bool {
        match self.pending {
            Some(pending) if pending <= due => false,
            _ => {
                self.pending = Some(due);
                true
            }
        }
    }

    /// The timer that was started for `due` has fired. True if it is the one
    /// that the slot waits for: the slot is empty again then.
    pub(crate) fn fired(&mut self, due: Instant) -> bool {
        if self.pending == Some(due) {
            self.pending = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    #[test]
    fn the_first_request_starts_a_timer_and_it_is_the_one_that_is_waited_for() {
        let base = Instant::now();
        let mut slot = TimerSlot::default();
        assert!(slot.request(at(base, 10)));
        assert!(slot.fired(at(base, 10)));
        // It is used up.
        assert!(!slot.fired(at(base, 10)));
    }

    #[test]
    fn a_request_for_a_later_time_starts_nothing_and_loses_nothing() {
        let base = Instant::now();
        let mut slot = TimerSlot::default();
        assert!(slot.request(at(base, 10)));

        // Every frame asks again, and later.
        assert!(!slot.request(at(base, 10)));
        assert!(!slot.request(at(base, 20)));

        // The pending timer is still the one that is waited for; it was not
        // forgotten by the asking (so no duplicate is started afterwards).
        assert!(slot.fired(at(base, 10)));
    }

    #[test]
    fn a_sooner_request_replaces_the_pending_one_and_the_old_timer_is_stale() {
        let base = Instant::now();
        let mut slot = TimerSlot::default();
        assert!(slot.request(at(base, 50)));
        assert!(slot.request(at(base, 10)));

        assert!(slot.fired(at(base, 10)));
        // The timer for 50 fires later, finds nothing to do.
        assert!(!slot.fired(at(base, 50)));
    }

    #[test]
    fn a_stale_timer_does_not_clear_the_one_that_came_after_it() {
        let base = Instant::now();
        let mut slot = TimerSlot::default();
        assert!(slot.request(at(base, 50)));
        assert!(slot.request(at(base, 10)));
        assert!(slot.fired(at(base, 10)));
        // A new request is made while the stale timer for 50 is still pending.
        assert!(slot.request(at(base, 70)));

        // The stale timer fires: it is not the one waited for, and the slot
        // still holds the timer for 70.
        assert!(!slot.fired(at(base, 50)));
        assert!(!slot.request(at(base, 80)));
        assert!(slot.fired(at(base, 70)));
    }
}
