//! When each input was sent, to time the answer to it on a monotonic clock.

use onlyterm_codec::InputSerial;
use std::collections::VecDeque;
use std::time::Instant;

/// How many inputs are remembered while they wait for an answer. A server that
/// answers what it sees never gets here.
const MAX_UNANSWERED: usize = 256;

#[derive(Default)]
pub(super) struct SentInputs {
    sent: VecDeque<(InputSerial, Instant)>,
}

impl SentInputs {
    pub(super) fn sent(&mut self, serial: InputSerial, at: Instant) {
        if self.sent.len() == MAX_UNANSWERED {
            self.sent.pop_front();
        }
        self.sent.push_back((serial, at));
    }

    /// The time in milliseconds between the sending of the input that
    /// `serial` answers and `now`. That input, and every one sent before it,
    /// is forgotten. `None` for a serial that is not remembered.
    pub(super) fn answered(&mut self, serial: InputSerial, now: Instant) -> Option<u64> {
        while self.sent.front().is_some_and(|(sent, _)| *sent < serial) {
            self.sent.pop_front();
        }
        match self.sent.front() {
            Some((sent, at)) if *sent == serial => {
                let millis = now.saturating_duration_since(*at).as_millis();
                self.sent.pop_front();
                Some(u64::try_from(millis).unwrap_or(u64::MAX))
            }
            _ => None,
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
    fn the_answer_is_timed_from_the_input_it_answers() {
        let base = Instant::now();
        let (a, b) = (InputSerial::next(), InputSerial::next());
        let mut inputs = SentInputs::default();
        inputs.sent(a, at(base, 0));
        inputs.sent(b, at(base, 5));

        // Two inputs one millisecond apart have two serials; the answer to the
        // second is timed from the second.
        assert_eq!(inputs.answered(b, at(base, 30)), Some(25));
    }

    #[test]
    fn an_answer_to_a_later_input_forgets_the_earlier_ones() {
        let base = Instant::now();
        let (a, b) = (InputSerial::next(), InputSerial::next());
        let mut inputs = SentInputs::default();
        inputs.sent(a, at(base, 0));
        inputs.sent(b, at(base, 5));

        assert_eq!(inputs.answered(b, at(base, 30)), Some(25));
        assert_eq!(inputs.answered(a, at(base, 40)), None);
    }

    #[test]
    fn an_answer_is_used_once() {
        let base = Instant::now();
        let a = InputSerial::next();
        let mut inputs = SentInputs::default();
        inputs.sent(a, at(base, 0));

        assert_eq!(inputs.answered(a, at(base, 10)), Some(10));
        assert_eq!(inputs.answered(a, at(base, 20)), None);
    }

    #[test]
    fn a_serial_that_was_never_sent_is_not_timed() {
        let base = Instant::now();
        let mut inputs = SentInputs::default();
        assert_eq!(inputs.answered(InputSerial::next(), at(base, 10)), None);
        assert_eq!(inputs.answered(InputSerial::empty(), at(base, 10)), None);
    }

    #[test]
    fn a_clock_that_looks_backwards_gives_zero_not_a_panic() {
        let base = Instant::now();
        let a = InputSerial::next();
        let mut inputs = SentInputs::default();
        inputs.sent(a, at(base, 100));
        assert_eq!(inputs.answered(a, base), Some(0));
    }

    #[test]
    fn what_waits_for_an_answer_is_bounded() {
        let base = Instant::now();
        let mut inputs = SentInputs::default();
        let serials: Vec<_> = (0..MAX_UNANSWERED + 10)
            .map(|_| InputSerial::next())
            .collect();
        for serial in &serials {
            inputs.sent(*serial, base);
        }
        assert_eq!(inputs.sent.len(), MAX_UNANSWERED);
        // The oldest ones are gone; the newest is still timed.
        assert_eq!(inputs.answered(serials[0], at(base, 1)), None);
        assert_eq!(
            inputs.answered(*serials.last().unwrap(), at(base, 7)),
            Some(7)
        );
    }
}
