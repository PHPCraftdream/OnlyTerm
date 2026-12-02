//! Input to a remote pane, passed to the server from a task of its own.
//!
//! The GUI writes to a pane from its own thread (paste, `SendString`, keyboard
//! modes). Waiting there for the server to answer every write stops every
//! window of the process for as long as the server takes, so a write only
//! queues the data. What the queue holds is bounded by bytes: a server that
//! does not answer makes a write fail, it is neither waited for nor told that
//! input was accepted which was not.

use parking_lot::Mutex;
use smol::channel::{unbounded, Receiver, Sender};
use std::future::Future;
use std::io::{Error, ErrorKind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// How many bytes may wait for the server at most. Input comes from a person
/// or a paste, so this is far more than normal use needs.
pub(crate) const MAX_QUEUED_BYTES: usize = 8 * 1024 * 1024;

/// Writes that wait behind each other are sent in one request, up to this size.
const MAX_BATCH_BYTES: usize = 64 * 1024;

pub(crate) struct InputQueue {
    tx: Sender<Vec<u8>>,
    shared: Arc<Shared>,
}

struct Shared {
    /// Bytes queued and not yet answered by the server.
    queued: AtomicUsize,
    limit: usize,
    /// What the last request to the server failed with, until it is reported.
    failure: Mutex<Option<String>>,
}

impl InputQueue {
    /// Returns the queue and the future that sends what is queued with `send`,
    /// one request at a time, in the order written. The future ends when the
    /// queue is dropped and drained.
    pub(crate) fn new<S, Fut>(send: S) -> (Self, impl Future<Output = ()>)
    where
        S: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = anyhow::Result<()>>,
    {
        Self::with_limit(MAX_QUEUED_BYTES, send)
    }

    fn with_limit<S, Fut>(limit: usize, send: S) -> (Self, impl Future<Output = ()>)
    where
        S: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = anyhow::Result<()>>,
    {
        let (tx, rx) = unbounded();
        let shared = Arc::new(Shared {
            queued: AtomicUsize::new(0),
            limit,
            failure: Mutex::new(None),
        });
        let drain = drain(rx, Arc::clone(&shared), send);
        (Self { tx, shared }, drain)
    }

    /// Queues `data`, or says why not. A failure of an earlier request to the
    /// server is reported by the next write, once; the data of that write is
    /// not queued, so that the caller knows what was taken.
    pub(crate) fn push(&self, data: &[u8]) -> std::io::Result<()> {
        if let Some(failure) = self.shared.failure.lock().take() {
            return Err(Error::other(failure));
        }
        let cost = data.len().max(1);
        let before = self.shared.queued.fetch_add(cost, Ordering::SeqCst);
        if before != 0 && before.saturating_add(cost) > self.shared.limit {
            self.shared.queued.fetch_sub(cost, Ordering::SeqCst);
            return Err(Error::new(
                ErrorKind::WouldBlock,
                format!(
                    "the server does not take the input of the pane: {before} bytes \
                     are waiting, the limit is {}",
                    self.shared.limit
                ),
            ));
        }
        self.tx.try_send(data.to_vec()).map_err(|err| {
            self.shared.queued.fetch_sub(cost, Ordering::SeqCst);
            Error::new(ErrorKind::BrokenPipe, err.to_string())
        })
    }
}

async fn drain<S, Fut>(rx: Receiver<Vec<u8>>, shared: Arc<Shared>, mut send: S)
where
    S: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    while let Ok(mut batch) = rx.recv().await {
        let mut cost = batch.len().max(1);
        while batch.len() < MAX_BATCH_BYTES {
            match rx.try_recv() {
                Ok(more) => {
                    cost += more.len().max(1);
                    batch.extend_from_slice(&more);
                }
                Err(_) => break,
            }
        }
        if let Err(err) = send(batch).await {
            log::error!("sending input to the pane failed: {err:#}");
            *shared.failure.lock() = Some(format!("{err:#}"));
        }
        shared.queued.fetch_sub(cost, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests;
