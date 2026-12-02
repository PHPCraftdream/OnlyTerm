use onlyterm_config::EasingFunction;
use std::time::{Duration, Instant};

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ColorEase {
    in_duration: f32,
    in_function: EasingFunction,
    out_duration: f32,
    out_function: EasingFunction,
    start: Option<Instant>,
    last_render: Instant,
}

impl ColorEase {
    pub fn new(
        in_duration_ms: u64,
        in_function: EasingFunction,
        out_duration_ms: u64,
        out_function: EasingFunction,
        start: Option<Instant>,
    ) -> Self {
        Self {
            in_duration: Duration::from_millis(in_duration_ms).as_secs_f32(),
            in_function,
            out_duration: Duration::from_millis(out_duration_ms).as_secs_f32(),
            out_function,
            start,
            last_render: Instant::now(),
        }
    }

    pub fn update_start(&mut self, start: Instant) {
        let start = match self.start.take() {
            Some(prior) if prior >= start => prior,
            _ => start,
        };
        self.start.replace(start);
    }

    pub fn intensity(&mut self, is_one_shot: bool) -> Option<(f32, Instant)> {
        if is_one_shot {
            self.intensity_one_shot()
        } else {
            Some(self.intensity_continuous())
        }
    }

    pub fn intensity_continuous(&mut self) -> (f32, Instant) {
        match self.intensity_one_shot() {
            Some(intensity) => intensity,
            None => {
                // Start a new cycle
                self.start.replace(Instant::now());
                self.intensity_one_shot().expect("just started")
            }
        }
    }

    pub fn intensity_one_shot(&mut self) -> Option<(f32, Instant)> {
        let start = self.start?;
        let elapsed = start.elapsed().as_secs_f32();

        let intensity = if elapsed < self.in_duration {
            Some(
                self.in_function
                    .evaluate_at_position(elapsed / self.in_duration),
            )
        } else {
            let completion = (elapsed - self.in_duration) / self.out_duration;
            if completion >= 1.0 {
                None
            } else {
                Some(1.0 - self.out_function.evaluate_at_position(completion))
            }
        };

        match intensity {
            Some(i) => {
                let now = Instant::now();
                let fps = if self.in_function == EasingFunction::Constant
                    && self.out_function == EasingFunction::Constant
                {
                    1
                } else {
                    // 0 would divide by zero below.
                    (onlyterm_config::configuration().animation_fps as u64).max(1)
                };
                let next = match fps {
                    1 if elapsed < self.in_duration => {
                        start + Duration::from_secs_f32(self.in_duration)
                    }
                    1 => start + Duration::from_secs_f32(self.in_duration + self.out_duration),
                    _ => {
                        let frame_interval = frame_interval_ms(fps);
                        let elapsed = (elapsed * 1000.).ceil() as u64;
                        let remain = elapsed % frame_interval;
                        if remain != 0
                            && self.last_render.elapsed() >= Duration::from_millis(frame_interval)
                        {
                            now + Duration::from_millis(remain)
                        } else {
                            now + Duration::from_millis(frame_interval)
                        }
                    }
                };
                self.last_render = now;
                Some((i, next))
            }
            None => {
                self.start.take();
                None
            }
        }
    }
}

/// The time between two frames of an animation drawn at `fps` frames a second:
/// never 0 ms, and a frame rate of 0 is taken as 1 rather than divided by.
fn frame_interval_ms(fps: u64) -> u64 {
    (1000 / fps.max(1)).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_rate_of_zero_is_not_divided_by() {
        assert_eq!(frame_interval_ms(0), 1000);
    }

    #[test]
    fn the_interval_is_a_second_over_the_rate_and_never_zero() {
        assert_eq!(frame_interval_ms(1), 1000);
        assert_eq!(frame_interval_ms(10), 100);
        assert_eq!(frame_interval_ms(60), 16);
        assert_eq!(frame_interval_ms(1000), 1);
        // Faster than a millisecond a frame cannot be drawn: it is 1 ms, not 0
        // (a remainder by 0 would panic).
        assert_eq!(frame_interval_ms(5000), 1);
        assert_eq!(frame_interval_ms(u64::MAX), 1);
    }
}
