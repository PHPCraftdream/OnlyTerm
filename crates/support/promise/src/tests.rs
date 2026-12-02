use super::*;
use std::future::Future as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Condvar;
use std::time::{Duration, Instant};

/// A waker that counts its wake-ups.
#[derive(Default)]
struct CountingWaker(AtomicUsize);

impl std::task::Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn poll_once<T: Send + 'static>(
    future: &mut Future<T>,
    waker: &Arc<CountingWaker>,
) -> Poll<Result<T, Error>> {
    let waker = Waker::from(Arc::clone(waker));
    Pin::new(future).poll(&mut Context::from_waker(&waker))
}

#[test]
fn a_result_set_after_a_poll_wakes_the_waiter() {
    let mut promise = Promise::new();
    let mut future = promise.get_future().unwrap();
    let waker = Arc::new(CountingWaker::default());

    assert!(poll_once(&mut future, &waker).is_pending());
    promise.ok(5);

    assert_eq!(waker.0.load(Ordering::SeqCst), 1);
    match poll_once(&mut future, &waker) {
        Poll::Ready(Ok(5)) => {}
        other => panic!("expected the value, got {other:?}"),
    }
}

#[test]
fn a_promise_dropped_without_a_result_fails_its_future() {
    let mut promise = Promise::<u32>::new();
    let mut future = promise.get_future().unwrap();
    let waker = Arc::new(CountingWaker::default());

    assert!(poll_once(&mut future, &waker).is_pending());
    drop(promise);

    assert_eq!(waker.0.load(Ordering::SeqCst), 1, "the waiter is woken");
    match poll_once(&mut future, &waker) {
        Poll::Ready(Err(err)) => assert!(err.downcast_ref::<BrokenPromise>().is_some()),
        other => panic!("expected BrokenPromise, got {other:?}"),
    }
}

#[test]
fn a_promise_dropped_before_the_first_poll_fails_its_future() {
    let mut promise = Promise::<u32>::new();
    let mut future = promise.get_future().unwrap();
    drop(promise);

    let waker = Arc::new(CountingWaker::default());
    match poll_once(&mut future, &waker) {
        Poll::Ready(Err(err)) => assert!(err.downcast_ref::<BrokenPromise>().is_some()),
        other => panic!("expected BrokenPromise, got {other:?}"),
    }
}

#[test]
fn dropping_a_finished_promise_keeps_its_result() {
    let mut promise = Promise::new();
    let mut future = promise.get_future().unwrap();
    promise.ok(7);
    drop(promise);

    let waker = Arc::new(CountingWaker::default());
    match poll_once(&mut future, &waker) {
        Poll::Ready(Ok(7)) => {}
        other => panic!("expected the value, got {other:?}"),
    }
}

#[test]
fn a_promise_has_one_future() {
    let mut promise = Promise::<u32>::new();
    assert!(promise.get_future().is_some());
    assert!(promise.get_future().is_none());
}

/// A waker that a thread can wait on.
#[derive(Default)]
struct Flag {
    woken: Mutex<bool>,
    changed: Condvar,
}

impl std::task::Wake for Flag {
    fn wake(self: Arc<Self>) {
        *self.woken.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

/// Polls to the end, sleeping between polls until woken: a wake-up that never
/// comes fails the test instead of hanging it.
fn wait_ready<T: Send + 'static>(mut future: Future<T>) -> Result<T, Error> {
    let flag = Arc::new(Flag::default());
    let waker = Waker::from(Arc::clone(&flag));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Poll::Ready(result) = Pin::new(&mut future).poll(&mut Context::from_waker(&waker)) {
            return result;
        }
        let mut woken = flag.woken.lock().unwrap();
        while !*woken {
            let left = deadline
                .checked_duration_since(Instant::now())
                .expect("the waiter was never woken: a lost wake-up");
            woken = flag.changed.wait_timeout(woken, left).unwrap().0;
        }
        *woken = false;
    }
}

#[test]
fn a_thread_that_ends_wakes_its_waiter() {
    for round in 0..50u64 {
        let future = spawn::run_in_new_thread(move || {
            std::thread::sleep(Duration::from_micros(round * 40));
            Ok(round)
        });
        assert_eq!(wait_ready(future).unwrap(), round);
    }
}

#[test]
fn a_thread_that_fails_reports_its_error() {
    let future = spawn::run_in_new_thread(|| -> anyhow::Result<()> { anyhow::bail!("no luck") });
    assert_eq!(wait_ready(future).unwrap_err().to_string(), "no luck");
}

#[test]
fn a_thread_that_panics_wakes_its_waiter_with_an_error() {
    let future = spawn::run_in_new_thread(|| -> anyhow::Result<()> { panic!("boom") });
    let err = wait_ready(future).unwrap_err().to_string();
    assert!(err.contains("boom"), "{err}");
}
