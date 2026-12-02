use super::*;
use std::io::{Error, ErrorKind};

type Run = (Vec<u32>, Vec<Duration>, Arc<AtomicUsize>, Vec<SessionSlot>);

fn run(connections: Vec<std::io::Result<u32>>, limit: usize) -> Run {
    let sessions = Arc::new(AtomicUsize::new(0));
    let mut started = vec![];
    let mut pauses = vec![];
    let mut slots = vec![];
    serve_incoming(
        connections.into_iter(),
        &sessions,
        limit,
        |pause| pauses.push(pause),
        |stream, slot| {
            started.push(stream);
            slots.push(slot);
        },
    );
    (started, pauses, sessions, slots)
}

#[test]
fn a_failure_that_passes_does_not_end_the_accepting() {
    let (started, pauses, _sessions, _slots) = run(
        vec![
            Err(Error::from_raw_os_error(24)),
            Err(Error::from(ErrorKind::ConnectionAborted)),
            Err(Error::from(ErrorKind::WouldBlock)),
            Ok(1),
            Ok(2),
        ],
        10,
    );

    assert_eq!(started, [1, 2], "the listener stopped at a passing failure");
    assert_eq!(
        pauses,
        [
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(40),
        ],
        "a failure is waited out with a pause that grows"
    );
}

#[test]
fn the_pause_starts_over_after_a_connection_and_stops_growing() {
    let mut connections = vec![];
    for _ in 0..12 {
        connections.push(Err(Error::from(ErrorKind::TimedOut)));
    }
    connections.push(Ok(1));
    connections.push(Err(Error::from(ErrorKind::TimedOut)));

    let (_started, pauses, _sessions, _slots) = run(connections, 10);

    assert_eq!(pauses[0], Duration::from_millis(10));
    assert_eq!(pauses[11], Duration::from_secs(1), "the pause is capped");
    assert_eq!(
        pauses[12],
        Duration::from_millis(10),
        "a connection resets it"
    );
}

#[test]
fn a_failure_that_does_not_pass_ends_the_accepting() {
    let (started, pauses, _sessions, _slots) = run(
        vec![Ok(1), Err(Error::from(ErrorKind::InvalidInput)), Ok(2)],
        10,
    );

    assert_eq!(started, [1]);
    assert!(pauses.is_empty());
}

#[test]
fn a_client_past_the_limit_is_turned_away_until_a_session_ends() {
    let sessions = Arc::new(AtomicUsize::new(0));
    let first = SessionSlot::take(&sessions, 2).expect("room");
    let second = SessionSlot::take(&sessions, 2).expect("room");
    assert!(SessionSlot::take(&sessions, 2).is_none(), "no room");
    assert_eq!(
        sessions.load(Ordering::SeqCst),
        2,
        "a refusal took no place"
    );

    drop(first);

    let third = SessionSlot::take(&sessions, 2).expect("a place was given back");
    drop((second, third));
    assert_eq!(sessions.load(Ordering::SeqCst), 0);
}

#[test]
fn connections_past_the_limit_do_not_start_a_session() {
    let (started, _pauses, sessions, slots) = run(vec![Ok(1), Ok(2), Ok(3), Ok(4)], 2);

    assert_eq!(started, [1, 2]);
    assert_eq!(slots.len(), 2);
    assert_eq!(sessions.load(Ordering::SeqCst), 2);
}

#[test]
fn what_passes_and_what_does_not() {
    for kind in [
        ErrorKind::Interrupted,
        ErrorKind::WouldBlock,
        ErrorKind::ConnectionAborted,
        ErrorKind::ConnectionReset,
        ErrorKind::TimedOut,
    ] {
        assert!(is_transient_accept_error(&Error::from(kind)), "{kind:?}");
    }
    // Too many open files, on Unix and in Winsock.
    assert!(is_transient_accept_error(&Error::from_raw_os_error(24)));
    assert!(is_transient_accept_error(&Error::from_raw_os_error(10024)));
    for kind in [
        ErrorKind::InvalidInput,
        ErrorKind::PermissionDenied,
        ErrorKind::NotFound,
    ] {
        assert!(!is_transient_accept_error(&Error::from(kind)), "{kind:?}");
    }
}
