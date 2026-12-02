use crate::sessionhandler::{PduPolicy, PduSender, SessionHandler, SplitTracker};
use anyhow::Context;
use onlyterm_codec::{DecodedPdu, Pdu};
use onlyterm_mux::{Mux, MuxNotification};
use onlyterm_uds::UnixStream;
use smol::channel::{Sender, TrySendError};
use smol::prelude::*;
use smol::Async;
use std::sync::{Arc, Mutex};

/// How many PDUs may wait to be written to a client, and how many mux
/// notifications may wait to be handled. A client that reads its replies reads
/// them far faster than this fills; one that does not is dropped: a reply that
/// is lost would leave its request waiting for ever, so the connection ends
/// instead of the queue growing without a limit.
const MAX_QUEUED: usize = 4096;

pub trait AsRawDesc: std::os::windows::io::AsRawSocket + std::os::windows::io::AsSocket {}

impl AsRawDesc for UnixStream {}

pub async fn process<T>(stream: T) -> anyhow::Result<()>
where
    T: 'static,
    T: std::io::Read,
    T: std::io::Write,
    T: AsRawDesc,
    T: std::fmt::Debug,
    T: async_io::IoSafe,
{
    let stream = smol::Async::new(stream)?;
    process_async_with_policy(stream, PduPolicy::Unrestricted).await
}

pub async fn process_async<T>(stream: Async<T>) -> anyhow::Result<()>
where
    T: 'static,
    T: std::io::Read,
    T: std::io::Write,
    T: std::fmt::Debug,
    T: async_io::IoSafe,
{
    process_async_with_policy(stream, PduPolicy::Unrestricted).await
}

pub async fn process_async_with_policy<T>(stream: Async<T>, policy: PduPolicy) -> anyhow::Result<()>
where
    T: 'static,
    T: std::io::Read,
    T: std::io::Write,
    T: std::fmt::Debug,
    T: async_io::IoSafe,
{
    log::trace!("process_async called");

    let (reader, writer) = futures::AsyncReadExt::split(stream);

    // Channel for PDUs to be written to the client.
    // Fed by: SessionHandler responses, scheduled pane pushes, and notifications.
    let (write_tx, write_rx) = smol::channel::bounded::<DecodedPdu>(MAX_QUEUED);

    // Channel for mux notifications to be processed by the notification task.
    let (notif_tx, notif_rx) = smol::channel::bounded::<MuxNotification>(MAX_QUEUED);

    let pdu_sender = PduSender::new({
        let write_tx = write_tx.clone();
        move |pdu| queue_for_client(&write_tx, pdu)
    });
    let split_tracker = SplitTracker::new();
    let handler = Arc::new(Mutex::new(SessionHandler::new(
        pdu_sender,
        policy,
        Arc::clone(&split_tracker),
    )));

    {
        let mux = Mux::get();
        mux.subscribe(move |n| queue_notification(&notif_tx, n));
    }

    // Writer task: drain write channel, encode + flush to stream.
    // Independent of reading — never blocks the reader.
    let writer_fut = async {
        let mut writer = writer;

        while let Ok(decoded) = write_rx.recv().await {
            match decoded.pdu.encode_async(&mut writer, decoded.serial).await {
                Ok(()) => {}
                Err(err) => {
                    if let Some(err) = err.root_cause().downcast_ref::<std::io::Error>() {
                        if err.kind() == std::io::ErrorKind::BrokenPipe {
                            return Ok(());
                        }
                    }
                    return Err(err).context("encoding PDU to client");
                }
            };
            match writer.flush().await {
                Ok(()) => {}
                Err(err) => {
                    if err.kind() == std::io::ErrorKind::BrokenPipe {
                        return Ok(());
                    }
                    return Err(err).context("flushing PDU to client");
                }
            }
        }

        Ok(())
    };

    // Reader task: decode client requests and dispatch to handler.
    // Never writes to stream — all PDUs go through write_tx.
    let reader_fut = {
        let handler = Arc::clone(&handler);
        async move {
            let mut reader = reader;

            loop {
                match Pdu::decode_async(&mut reader, None).await {
                    Ok(decoded) => {
                        handler.lock().unwrap().process_one(decoded);
                    }
                    Err(err) => {
                        if let Some(err) = err.root_cause().downcast_ref::<std::io::Error>() {
                            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                                return Ok(());
                            }
                        }
                        return Err(err).context("reading Pdu from client");
                    }
                }
            }
        }
    };

    // Notification task: receive mux notifications and dispatch to handler.
    // Runs independently so notifications are processed promptly even when
    // decode_async is blocked waiting for client data.
    let notif_fut = async {
        while let Ok(notif) = notif_rx.recv().await {
            handle_notification(&handler, &write_tx, notif);
        }
        Ok(())
    };

    // Run all three tasks concurrently; first to finish terminates all
    let result = smol::future::race(writer_fut, smol::future::race(reader_fut, notif_fut)).await;
    split_tracker.wait_idle().await;
    result
}

/// Handle a single mux notification.
fn handle_notification(
    handler: &Arc<Mutex<SessionHandler>>,
    write_tx: &smol::channel::Sender<DecodedPdu>,
    notif: MuxNotification,
) {
    match notif {
        MuxNotification::PaneOutput(pane_id) => {
            handler.lock().unwrap().schedule_pane_push(pane_id);
        }
        MuxNotification::Alert { pane_id, alert } => {
            let mut handler = handler.lock().unwrap();
            {
                let per_pane = handler.per_pane(pane_id);
                let mut per_pane = per_pane.lock().unwrap();
                per_pane.notifications.push(alert);
            }
            handler.schedule_pane_push(pane_id);
        }
        MuxNotification::PaneRemoved(pane_id) => {
            handler.lock().unwrap().forget_pane(pane_id);
            send_pdu(
                write_tx,
                Pdu::PaneRemoved(onlyterm_codec::PaneRemoved { pane_id }),
            );
        }
        MuxNotification::AssignClipboard {
            pane_id,
            selection,
            clipboard,
        } => {
            send_pdu(
                write_tx,
                Pdu::SetClipboard(onlyterm_codec::SetClipboard {
                    pane_id,
                    clipboard,
                    selection,
                }),
            );
        }
        MuxNotification::TabAddedToWindow { tab_id, window_id } => {
            send_pdu(
                write_tx,
                Pdu::TabAddedToWindow(onlyterm_codec::TabAddedToWindow { tab_id, window_id }),
            );
        }
        MuxNotification::WindowWorkspaceChanged(window_id) => {
            let workspace = {
                let mux = Mux::get();
                mux.get_window(window_id)
                    .map(|w| w.get_workspace().to_string())
            };
            if let Some(workspace) = workspace {
                send_pdu(
                    write_tx,
                    Pdu::WindowWorkspaceChanged(onlyterm_codec::WindowWorkspaceChanged {
                        window_id,
                        workspace,
                    }),
                );
            }
        }
        MuxNotification::PaneFocused(pane_id) => {
            send_pdu(
                write_tx,
                Pdu::PaneFocused(onlyterm_codec::PaneFocused { pane_id }),
            );
        }
        MuxNotification::TabReflowed(tab_id) => {
            send_pdu(
                write_tx,
                Pdu::TabReflowed(onlyterm_codec::TabReflowed { tab_id }),
            );
        }
        MuxNotification::TabTitleChanged { tab_id, title } => {
            send_pdu(
                write_tx,
                Pdu::TabTitleChanged(onlyterm_codec::TabTitleChanged { tab_id, title }),
            );
        }
        MuxNotification::WindowTitleChanged { window_id, title } => {
            send_pdu(
                write_tx,
                Pdu::WindowTitleChanged(onlyterm_codec::WindowTitleChanged { window_id, title }),
            );
        }
        MuxNotification::WorkspaceRenamed {
            old_workspace,
            new_workspace,
        } => {
            send_pdu(
                write_tx,
                Pdu::RenameWorkspace(onlyterm_codec::RenameWorkspace {
                    old_workspace,
                    new_workspace,
                }),
            );
        }
        MuxNotification::PaneAdded(_) => {}
        MuxNotification::SaveToDownloads { .. } => {}
        MuxNotification::WindowRemoved(_) => {}
        MuxNotification::WindowCreated(_) => {}
        MuxNotification::WindowInvalidated(_) => {}
        MuxNotification::ActiveWorkspaceChanged(_) => {}
        MuxNotification::Empty => {}
    }
}

/// Helper to send a unilateral PDU (serial 0) to the write channel.
fn send_pdu(write_tx: &smol::channel::Sender<DecodedPdu>, pdu: Pdu) {
    // A client that does not read has its connection closed there.
    let _ = queue_for_client(write_tx, DecodedPdu { serial: 0, pdu });
}

/// Queues a PDU for the client. When the client has not read what is already
/// waiting, the queue is closed: the writer task writes what it holds and ends,
/// and with it the connection.
fn queue_for_client(write_tx: &Sender<DecodedPdu>, pdu: DecodedPdu) -> anyhow::Result<()> {
    match write_tx.try_send(pdu) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => {
            write_tx.close();
            log::error!(
                "closing the connection of a client that does not read: \
                 {MAX_QUEUED} PDUs are waiting for it"
            );
            anyhow::bail!("the client does not read its replies")
        }
        Err(TrySendError::Closed(_)) => anyhow::bail!("the connection is closed"),
    }
}

/// The subscriber of the mux notifications of a connection. It returns whether
/// it stays subscribed. A notification that cannot be queued is not skipped,
/// since the client would then show a state that is out of date; the
/// connection is closed instead.
fn queue_notification(notif_tx: &Sender<MuxNotification>, notification: MuxNotification) -> bool {
    match notif_tx.try_send(notification) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            notif_tx.close();
            log::error!(
                "closing the connection of a client that does not keep up: \
                 {MAX_QUEUED} notifications are waiting"
            );
            false
        }
        Err(TrySendError::Closed(_)) => false,
    }
}

#[cfg(test)]
mod tests;
