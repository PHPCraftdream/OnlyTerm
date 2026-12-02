//! The mouse events of a pane that wait to be sent to the server, one request
//! at a time.
//!
//! While a request is on its way, more events come in. Moves and wheel turns
//! are folded into the one before them, but clicks cannot be, so a server that
//! answers slowly (or not at all) used to make the queue grow without end. The
//! queue is bounded now, and what is dropped to keep it so leaves the buttons as
//! the events say: a press goes only with the release that undoes it, so no
//! button stays down at the other end.

use onlyterm_term::{MouseButton, MouseEvent, MouseEventKind};
use std::collections::VecDeque;

/// More than this are not kept, where they can be dropped.
pub(super) const MAX_QUEUED: usize = 256;

#[derive(Default)]
pub(super) struct MouseQueue {
    events: VecDeque<MouseEvent>,
}

fn is_wheel(button: &MouseButton) -> bool {
    matches!(
        button,
        MouseButton::WheelUp(_)
            | MouseButton::WheelDown(_)
            | MouseButton::WheelLeft(_)
            | MouseButton::WheelRight(_)
    )
}

impl MouseQueue {
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.events.len()
    }

    pub(super) fn pop_front(&mut self) -> Option<MouseEvent> {
        self.events.pop_front()
    }

    pub(super) fn append(&mut self, event: MouseEvent) {
        if let Some(last) = self.events.back_mut() {
            if last.modifiers == event.modifiers {
                if last.kind == MouseEventKind::Move
                    && event.kind == MouseEventKind::Move
                    && last.button == event.button
                {
                    // Collapse any interim moves and just buffer up
                    // the last of them
                    *last = event;
                    return;
                }

                // Similarly, for repeated wheel scrolls, add up the deltas
                // rather than swamping the queue
                match (&last.button, &event.button) {
                    (MouseButton::WheelUp(a), MouseButton::WheelUp(b)) => {
                        last.button = MouseButton::WheelUp(a.saturating_add(*b));
                        return;
                    }
                    (MouseButton::WheelDown(a), MouseButton::WheelDown(b)) => {
                        last.button = MouseButton::WheelDown(a.saturating_add(*b));
                        return;
                    }
                    (MouseButton::WheelLeft(a), MouseButton::WheelLeft(b)) => {
                        last.button = MouseButton::WheelLeft(a.saturating_add(*b));
                        return;
                    }
                    (MouseButton::WheelRight(a), MouseButton::WheelRight(b)) => {
                        last.button = MouseButton::WheelRight(a.saturating_add(*b));
                        return;
                    }
                    _ => {}
                }
            }
        }
        self.events.push_back(event);
        log::trace!("MouseEvent {}: queued", self.events.len());
        self.make_room();
    }

    /// Drops the oldest events that can go, until the queue is within its
    /// bound or nothing else can: a move or a wheel turn, then a press together
    /// with the next release of the same button. A release whose press was sent
    /// already, and a press that is not released yet, stay: dropping either
    /// leaves a button the wrong way round at the other end.
    fn make_room(&mut self) {
        while self.events.len() > MAX_QUEUED {
            if let Some(at) = self
                .events
                .iter()
                .position(|e| e.kind == MouseEventKind::Move || is_wheel(&e.button))
            {
                self.events.remove(at);
                continue;
            }
            let pair = self.events.iter().enumerate().find_map(|(at, press)| {
                if press.kind != MouseEventKind::Press {
                    return None;
                }
                self.events
                    .iter()
                    .enumerate()
                    .skip(at + 1)
                    .find(|(_, release)| {
                        release.kind == MouseEventKind::Release && release.button == press.button
                    })
                    .map(|(release_at, _)| (at, release_at))
            });
            match pair {
                Some((press_at, release_at)) => {
                    // The later one first, so that the earlier index holds.
                    self.events.remove(release_at);
                    self.events.remove(press_at);
                }
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyterm_term::KeyModifiers;

    fn event(kind: MouseEventKind, button: MouseButton, x: usize) -> MouseEvent {
        MouseEvent {
            kind,
            x,
            y: 0,
            x_pixel_offset: 0,
            y_pixel_offset: 0,
            button,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn press(button: MouseButton) -> MouseEvent {
        event(MouseEventKind::Press, button, 0)
    }

    fn release(button: MouseButton) -> MouseEvent {
        event(MouseEventKind::Release, button, 0)
    }

    /// Whether `button` is down after the events of the queue, from a start
    /// where it is up.
    fn is_down_after(queue: &MouseQueue, button: &MouseButton) -> bool {
        let mut down = false;
        for e in &queue.events {
            if e.button == *button {
                match e.kind {
                    MouseEventKind::Press => down = true,
                    MouseEventKind::Release => down = false,
                    MouseEventKind::Move => {}
                }
            }
        }
        down
    }

    #[test]
    fn interim_moves_are_one_move() {
        let mut queue = MouseQueue::default();
        for x in 0..1000 {
            queue.append(event(MouseEventKind::Move, MouseButton::None, x));
        }
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pop_front().unwrap().x, 999);
    }

    #[test]
    fn wheel_turns_add_up() {
        let mut queue = MouseQueue::default();
        for _ in 0..10 {
            queue.append(press(MouseButton::WheelUp(2)));
        }
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pop_front().unwrap().button, MouseButton::WheelUp(20));
    }

    #[test]
    fn a_huge_wheel_count_does_not_overflow() {
        let mut queue = MouseQueue::default();
        queue.append(press(MouseButton::WheelDown(usize::MAX)));
        queue.append(press(MouseButton::WheelDown(5)));
        assert_eq!(
            queue.pop_front().unwrap().button,
            MouseButton::WheelDown(usize::MAX)
        );
    }

    #[test]
    fn clicks_that_pile_up_are_bounded() {
        let mut queue = MouseQueue::default();
        for _ in 0..10_000 {
            queue.append(press(MouseButton::Left));
            queue.append(release(MouseButton::Left));
        }
        assert!(queue.len() <= MAX_QUEUED, "{}", queue.len());
        assert!(!is_down_after(&queue, &MouseButton::Left));
    }

    #[test]
    fn a_button_that_is_held_stays_held_however_much_is_dropped() {
        let mut queue = MouseQueue::default();
        queue.append(press(MouseButton::Left));
        for _ in 0..10_000 {
            queue.append(press(MouseButton::Right));
            queue.append(release(MouseButton::Right));
        }
        // The one press of the left button is still there, to be sent.
        assert!(is_down_after(&queue, &MouseButton::Left));
        assert!(!is_down_after(&queue, &MouseButton::Right));
        assert!(queue.len() <= MAX_QUEUED + 1);
    }

    #[test]
    fn the_release_of_a_press_that_was_sent_is_kept() {
        let mut queue = MouseQueue::default();
        // The press went out already; its release is what is left.
        queue.append(release(MouseButton::Left));
        for _ in 0..10_000 {
            queue.append(press(MouseButton::Middle));
            queue.append(release(MouseButton::Middle));
        }
        assert_eq!(queue.pop_front().unwrap().kind, MouseEventKind::Release);
        assert_eq!(
            queue
                .events
                .iter()
                .filter(|e| e.button == MouseButton::Left)
                .count(),
            0
        );
    }

    #[test]
    fn moves_and_wheel_turns_go_before_clicks() {
        let mut queue = MouseQueue::default();
        for n in 0..MAX_QUEUED {
            // Alternating, so that no two of them fold into one.
            queue.append(press(MouseButton::Left));
            queue.append(release(MouseButton::Left));
            if n % 2 == 0 {
                queue.append(event(MouseEventKind::Move, MouseButton::None, n));
            }
        }
        // Everything dropped so far was a move or a pair; now one more click.
        queue.append(press(MouseButton::Right));
        assert!(queue.events.iter().any(|e| e.button == MouseButton::Right));
    }

    #[test]
    fn a_queue_within_its_bound_loses_nothing() {
        let mut queue = MouseQueue::default();
        for _ in 0..(MAX_QUEUED / 2) {
            queue.append(press(MouseButton::Left));
            queue.append(release(MouseButton::Left));
        }
        assert_eq!(queue.len(), MAX_QUEUED);
    }
}
