use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

/// InputSerial is used to sequence input requests with output events.
///
/// It only grows: one number for each input of this process. The wall clock
/// gives two inputs of one millisecond the same number, and goes backwards when
/// it is set, which mixed up the answers to inputs; the time that an answer
/// took is measured on a monotonic clock where the input is sent.
#[derive(Deserialize, Serialize, PartialEq, Eq, Debug, Clone, Copy, PartialOrd, Ord)]
pub struct InputSerial(u64);

static NEXT: AtomicU64 = AtomicU64::new(1);

impl InputSerial {
    pub const fn empty() -> Self {
        Self(0)
    }

    /// The serial of the next input: greater than every one given before in
    /// this process, and never `empty()`.
    pub fn next() -> Self {
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serials_grow_and_are_never_empty() {
        let first = InputSerial::next();
        let second = InputSerial::next();
        assert!(first > InputSerial::empty());
        assert!(second > first);
    }

    #[test]
    fn serials_are_unique_across_threads() {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| (0..1000).map(|_| InputSerial::next()).collect::<Vec<_>>())
            })
            .collect();
        let mut all: Vec<_> = threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count);
    }

    #[test]
    fn a_serial_goes_over_the_wire_as_its_number() {
        let serial = InputSerial(42);
        let (bytes, compressed) = crate::framing::serialize(&serial).unwrap();
        let back: InputSerial = crate::framing::deserialize(bytes.as_slice(), compressed).unwrap();
        assert_eq!(back, serial);
    }
}
