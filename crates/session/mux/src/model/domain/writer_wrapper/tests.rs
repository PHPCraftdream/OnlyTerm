use super::*;
use std::io::ErrorKind;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A pty writer that does not get anywhere while the test holds `gate`.
struct GatedWriter {
    gate: Arc<Mutex<()>>,
    written: Arc<Mutex<Vec<u8>>>,
}

impl Write for GatedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _gate = self.gate.lock().unwrap();
        self.written.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

type Gate = Arc<Mutex<()>>;
type Written = Arc<Mutex<Vec<u8>>>;

fn gated(limit: usize) -> (WriterWrapper, Gate, Written) {
    let gate = Arc::new(Mutex::new(()));
    let written = Arc::new(Mutex::new(Vec::new()));
    let writer = GatedWriter {
        gate: Arc::clone(&gate),
        written: Arc::clone(&written),
    };
    (
        WriterWrapper::with_limit(Box::new(writer), limit),
        gate,
        written,
    )
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn input_to_a_pane_that_does_not_read_is_refused_once_the_queue_is_full() {
    let (mut writer, gate, written) = gated(100);
    let held = gate.lock().unwrap();

    writer.write_all(&[1; 60]).expect("room for it");
    let err = writer.write_all(&[2; 60]).expect_err("no room for more");
    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    // What was refused is not queued, so it does not count.
    assert_eq!(writer.queued.load(Ordering::SeqCst), 60);
    writer.write_all(&[3; 40]).expect("it still fits");

    drop(held);
    wait_until("the queue to drain", || {
        writer.queued.load(Ordering::SeqCst) == 0
    });
    writer.write_all(&[4; 60]).expect("room again");
    wait_until("the last write", || written.lock().unwrap().len() == 160);

    let mut expected = vec![1; 60];
    expected.extend([3; 40]);
    expected.extend([4; 60]);
    assert_eq!(*written.lock().unwrap(), expected, "order and content kept");
}

#[test]
fn a_write_larger_than_the_limit_is_accepted_by_an_empty_queue() {
    let (mut writer, _gate, written) = gated(10);

    writer
        .write_all(&[7; 100])
        .expect("a big paste is possible");

    wait_until("the write", || written.lock().unwrap().len() == 100);
    assert_eq!(writer.queued.load(Ordering::SeqCst), 0);
}

#[test]
fn a_large_write_waits_behind_what_is_queued() {
    let (mut writer, gate, _written) = gated(10);
    let held = gate.lock().unwrap();

    writer.write_all(&[1; 5]).expect("room");
    let err = writer.write_all(&[2; 100]).expect_err("not behind another");

    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    drop(held);
}

#[test]
fn flushes_cannot_pile_up_without_a_limit() {
    let (mut writer, gate, _written) = gated(8);
    let held = gate.lock().unwrap();
    writer.write_all(&[1; 1]).expect("room");

    let refused = (0..100).filter(|_| writer.flush().is_err()).count();

    assert!(refused > 0, "every flush was queued");
    drop(held);
}

#[test]
fn a_clone_shares_the_budget() {
    let (mut writer, gate, _written) = gated(100);
    let mut clone = writer.clone();
    let held = gate.lock().unwrap();

    writer.write_all(&[1; 60]).expect("room");
    let err = clone.write_all(&[2; 60]).expect_err("the same queue");

    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    drop(held);
}

#[test]
fn a_gone_writer_thread_is_a_broken_pipe_and_leaves_no_debt() {
    let (sender, receiver) = std::sync::mpsc::channel();
    drop(receiver);
    let mut writer = WriterWrapper {
        sender,
        queued: Arc::new(AtomicUsize::new(0)),
        limit: 100,
    };

    let err = writer.write_all(&[1; 10]).expect_err("nobody to write");

    assert_eq!(err.kind(), ErrorKind::BrokenPipe);
    assert_eq!(writer.queued.load(Ordering::SeqCst), 0);
}
