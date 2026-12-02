//! An absolute time limit for something that blocks on a socket.
//!
//! The timeout of a socket is per call: a peer that sends a byte now and then
//! never trips it, and a handshake made of many calls can go on for as long as
//! the peer likes. This shuts the socket down at a given moment instead, so that
//! the calls that follow fail at once. (A call that is already blocked with
//! nothing arriving is not woken by it on every system, and ends by the timeout
//! of the socket: set that to the time that is left, as the handshake does.)

use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Instant;

/// Shuts the stream down at the deadline, unless it is dropped first.
pub(crate) struct Deadline {
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl Deadline {
    pub(crate) fn start(stream: &TcpStream, deadline: Instant) -> std::io::Result<Self> {
        let closer = stream.try_clone()?;
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let watcher = Arc::clone(&done);
        std::thread::Builder::new()
            .name("rendezvous-deadline".into())
            .spawn(move || {
                let (finished, wake) = &*watcher;
                let mut finished = finished.lock().unwrap_or_else(PoisonError::into_inner);
                while !*finished {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        let _ = closer.shutdown(Shutdown::Both);
                        return;
                    }
                    finished = wake
                        .wait_timeout(finished, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            })?;
        Ok(Self { done })
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        let (finished, wake) = &*self.done;
        *finished.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    /// A peer that keeps feeding the stream never lets a read time out, and is
    /// cut off at the deadline all the same.
    #[test]
    fn a_stream_that_is_fed_all_the_time_is_shut_down_at_the_deadline() {
        let (mut client, mut server) = loopback_pair();
        let started = Instant::now();
        let _deadline = Deadline::start(&server, started + Duration::from_millis(300)).unwrap();

        let feeder = std::thread::spawn(move || {
            // Bounded, so that the test ends even if the deadline is not kept.
            let stop = Instant::now() + Duration::from_secs(20);
            while Instant::now() < stop {
                if client.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });

        server
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut buf = [0u8; 1];
        loop {
            match server.read(&mut buf) {
                Ok(n) if n > 0 => continue,
                // Closed, or failed: the deadline did it.
                _ => break,
            }
        }
        let waited = started.elapsed();
        drop(server);
        feeder.join().unwrap();

        assert!(waited >= Duration::from_millis(250), "{waited:?}");
        assert!(waited < Duration::from_secs(8), "{waited:?}");
    }

    #[test]
    fn dropping_it_in_time_leaves_the_stream_alone() {
        let (mut client, mut server) = loopback_pair();
        let deadline =
            Deadline::start(&server, Instant::now() + Duration::from_millis(300)).unwrap();
        drop(deadline);

        // Well past the moment it would have fired.
        std::thread::sleep(Duration::from_millis(700));

        client.write_all(b"x").unwrap();
        let mut buf = [0u8; 1];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"x");
    }

    #[test]
    fn a_deadline_that_has_passed_shuts_the_stream_down_before_the_next_read() {
        let (_client, mut server) = loopback_pair();
        let _deadline = Deadline::start(&server, Instant::now()).unwrap();
        // The watcher thread has had its time.
        std::thread::sleep(Duration::from_millis(300));

        // The peer sends nothing, and the read does not wait for it: the stream
        // is shut down. The timeout is only a net under the test.
        server
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let started = Instant::now();
        let mut buf = [0u8; 1];
        let read = server.read(&mut buf);

        assert!(!matches!(read, Ok(n) if n > 0), "{read:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "{read:?}");
    }
}
