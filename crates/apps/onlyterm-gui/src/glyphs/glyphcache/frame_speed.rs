//! The speed of an animation, applied to the length of each of its frames.

use std::time::Duration;

/// The time a frame of `duration` is shown for when the animation plays
/// `speed` times as fast as its file says. The speed is positive and finite
/// (`ImageData::set_speed` refuses anything else); a result that cannot be
/// held is the duration as it is, never a panic.
pub(super) fn scale_frame_duration(duration: Duration, speed: f32) -> Duration {
    if speed == 1.0 {
        return duration;
    }
    // In f64: f32 has too few digits for a duration in seconds, and 100 ms
    // at twice the speed came out as 50.000001 ms.
    Duration::try_from_secs_f64(duration.as_secs_f64() / f64::from(speed)).unwrap_or(duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twice_the_speed_halves_the_frame() {
        assert_eq!(
            scale_frame_duration(Duration::from_millis(100), 2.0),
            Duration::from_millis(50)
        );
    }

    #[test]
    fn half_the_speed_doubles_the_frame() {
        assert_eq!(
            scale_frame_duration(Duration::from_millis(100), 0.5),
            Duration::from_millis(200)
        );
    }

    #[test]
    fn the_speed_of_the_file_changes_nothing() {
        let d = Duration::from_micros(33_333);
        assert_eq!(scale_frame_duration(d, 1.0), d);
        assert_eq!(scale_frame_duration(Duration::ZERO, 3.0), Duration::ZERO);
    }

    #[test]
    fn a_result_that_cannot_be_held_is_not_a_panic() {
        let long = Duration::from_secs(u64::MAX / 4);
        assert_eq!(scale_frame_duration(long, f32::MIN_POSITIVE), long);
        // And a speed that would be refused when it is set is not a panic
        // here either.
        let d = Duration::from_millis(40);
        assert_eq!(scale_frame_duration(d, 0.0), d);
        assert_eq!(scale_frame_duration(d, f32::NAN), d);
        assert_eq!(scale_frame_duration(d, -2.0), d);
    }
}
