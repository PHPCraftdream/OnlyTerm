use super::*;
use smol::channel::bounded;

fn reply(serial: u64) -> DecodedPdu {
    DecodedPdu {
        serial,
        pdu: Pdu::PaneFocused(onlyterm_codec::PaneFocused { pane_id: 1 }),
    }
}

#[test]
fn replies_are_queued_in_order_while_the_client_reads() {
    let (tx, rx) = bounded(MAX_QUEUED);

    for serial in 1..=3 {
        queue_for_client(&tx, reply(serial)).expect("room for it");
    }

    for serial in 1..=3 {
        assert_eq!(rx.try_recv().unwrap().serial, serial);
    }
    assert!(!tx.is_closed());
}

#[test]
fn a_client_that_does_not_read_has_its_connection_closed() {
    let (tx, rx) = bounded(MAX_QUEUED);
    for serial in 1..=MAX_QUEUED as u64 {
        queue_for_client(&tx, reply(serial)).expect("room for it");
    }

    let err = queue_for_client(&tx, reply(0)).expect_err("no room for more");

    assert!(err.to_string().contains("does not read"), "{err}");
    assert!(tx.is_closed(), "the writer is told to end");
    // What was queued is still written, and then the writer ends.
    let mut written = 0;
    while let Ok(pdu) = smol::block_on(rx.recv()) {
        written += 1;
        assert_eq!(pdu.serial, written);
    }
    assert_eq!(written, MAX_QUEUED as u64);
    assert!(
        queue_for_client(&tx, reply(1)).is_err(),
        "closed stays closed"
    );
}

#[test]
fn unilateral_pdus_close_the_connection_of_a_client_that_does_not_read() {
    let (tx, _rx) = bounded(2);
    send_pdu(
        &tx,
        Pdu::PaneFocused(onlyterm_codec::PaneFocused { pane_id: 1 }),
    );
    send_pdu(
        &tx,
        Pdu::PaneFocused(onlyterm_codec::PaneFocused { pane_id: 2 }),
    );
    assert!(!tx.is_closed());

    send_pdu(
        &tx,
        Pdu::PaneFocused(onlyterm_codec::PaneFocused { pane_id: 3 }),
    );

    assert!(tx.is_closed());
}

#[test]
fn notifications_stay_subscribed_while_they_are_handled() {
    let (tx, rx) = bounded(MAX_QUEUED);

    assert!(queue_notification(&tx, MuxNotification::Empty));
    assert!(queue_notification(&tx, MuxNotification::Empty));

    assert_eq!(rx.len(), 2);
    assert!(!tx.is_closed());
}

#[test]
fn a_notification_that_does_not_fit_closes_the_connection() {
    let (tx, rx) = bounded(MAX_QUEUED);
    for _ in 0..MAX_QUEUED {
        assert!(queue_notification(&tx, MuxNotification::Empty));
    }

    let stays_subscribed = queue_notification(&tx, MuxNotification::Empty);

    assert!(!stays_subscribed);
    assert!(
        tx.is_closed(),
        "the notification task ends with the connection"
    );
    assert_eq!(rx.len(), MAX_QUEUED, "what was queued is still handled");
}
