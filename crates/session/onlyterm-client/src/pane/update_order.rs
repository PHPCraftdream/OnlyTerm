//! Puts the updates of a pane in the order they came in.
//!
//! An update of the screen may have to wait for something before it can be
//! applied (the images it refers to), and the next update may not: applied as
//! soon as each is ready, the older one would come after the newer and put its
//! title, lines, size and sequence number back. It cannot be dropped either:
//! it has changes of its own. So every update takes a place in line when it
//! arrives, and is applied when all the ones before it are done with theirs.
//! An update that is cancelled is done with its place as well, but does not
//! let the ones after it pass those that are still ahead.

use parking_lot::Mutex;
use std::collections::BTreeSet;
use std::future::poll_fn;
use std::sync::Arc;
use std::task::{Poll, Waker};

#[derive(Default)]
struct State {
    /// The place that the next update to arrive gets.
    next_ticket: u64,
    /// The place of the update that goes next: every place before it is done.
    head: u64,
    /// Places that are done while an earlier one is not.
    finished: BTreeSet<u64>,
    wakers: Vec<Waker>,
}

#[derive(Default)]
pub(crate) struct UpdateOrder {
    state: Arc<Mutex<State>>,
}

/// The place of one update in line. Dropping it, applied or not, is being done
/// with it.
pub(crate) struct Turn {
    state: Arc<Mutex<State>>,
    ticket: u64,
}

impl UpdateOrder {
    /// Takes the next place in line. This is to be called when the update
    /// arrives, before anything is awaited, so that the order of the calls is
    /// the order of arrival.
    pub(crate) fn enter(&self) -> Turn {
        let mut state = self.state.lock();
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        Turn {
            state: Arc::clone(&self.state),
            ticket,
        }
    }
}

impl Turn {
    /// Returns when the updates that came in before this one are done: applied
    /// or given up.
    pub(crate) async fn wait_for_turn(&mut self) {
        poll_fn(|cx| {
            let mut state = self.state.lock();
            if state.head == self.ticket {
                return Poll::Ready(());
            }
            if !state.wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
                state.wakers.push(cx.waker().clone());
            }
            Poll::Pending
        })
        .await
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let wakers = {
            let mut guard = self.state.lock();
            let state = &mut *guard;
            state.finished.insert(self.ticket);
            while state.finished.remove(&state.head) {
                state.head += 1;
            }
            std::mem::take(&mut state.wakers)
        };
        for waker in wakers {
            waker.wake();
        }
    }
}

#[cfg(test)]
mod tests;
