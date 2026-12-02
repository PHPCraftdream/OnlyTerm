//! A request that runs as a client and has to wait for something.

use super::*;
use crate::client::ClientId;
use crate::Mux;
use parking_lot::Mutex;
use std::future::Future;
use std::pin::{pin, Pin};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

/// A future that is not ready the first time it is polled.
struct Wait(bool);

impl Future for Wait {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

type Seen = Arc<Mutex<Vec<(&'static str, &'static str, Option<usize>)>>>;

async fn request(mux: Arc<Mux>, name: &'static str, id: Arc<ClientId>, seen: Seen) {
    let watcher = Arc::clone(&mux);
    mux.run_as(Some(id), async move {
        seen.lock()
            .push((name, "before", watcher.active_identity().map(|id| id.id)));
        Wait(false).await;
        seen.lock()
            .push((name, "after", watcher.active_identity().map(|id| id.id)));
    })
    .await
}

#[test]
fn requests_that_wait_each_see_their_own_client_and_leave_none_behind() {
    let _test_guard = TEST_LOCK.lock();
    let _mux_guard = MUX_TEST_GUARD.lock();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let a = Arc::new(ClientId::new());
    let b = Arc::new(ClientId::new());
    let seen: Seen = Arc::default();
    let mut first = pin!(request(
        Arc::clone(&mux),
        "a",
        Arc::clone(&a),
        Arc::clone(&seen)
    ));
    let mut second = pin!(request(
        Arc::clone(&mux),
        "b",
        Arc::clone(&b),
        Arc::clone(&seen)
    ));
    let mut cx = Context::from_waker(Waker::noop());

    // A runs up to its wait; then B runs up to its own; then A ends, then B.
    assert!(first.as_mut().poll(&mut cx).is_pending());
    assert_eq!(mux.active_identity(), None, "set while the request waits");
    assert!(second.as_mut().poll(&mut cx).is_pending());
    assert_eq!(mux.active_identity(), None);
    assert!(first.as_mut().poll(&mut cx).is_ready());
    assert!(second.as_mut().poll(&mut cx).is_ready());

    assert_eq!(
        *seen.lock(),
        [
            ("a", "before", Some(a.id)),
            ("b", "before", Some(b.id)),
            ("a", "after", Some(a.id)),
            ("b", "after", Some(b.id)),
        ]
    );
    assert_eq!(mux.active_identity(), None, "an identity was left behind");
    Mux::shutdown();
}

#[test]
fn the_identity_before_a_request_is_back_after_each_poll() {
    let _test_guard = TEST_LOCK.lock();
    let _mux_guard = MUX_TEST_GUARD.lock();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let own = Arc::new(ClientId::new());
    mux.replace_identity(Some(Arc::clone(&own)));
    let other = Arc::new(ClientId::new());
    let seen: Seen = Arc::default();
    let mut task = pin!(request(Arc::clone(&mux), "other", Arc::clone(&other), seen));
    let mut cx = Context::from_waker(Waker::noop());

    assert!(task.as_mut().poll(&mut cx).is_pending());
    assert_eq!(mux.active_identity(), Some(Arc::clone(&own)));
    assert!(task.as_mut().poll(&mut cx).is_ready());
    assert_eq!(mux.active_identity(), Some(own));
    Mux::shutdown();
}

#[test]
fn a_panic_in_a_request_puts_the_identity_back() {
    let _test_guard = TEST_LOCK.lock();
    let _mux_guard = MUX_TEST_GUARD.lock();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let id = Arc::new(ClientId::new());
    let mut task = pin!(mux.run_as(Some(id), async { panic!("the request panics") }));
    let mut cx = Context::from_waker(Waker::noop());

    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task.as_mut().poll(&mut cx)));

    assert!(result.is_err());
    assert_eq!(mux.active_identity(), None);
    Mux::shutdown();
}
