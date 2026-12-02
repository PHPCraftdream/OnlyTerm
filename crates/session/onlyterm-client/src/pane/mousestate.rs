use super::mouse_queue::MouseQueue;
use crate::client::Client;
use onlyterm_codec::*;
use onlyterm_mux::tab::TabId;
use onlyterm_term::MouseEvent;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct MouseState {
    pending: AtomicBool,
    queue: MouseQueue,
    client: Client,
    remote_pane_id: TabId,
}

impl MouseState {
    pub fn new(remote_pane_id: TabId, client: Client) -> Self {
        Self {
            remote_pane_id,
            client,
            pending: AtomicBool::new(false),
            queue: MouseQueue::default(),
        }
    }

    pub fn append(&mut self, event: MouseEvent) {
        self.queue.append(event);
    }

    fn pop(&mut self) -> Option<MouseEvent> {
        if !self.pending.load(Ordering::SeqCst) {
            self.queue.pop_front()
        } else {
            None
        }
    }

    pub fn next(state: Arc<Mutex<Self>>) -> bool {
        let mut mouse = state.lock();
        if let Some(event) = mouse.pop() {
            let client = mouse.client.clone();

            let state = Arc::clone(&state);
            mouse.pending.store(true, Ordering::SeqCst);
            let remote_pane_id = mouse.remote_pane_id;

            onlyterm_promise::spawn::spawn(async move {
                client
                    .mouse_event(SendMouseEvent {
                        pane_id: remote_pane_id,
                        event,
                    })
                    .await
                    .ok();

                let mouse = state.lock();
                mouse.pending.store(false, Ordering::SeqCst);
                drop(mouse);

                Self::next(Arc::clone(&state));
                Ok::<(), anyhow::Error>(())
            })
            .detach();
            true
        } else {
            false
        }
    }
}
