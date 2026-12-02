//! Puts the updates of a pane in the order they came in.
//!
//! An update of the screen may have to wait for something before it can be
//! applied (the images it refers to), and the next update may not: applied as
//! soon as each is ready, the older one would come after the newer and put its
//! title, lines, size and sequence number back. It cannot be dropped either:
//! it has changes of its own. So every update takes its place in line when it
//! arrives, and is applied when the ones before it have been.

use parking_lot::Mutex;
use smol::channel::{bounded, Receiver, Sender};

#[derive(Default)]
pub(crate) struct UpdateOrder {
    /// The signal of the update that came in last.
    tail: Mutex<Option<Receiver<()>>>,
}

/// The place of one update in line. Dropping it, applied or not, lets the next
/// update go on: an update that is cancelled does not hold up the others.
pub(crate) struct Turn {
    previous: Option<Receiver<()>>,
    _done: Sender<()>,
}

impl UpdateOrder {
    /// Takes the next place in line. This is to be called when the update
    /// arrives, before anything is awaited, so that the order of the calls is
    /// the order of arrival.
    pub(crate) fn enter(&self) -> Turn {
        let (done, tail) = bounded(1);
        let previous = self.tail.lock().replace(tail);
        Turn {
            previous,
            _done: done,
        }
    }
}

impl Turn {
    /// Returns when the updates that came in before this one are applied (or
    /// were given up).
    pub(crate) async fn wait_for_turn(&mut self) {
        if let Some(previous) = self.previous.take() {
            // Nothing is ever sent: the channel closes when the update ahead
            // is done with its turn.
            let _ = previous.recv().await;
        }
    }
}

#[cfg(test)]
mod tests;
