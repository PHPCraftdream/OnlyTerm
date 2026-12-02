use super::*;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

/// A queue with a server behind it that does not get anywhere while the test
/// holds `gate`.
struct Rig {
    queue: InputQueue,
    task: std::thread::JoinHandle<()>,
    sent: Arc<StdMutex<Vec<Vec<u8>>>>,
    gate: Arc<StdMutex<()>>,
    fail_next: Arc<AtomicBool>,
}

fn rig(limit: usize) -> Rig {
    let sent = Arc::new(StdMutex::new(Vec::new()));
    let gate = Arc::new(StdMutex::new(()));
    let fail_next = Arc::new(AtomicBool::new(false));
    let send = {
        let sent = Arc::clone(&sent);
        let gate = Arc::clone(&gate);
        let fail_next = Arc::clone(&fail_next);
        move |data: Vec<u8>| {
            let sent = Arc::clone(&sent);
            let gate = Arc::clone(&gate);
            let fail_next = Arc::clone(&fail_next);
            async move {
                let _gate = gate.lock().unwrap();
                sent.lock().unwrap().push(data);
                if fail_next.swap(false, Ordering::SeqCst) {
                    anyhow::bail!("the server refused the input");
                }
                Ok(())
            }
        }
    };
    let (queue, drain) = InputQueue::with_limit(limit, send);
    let task = std::thread::spawn(move || smol::block_on(drain));
    Rig {
        queue,
        task,
        sent,
        gate,
        fail_next,
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_write_does_not_wait_for_the_server() {
    let rig = rig(MAX_QUEUED_BYTES);
    let held = rig.gate.lock().unwrap();

    // The server is stuck. The writes are made from a thread, so that a write
    // that waited for the server fails the test instead of hanging it.
    let queue = Arc::new(rig.queue);
    let writer = {
        let queue = Arc::clone(&queue);
        std::thread::spawn(move || {
            for _ in 0..1000 {
                queue.push(b"x").expect("room for it");
            }
        })
    };
    wait_until("the writes to return", || writer.is_finished());
    writer.join().unwrap();

    drop(held);
    drop(queue);
    rig.task.join().unwrap();
    let total: usize = rig.sent.lock().unwrap().iter().map(Vec::len).sum();
    assert_eq!(total, 1000, "everything queued was sent");
}

#[test]
fn what_is_written_is_sent_in_order() {
    let rig = rig(MAX_QUEUED_BYTES);
    let held = rig.gate.lock().unwrap();

    for part in [&b"one "[..], b"two ", b"three ", b"four"] {
        rig.queue.push(part).unwrap();
    }
    drop(held);
    drop(rig.queue);
    rig.task.join().unwrap();

    let sent = rig.sent.lock().unwrap();
    assert_eq!(sent.concat(), b"one two three four");
    assert!(
        sent.len() <= 2,
        "writes behind each other go in one request"
    );
}

#[test]
fn the_queue_is_bounded_by_bytes() {
    let rig = rig(100);
    let held = rig.gate.lock().unwrap();

    rig.queue.push(&[1; 60]).expect("room for it");
    let err = rig.queue.push(&[2; 60]).expect_err("no room for more");
    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    assert_eq!(rig.queue.shared.queued.load(Ordering::SeqCst), 60);
    rig.queue.push(&[3; 40]).expect("it still fits");

    drop(held);
    wait_until("the queue to drain", || {
        rig.queue.shared.queued.load(Ordering::SeqCst) == 0
    });
    rig.queue.push(&[4; 60]).expect("room again");
    drop(rig.queue);
    rig.task.join().unwrap();
    // What was refused was not sent.
    let mut expected = vec![1; 60];
    expected.extend([3; 40]);
    expected.extend([4; 60]);
    assert_eq!(rig.sent.lock().unwrap().concat(), expected);
}

#[test]
fn a_write_larger_than_the_limit_is_accepted_by_an_empty_queue() {
    let rig = rig(10);

    rig.queue.push(&[7; 100]).expect("a big paste is possible");

    drop(rig.queue);
    rig.task.join().unwrap();
    assert_eq!(rig.sent.lock().unwrap().concat(), vec![7; 100]);
}

#[test]
fn a_refused_request_is_reported_by_the_next_write_once() {
    let rig = rig(MAX_QUEUED_BYTES);
    rig.fail_next.store(true, Ordering::SeqCst);

    rig.queue.push(b"lost").unwrap();
    wait_until("the failure to be recorded", || {
        rig.queue.shared.failure.lock().is_some()
    });

    let err = rig.queue.push(b"next").expect_err("the failure is told");
    assert!(err.to_string().contains("refused"), "{err}");
    // The write that told it was not taken; the ones after it are.
    rig.queue.push(b"after").expect("input goes on");
    drop(rig.queue);
    rig.task.join().unwrap();
    assert_eq!(rig.sent.lock().unwrap().concat(), b"lostafter");
}

#[test]
fn dropping_the_queue_ends_the_task_once_it_has_sent_everything() {
    let rig = rig(MAX_QUEUED_BYTES);
    rig.queue.push(b"last words").unwrap();

    drop(rig.queue);

    wait_until("the task to end", || rig.task.is_finished());
    rig.task.join().unwrap();
    assert_eq!(rig.sent.lock().unwrap().concat(), b"last words");
}
