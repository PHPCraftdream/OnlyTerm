use anyhow::{anyhow, Context as _};
use onlyterm_config::{create_user_owned_dirs, UnixDomain};
use onlyterm_promise::spawn::spawn_into_main_thread;
use onlyterm_uds::UnixListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct LocalListener {
    listener: UnixListener,
}

/// The most sessions that may be open at once. Each holds a task and a
/// subscription to the mux for as long as its client stays connected, idle or
/// not; a client past this many is turned away.
const MAX_SESSIONS: usize = 256;

impl LocalListener {
    pub fn new(listener: UnixListener) -> Self {
        Self { listener }
    }

    pub fn with_domain(unix_dom: &UnixDomain) -> anyhow::Result<Self> {
        let listener = safely_create_sock_path(unix_dom)?;
        Ok(Self::new(listener))
    }

    pub fn run(&mut self) {
        let sessions = Arc::new(AtomicUsize::new(0));
        serve_incoming(
            self.listener.incoming(),
            &sessions,
            MAX_SESSIONS,
            std::thread::sleep,
            |stream, slot| {
                spawn_into_main_thread(async move {
                    let result = crate::dispatch::process(stream).await.map_err(|e| {
                        log::error!("{:#}", e);
                        e
                    });
                    drop(slot);
                    result
                })
                .detach();
            },
        );
    }
}

/// A place among the open sessions, given back when it is dropped.
struct SessionSlot {
    open: Arc<AtomicUsize>,
}

impl SessionSlot {
    /// Takes a place, unless `limit` sessions are open already.
    fn take(open: &Arc<AtomicUsize>, limit: usize) -> Option<Self> {
        let before = open.fetch_add(1, Ordering::SeqCst);
        if before >= limit {
            open.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self {
            open: Arc::clone(open),
        })
    }
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether a failure to accept is one that passes: a connection that was
/// dropped before it was accepted, or a lack of descriptors or buffers that
/// ends when others are closed. The listener is still good after these.
fn is_transient_accept_error(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    if matches!(
        err.kind(),
        Interrupted | WouldBlock | ConnectionAborted | ConnectionReset | TimedOut
    ) {
        return true;
    }
    // EMFILE, ENFILE, ENOBUFS, ENOMEM; WSAEMFILE, WSAENOBUFS.
    matches!(err.raw_os_error(), Some(24 | 23 | 105 | 12 | 10024 | 10055))
}

/// Starts a session for each connection that comes in, until the listener
/// fails for good. A failure that passes is waited out with a pause that
/// grows (10 ms up to 1 s) and the loop goes on; a client that comes when the
/// sessions are all taken is turned away.
fn serve_incoming<S>(
    incoming: impl Iterator<Item = std::io::Result<S>>,
    sessions: &Arc<AtomicUsize>,
    limit: usize,
    mut pause: impl FnMut(Duration),
    mut start: impl FnMut(S, SessionSlot),
) {
    let mut backoff = Duration::from_millis(10);
    for connection in incoming {
        match connection {
            Ok(stream) => {
                backoff = Duration::from_millis(10);
                match SessionSlot::take(sessions, limit) {
                    Some(slot) => start(stream, slot),
                    None => {
                        log::warn!("turning a client away: {limit} sessions are open");
                        drop(stream);
                    }
                }
            }
            Err(err) if is_transient_accept_error(&err) => {
                log::warn!("accept failed, trying again in {backoff:?}: {err}");
                pause(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(1));
            }
            Err(err) => {
                log::error!("accept failed: {}", err);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests;

/// Take care when setting up the listener socket;
/// we need to be sure that the directory that we create it in
/// is owned by the user and has appropriate file permissions
/// that prevent other users from manipulating its contents.
fn safely_create_sock_path(unix_dom: &UnixDomain) -> anyhow::Result<UnixListener> {
    let sock_path = &unix_dom.socket_path();
    log::trace!("setting up {}", sock_path.display());

    let sock_dir = sock_path
        .parent()
        .ok_or_else(|| anyhow!("sock_path {} has no parent dir", sock_path.display()))?;

    create_user_owned_dirs(sock_dir)?;

    // We want to remove the socket if it exists.
    // However, on windows, we can't tell if the unix domain socket
    // exists using the methods on Path, so instead we just unconditionally
    // remove it and see what error occurs.
    match std::fs::remove_file(sock_path) {
        Ok(_) => {}
        Err(err) => match err.kind() {
            std::io::ErrorKind::NotFound => {}
            _ => return Err(err).context(format!("Unable to remove {}", sock_path.display())),
        },
    }

    let listener = UnixListener::bind(sock_path)
        .with_context(|| format!("Failed to bind to {}", sock_path.display()))?;

    onlyterm_config::set_sticky_bit(sock_path);

    Ok(listener)
}
