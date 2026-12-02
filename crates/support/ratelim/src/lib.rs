use governor::clock::{Clock, DefaultClock};
use governor::middleware::NoOpMiddleware;
use governor::{Quota, RateLimiter as Limiter};
use onlyterm_config::{configuration, ConfigHandle};
use std::num::NonZeroU32;

type DirectLimiter<C = DefaultClock> = Limiter<
    governor::state::direct::NotKeyed,
    governor::state::InMemoryState,
    C,
    NoOpMiddleware<<C as Clock>::Instant>,
>;

pub struct RateLimiter {
    /// `None` for a limit of zero: no limit.
    lim: Option<DirectLimiter>,
    get_limit_value: Box<dyn Fn(&ConfigHandle) -> u32 + 'static + Send>,
    generation: usize,
    capacity_per_second: u32,
}

fn limiter(capacity_per_second: u32) -> Option<DirectLimiter> {
    limiter_with_clock(capacity_per_second, &DefaultClock::default())
}

fn limiter_with_clock<C: Clock>(capacity_per_second: u32, clock: &C) -> Option<DirectLimiter<C>> {
    NonZeroU32::new(capacity_per_second)
        .map(|rate| Limiter::direct_with_clock(Quota::per_second(rate), clock))
}

fn admit<C: Clock>(lim: Option<&DirectLimiter<C>>, amount: u32) -> bool {
    match (lim, NonZeroU32::new(amount)) {
        // Asking for nothing is always allowed.
        (_, None) => true,
        // The caller refuses work it is not admitted for (mux line fetches
        // mark lines stale), so zero means no limit rather than nothing.
        (None, Some(_)) => true,
        // governor 0.5: Err covers both "not now" and "never fits".
        (Some(lim), Some(amount)) => lim.check_n(amount).is_ok(),
    }
}

impl RateLimiter {
    /// Construct a new rate limiter.
    /// `get_limit_value` is a function that will extract a limit
    /// from a config handle; the limit will be automatically adjusted
    /// as the config changes. A limit of zero means no limit.
    /// This will effectively reset the counter if the limit value in
    /// the new generation of config is different to the prior value.
    pub fn new<F: Fn(&ConfigHandle) -> u32 + 'static + Send>(get_limit_value: F) -> Self {
        let config = configuration();
        let generation = config.generation();
        let get_limit_value = Box::new(get_limit_value);
        let capacity_per_second = get_limit_value(&config);
        Self {
            lim: limiter(capacity_per_second),
            get_limit_value,
            generation,
            capacity_per_second,
        }
    }

    fn check_config_reload(&mut self) {
        let config = configuration();
        let generation = config.generation();
        if generation != self.generation {
            let value = (self.get_limit_value)(&config);
            if value != self.capacity_per_second {
                self.lim = limiter(value);
                self.capacity_per_second = value;
            }
            self.generation = generation;
        }
    }

    #[allow(dead_code)]
    pub fn non_blocking_admittance_check(&mut self, amount: u32) -> bool {
        self.check_config_reload();
        admit(self.lim.as_ref(), amount)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use governor::clock::FakeRelativeClock;
    use std::time::Duration;

    #[test]
    fn a_quota_of_one_admits_one_and_refuses_the_next() {
        let clock = FakeRelativeClock::default();
        let lim = limiter_with_clock(1, &clock);
        assert!(admit(lim.as_ref(), 1));
        assert!(!admit(lim.as_ref(), 1));
    }

    #[test]
    fn the_quota_is_available_again_after_a_second() {
        let clock = FakeRelativeClock::default();
        let lim = limiter_with_clock(1, &clock);
        assert!(admit(lim.as_ref(), 1));
        clock.advance(Duration::from_millis(600));
        assert!(!admit(lim.as_ref(), 1));
        clock.advance(Duration::from_millis(600));
        assert!(admit(lim.as_ref(), 1));
        assert!(!admit(lim.as_ref(), 1));
    }

    #[test]
    fn a_quota_of_two_admits_two_in_a_row() {
        let clock = FakeRelativeClock::default();
        let lim = limiter_with_clock(2, &clock);
        assert!(admit(lim.as_ref(), 1));
        assert!(admit(lim.as_ref(), 1));
        assert!(!admit(lim.as_ref(), 1));
    }

    #[test]
    fn a_batch_larger_than_the_quota_is_never_admitted() {
        let clock = FakeRelativeClock::default();
        let lim = limiter_with_clock(2, &clock);
        assert!(!admit(lim.as_ref(), 3));
        clock.advance(Duration::from_secs(3600));
        assert!(!admit(lim.as_ref(), 3));
    }

    #[test]
    fn a_zero_limit_means_no_limit_instead_of_panicking() {
        let lim = limiter_with_clock(0, &FakeRelativeClock::default());
        assert!(lim.is_none());
        for _ in 0..1000 {
            assert!(admit(lim.as_ref(), 1));
        }
    }

    #[test]
    fn constructing_with_a_zero_limit_does_not_panic() {
        let mut limiter = RateLimiter::new(|_| 0);
        for _ in 0..1000 {
            assert!(limiter.non_blocking_admittance_check(1));
        }
    }

    #[test]
    fn asking_for_nothing_is_allowed() {
        let clock = FakeRelativeClock::default();
        assert!(admit(limiter_with_clock(0, &clock).as_ref(), 0));
        assert!(admit(limiter_with_clock(1, &clock).as_ref(), 0));
    }
}
