//! Tests of the tmux domain state: how splits are answered, what the end of a
//! session releases, and that no thread waits for the command queue while it
//! holds a lock that the thread owning the queue may need.
use super::*;
use crate::test::{MUX_TEST_GUARD, TEST_LOCK};
use std::future::Future as _;
use std::pin::Pin;
use std::sync::Once;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

fn poll_now<T: Send + 'static>(
    future: &mut onlyterm_promise::Future<T>,
) -> Poll<anyhow::Result<T>> {
    Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
}

/// Work scheduled for the main thread is dropped: these tests have none.
fn ignore_scheduled_work() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        onlyterm_promise::spawn::set_schedulers(Box::new(drop), Box::new(drop));
    });
}

/// A command that has its text ready.
#[derive(Debug)]
struct Canned(&'static str);

impl TmuxCommand for Canned {
    fn get_command(&self, _domain_id: DomainId) -> String {
        self.0.to_string()
    }

    fn process_result(&self, _domain_id: DomainId, _result: &Guarded) -> anyhow::Result<()> {
        Ok(())
    }
}

fn queue_split(domain: &TmuxDomain) -> onlyterm_promise::Future<TmuxPaneId> {
    let mut promise = onlyterm_promise::Promise::new();
    let future = promise.get_future().unwrap();
    domain.inner.pending_splits.lock().push_back(promise);
    future
}

fn remote_pane(id: TmuxPaneId) -> (RefTmuxRemotePane, Arc<(Mutex<bool>, Condvar)>) {
    let pipe = filedescriptor::Pipe::new().expect("a pipe");
    let active_lock = Arc::new((Mutex::new(false), Condvar::new()));
    let pane = TmuxRemotePane {
        local_pane_id: id as PaneId,
        output_write: pipe.write,
        active_lock: Arc::clone(&active_lock),
        session_id: 1,
        window_id: 1,
        pane_id: id,
        cursor_x: 0,
        cursor_y: 0,
        pane_width: 80,
        pane_height: 24,
        pane_left: 0,
        pane_top: 0,
    };
    (Arc::new(Mutex::new(pane)), active_lock)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn guarded(error: bool, output: &str) -> Guarded {
    Guarded {
        error,
        timestamp: 0,
        number: 0,
        flags: 0,
        output: output.to_string(),
    }
}

#[test]
fn a_refused_split_fails_its_waiter_and_not_the_next_one() {
    let domain = TmuxDomain::new(1);
    let mut first = queue_split(&domain);
    let mut second = queue_split(&domain);

    domain
        .inner
        .fail_oldest_split(anyhow::anyhow!("no space for new pane"));

    match poll_now(&mut first) {
        Poll::Ready(Err(err)) => assert!(err.to_string().contains("no space"), "{err}"),
        other => panic!("the first split should have failed: {other:?}"),
    }
    assert!(poll_now(&mut second).is_pending());

    // The pane that comes up next is the second split's.
    domain.inner.complete_oldest_split(7);
    assert!(matches!(poll_now(&mut second), Poll::Ready(Ok(7))));
}

#[test]
fn a_split_the_server_refused_is_reported_to_its_waiter() {
    ignore_scheduled_work();
    let _test = TEST_LOCK.lock();
    let _mux_guard = MUX_TEST_GUARD.lock();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let tmux = Arc::new(TmuxDomain::new(1));
    let domain: Arc<dyn Domain> = tmux.clone();
    mux.add_domain(&domain);
    let mut first = queue_split(&tmux);
    let mut second = queue_split(&tmux);

    let split = commands::SplitPane {
        pane_id: 3,
        direction: crate::tab::SplitDirection::Horizontal,
    };
    let result = split.process_result(tmux.inner.domain_id, &guarded(true, "no space"));

    assert!(result.is_err());
    assert!(matches!(poll_now(&mut first), Poll::Ready(Err(_))));
    assert!(poll_now(&mut second).is_pending());
    Mux::shutdown();
}

#[test]
fn exit_wakes_the_panes_clears_the_queue_and_fails_the_waiting_splits() {
    let domain = TmuxDomain::new(1);
    let (pane, active) = remote_pane(5);
    domain.inner.remote_panes.lock().insert(5, pane);
    domain
        .inner
        .cmd_queue
        .lock()
        .push_back(Box::new(Canned("list-panes\n")));
    let mut split = queue_split(&domain);

    domain.inner.release_on_exit();

    assert!(*active.0.lock(), "the pane is released");
    assert!(domain.inner.cmd_queue.lock().is_empty());
    assert_eq!(*domain.inner.state.lock(), State::Exit);
    assert!(matches!(poll_now(&mut split), Poll::Ready(Err(_))));
}

#[test]
fn no_split_is_started_after_the_session_ended() {
    let domain = TmuxDomain::new(1);
    domain.inner.release_on_exit();

    let err = domain
        .inner
        .request_split(1, 1, crate::tab::SplitRequest::default())
        .expect_err("the split is refused");

    assert!(err.to_string().contains("ended"), "{err}");
    assert!(domain.inner.pending_splits.lock().is_empty());
    assert!(domain.inner.cmd_queue.lock().is_empty());
}

#[test]
fn the_command_is_prepared_without_the_queue_locked() {
    let domain = TmuxDomain::new(1);
    domain
        .inner
        .cmd_queue
        .lock()
        .push_back(Box::new(Canned("resize-pane\n")));

    let mut queue_was_free = false;
    let prepared = domain.inner.prepare_next_command(|command| {
        queue_was_free = domain.inner.cmd_queue.try_lock().is_some();
        command.get_command(1)
    });

    assert_eq!(prepared.as_deref(), Some("resize-pane\n"));
    assert!(queue_was_free, "the queue was locked while preparing");
}

#[test]
fn commands_without_text_are_dropped_and_the_next_one_stays_first() {
    let domain = TmuxDomain::new(1);
    {
        let mut queue = domain.inner.cmd_queue.lock();
        queue.push_back(Box::new(Canned("")));
        queue.push_back(Box::new(Canned("first\n")));
        queue.push_back(Box::new(Canned("second\n")));
    }

    let prepared = domain
        .inner
        .prepare_next_command(|command| command.get_command(1));

    assert_eq!(prepared.as_deref(), Some("first\n"));
    let queue = domain.inner.cmd_queue.lock();
    let left: Vec<String> = queue.iter().map(|c| c.get_command(1)).collect();
    assert_eq!(left, ["first\n", "second\n"]);
}

#[test]
fn an_empty_queue_has_nothing_to_send() {
    let domain = TmuxDomain::new(1);
    assert_eq!(
        domain
            .inner
            .prepare_next_command(|command| command.get_command(1)),
        None
    );
}

#[test]
fn a_command_prepared_while_the_session_ends_is_not_sent() {
    let domain = TmuxDomain::new(1);
    domain
        .inner
        .cmd_queue
        .lock()
        .push_back(Box::new(Canned("resize-pane\n")));

    let prepared = domain.inner.prepare_next_command(|command| {
        // The exit comes in while the command is being prepared.
        domain.inner.release_on_exit();
        command.get_command(1)
    });

    assert_eq!(prepared, None);
    assert!(domain.inner.cmd_queue.lock().is_empty());
}

#[test]
fn exit_does_not_hold_the_pane_map_while_it_waits_for_the_queue() {
    let domain = TmuxDomain::new(1);
    let inner = Arc::clone(&domain.inner);
    let (pane, active) = remote_pane(5);
    inner.remote_panes.lock().insert(5, pane);

    // The queue is held, as it is while a command is prepared.
    let queue = inner.cmd_queue.lock();
    let worker = {
        let inner = Arc::clone(&inner);
        std::thread::spawn(move || inner.release_on_exit())
    };
    // Once the panes are woken the exit goes on to the queue and waits there.
    wait_until("the panes to be released", || *active.0.lock());

    // The thread that prepares a command takes the pane map under the queue
    // lock: it must be free.
    assert!(
        inner.remote_panes.try_lock().is_some(),
        "the exit holds the pane map while it waits for the queue"
    );
    drop(queue);
    worker.join().unwrap();
}

/// The thread is given time to reach the queue: a thread that has not yet
/// done so would leave the lock free for the wrong reason, which can make a
/// broken lock order pass, never a correct one fail.
fn let_the_thread_reach_the_queue() {
    std::thread::sleep(Duration::from_millis(300));
}

#[test]
fn window_add_does_not_hold_the_session_while_it_waits_for_the_queue() {
    let domain = TmuxDomain::new(1);
    let inner = Arc::clone(&domain.inner);
    *inner.gui_window.lock() = Some(MuxWindowBuilder {
        window_id: 0,
        activity: None,
        notified: true,
    });
    *inner.tmux_session.lock() = Some(3);

    let queue = inner.cmd_queue.lock();
    let worker = {
        let inner = Arc::clone(&inner);
        std::thread::spawn(move || inner.advance(&[Event::WindowAdd { window: 9 }]))
    };
    let_the_thread_reach_the_queue();

    // The thread that holds the queue reads the session next.
    assert!(
        inner.tmux_session.try_lock().is_some(),
        "the session is held while the queue is waited for"
    );
    drop(queue);
    worker.join().unwrap();
    assert_eq!(inner.cmd_queue.lock().len(), 1);
}

#[test]
fn list_commands_does_not_hold_the_session_while_it_waits_for_the_queue() {
    ignore_scheduled_work();
    let _test = TEST_LOCK.lock();
    let _mux_guard = MUX_TEST_GUARD.lock();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    let tmux = Arc::new(TmuxDomain::new(1));
    let domain: Arc<dyn Domain> = tmux.clone();
    mux.add_domain(&domain);
    let inner = Arc::clone(&tmux.inner);
    *inner.tmux_session.lock() = Some(3);

    let queue = inner.cmd_queue.lock();
    let worker = {
        let domain_id = inner.domain_id;
        std::thread::spawn(move || {
            commands::ListCommands.process_result(domain_id, &guarded(false, "list-windows x\n"))
        })
    };
    let_the_thread_reach_the_queue();

    assert!(
        inner.tmux_session.try_lock().is_some(),
        "the session is held while the queue is waited for"
    );
    drop(queue);
    worker.join().unwrap().unwrap();
    assert_eq!(inner.cmd_queue.lock().len(), 1);
    assert!(inner.support_commands.lock().contains_key("list-windows"));
    Mux::shutdown();
}
