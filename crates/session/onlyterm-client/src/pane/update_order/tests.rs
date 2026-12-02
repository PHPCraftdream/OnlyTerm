use super::*;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An update that is applied once its turn has come, after `ready_after`
/// (what it has to wait for before it can be applied).
fn update(
    mut turn: Turn,
    name: &'static str,
    ready_after: Duration,
    applied: &Arc<StdMutex<Vec<&'static str>>>,
) -> std::thread::JoinHandle<()> {
    let applied = Arc::clone(applied);
    std::thread::spawn(move || {
        std::thread::sleep(ready_after);
        smol::block_on(turn.wait_for_turn());
        applied.lock().unwrap().push(name);
    })
}

#[test]
fn a_newer_update_that_is_ready_first_waits_for_the_older_one() {
    let order = UpdateOrder::default();
    let applied = Arc::new(StdMutex::new(Vec::new()));
    let first = order.enter();
    let second = order.enter();
    let third = order.enter();

    // The older updates take longer to become ready than the newer ones.
    let handles = [
        update(third, "third", Duration::ZERO, &applied),
        update(second, "second", Duration::from_millis(50), &applied),
        update(first, "first", Duration::from_millis(150), &applied),
    ];
    for handle in handles {
        handle.join().unwrap();
    }

    assert_eq!(*applied.lock().unwrap(), ["first", "second", "third"]);
}

#[test]
fn the_first_update_does_not_wait() {
    let order = UpdateOrder::default();
    let mut first = order.enter();

    smol::block_on(first.wait_for_turn());
}

#[test]
fn an_update_given_up_does_not_hold_up_the_ones_after_it() {
    let order = UpdateOrder::default();
    let applied = Arc::new(StdMutex::new(Vec::new()));
    let first = order.enter();
    let second = order.enter();
    let third = order.enter();

    let waiting = update(third, "third", Duration::ZERO, &applied);
    // The second is cancelled before it was ever applied.
    drop(second);
    std::thread::sleep(Duration::from_millis(50));
    assert!(applied.lock().unwrap().is_empty(), "went before the first");

    drop(first);
    waiting.join().unwrap();
    assert_eq!(*applied.lock().unwrap(), ["third"]);
}

#[test]
fn updates_apply_one_after_the_other_when_they_come_in_a_row() {
    let order = UpdateOrder::default();
    let applied = Arc::new(StdMutex::new(Vec::new()));

    let handles: Vec<_> = ["a", "b", "c", "d", "e"]
        .into_iter()
        .map(|name| update(order.enter(), name, Duration::ZERO, &applied))
        .collect();
    wait_until("all five", || applied.lock().unwrap().len() == 5);
    for handle in handles {
        handle.join().unwrap();
    }

    assert_eq!(*applied.lock().unwrap(), ["a", "b", "c", "d", "e"]);
}
