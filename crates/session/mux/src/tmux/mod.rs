use crate::activity::Activity;
use crate::domain::{alloc_domain_id, Domain, DomainId, DomainState, SplitSource};
use crate::pane::{Pane, PaneId};
use crate::tab::{SplitRequest, Tab, TabId};
use crate::tmux::commands::{
    ListAllPanes, ListAllWindows, ListCommands, NewWindow, SplitPane, TmuxCommand,
};
use crate::window::WindowId;
use crate::{Mux, MuxWindowBuilder};
use anyhow::Context as _;
use async_trait::async_trait;
use filedescriptor::FileDescriptor;
use onlyterm_term::TerminalSize;
use parking_lot::{Condvar, Mutex};
use portable_pty::CommandBuilder;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use termwiz::tmux_cc::*;

/// How much output of a pane that is not attached yet is kept for it. Past
/// that the oldest output is dropped.
const MAX_BACKLOG_BYTES: usize = 1024 * 1024;

pub mod commands;
pub(crate) mod pty;

#[cfg(test)]
mod tests;

#[derive(PartialEq, Eq, Debug, Copy, Clone)]
pub enum AttachState {
    Init,
    Done,
}

#[derive(PartialEq, Eq, Debug, Copy, Clone)]
enum State {
    WaitForInitialGuard,
    Idle,
    WaitingForResponse,
    Exit,
}

#[allow(dead_code)]
#[derive(Debug)]
pub(crate) struct TmuxRemotePane {
    // members for local
    pub local_pane_id: PaneId,
    pub output_write: FileDescriptor,
    pub active_lock: Arc<(Mutex<bool>, Condvar)>,
    // members sync with remote
    pub session_id: TmuxSessionId,
    pub window_id: TmuxWindowId,
    pub pane_id: TmuxPaneId,
    pub cursor_x: u64,
    pub cursor_y: u64,
    pub pane_width: u64,
    pub pane_height: u64,
    pub pane_left: u64,
    pub pane_top: u64,
}

pub(crate) type RefTmuxRemotePane = Arc<Mutex<TmuxRemotePane>>;

/// As a remote TmuxTab, keeping the TmuxPanes ID
/// within the remote tab.
#[allow(dead_code)]
pub(crate) struct TmuxTab {
    pub tab_id: TabId, // local tab ID
    pub tmux_window_id: TmuxWindowId,
    pub layout_csum: String,
    pub panes: HashSet<TmuxPaneId>, // tmux panes within tmux window
}

pub(crate) type TmuxCmdQueue = VecDeque<Box<dyn TmuxCommand>>;
pub(crate) struct TmuxDomainState {
    pub pane_id: PaneId,     // ID of the original pane
    pub domain_id: DomainId, // ID of TmuxDomain
    state: Mutex<State>,
    pub cmd_queue: Arc<Mutex<TmuxCmdQueue>>,
    pub gui_window: Mutex<Option<MuxWindowBuilder>>,
    pub gui_tabs: Mutex<HashMap<TmuxWindowId, TmuxTab>>,
    pub remote_panes: Mutex<HashMap<TmuxPaneId, RefTmuxRemotePane>>,
    pub tmux_session: Mutex<Option<TmuxSessionId>>,
    pub support_commands: Mutex<HashMap<String, String>>,
    pub attach_state: Mutex<AttachState>,
    pending_splits: Mutex<VecDeque<onlyterm_promise::Promise<TmuxPaneId>>>,
    pub backlog: Mutex<HashMap<TmuxPaneId, Vec<u8>>>,
    /// Whether the domain has its subscription to the mux notifications.
    subscribed: AtomicBool,
}

/// The pane is gone from the session: whoever waits for its process to end
/// is let go.
pub(crate) fn release_remote_pane(pane: &RefTmuxRemotePane) {
    let active_lock = Arc::clone(&pane.lock().active_lock);
    let (lock, condvar) = &*active_lock;
    *lock.lock() = true;
    condvar.notify_all();
}

pub struct TmuxDomain {
    pub(crate) inner: Arc<TmuxDomainState>,
}

impl TmuxDomainState {
    pub fn advance(&self, events: &[Event]) {
        for event in events.iter() {
            let state = *self.state.lock();
            log::debug!("tmux: {:?} in state {:?}", event, state);
            match event {
                // Tmux generic events
                Event::Guarded(response) => match state {
                    State::WaitForInitialGuard => {
                        *self.state.lock() = State::Idle;
                    }
                    State::WaitingForResponse => {
                        let mut cmd_queue = self.cmd_queue.as_ref().lock();
                        if let Some(cmd) = cmd_queue.pop_front() {
                            let domain_id = self.domain_id;
                            *self.state.lock() = State::Idle;
                            let resp = response.clone();
                            onlyterm_promise::spawn::spawn_into_main_thread(async move {
                                if let Err(err) = cmd.process_result(domain_id, &resp) {
                                    log::error!("Tmux processing command result error: {}", err);
                                }
                            })
                            .detach();
                        }
                    }
                    State::Idle => {}
                    State::Exit => {}
                },

                // Tmux specific events
                Event::ConfigError { error } => {
                    // tmux config file error, not our fault, just log it and go
                    log::warn!("tmux configuration error: {error}");
                }
                Event::Exit { reason: _ } => {
                    self.release_on_exit();

                    // Force to quit the tmux mode
                    let pane_id = self.pane_id;
                    onlyterm_promise::spawn::spawn_into_main_thread_with_low_priority(async move {
                        if let Some(x) = Mux::get().get_pane(pane_id) {
                            let _ = write!(x.writer(), "\n\n");
                        }
                    })
                    .detach();

                    return;
                }
                Event::LayoutChange {
                    window,
                    layout,
                    visible_layout: _,
                    raw_flags: _,
                } => {
                    let mut cmd_queue = self.cmd_queue.as_ref().lock();
                    cmd_queue.push_back(Box::new(ListAllPanes {
                        window_id: *window,
                        prune: true,
                        layout_csum: if let Some(l) = layout.get(0..4) {
                            l.to_string()
                        } else {
                            "".to_string()
                        },
                    }));
                }
                Event::Output { pane, text } => {
                    let pane_map = self.remote_panes.lock();
                    if let Some(ref_pane) = pane_map.get(pane) {
                        let mut tmux_pane = ref_pane.lock();
                        if let Err(err) = tmux_pane.output_write.write_all(text) {
                            log::error!("Failed to write tmux data to output: {:#}", err);
                        }
                    } else {
                        // the output may come early then pane is ready, in this case we
                        // backlog it
                        self.add_to_backlog(*pane, text);
                        log::debug!("Tmux pane {} havn't been attached", pane);
                    }
                }
                Event::SessionChanged { session, name: _ } => {
                    *self.tmux_session.lock() = Some(*session);
                    self.cmd_queue
                        .as_ref()
                        .lock()
                        .push_back(Box::new(ListCommands));

                    self.subscribe_notification();
                    log::info!("tmux session changed:{}", session);
                }
                Event::WindowAdd { window } => {
                    // Only handle the new tab, the first empty window handled by sync_window_state
                    if !self.gui_window.lock().is_none() {
                        // Read the session first: its lock is not held while
                        // the queue is taken.
                        let session = *self.tmux_session.lock();
                        if let Some(session) = session {
                            let mut cmd_queue = self.cmd_queue.as_ref().lock();
                            cmd_queue.push_back(Box::new(ListAllWindows {
                                session_id: session,
                                window_id: Some(*window),
                            }));
                            log::info!("tmux window add: {}:{}", session, window);
                        }
                    }
                }
                Event::WindowClose { window } => {
                    let _ = self.remove_detached_window(*window);
                }
                Event::WindowPaneChanged { window, pane } => {
                    // The tmux 2.7 WindowPaneChanged event comes early than WindowAdd, we need to
                    // skip it
                    if !self.check_window_attached(*window) {
                        continue;
                    }

                    // Split pane
                    if !self.check_pane_attached(*window, *pane) {
                        self.complete_oldest_split(*pane);
                    }
                    log::info!("tmux window pane changed: {}:{}", window, pane);
                }
                Event::WindowRenamed { window, name } => {
                    let gui_tabs = self.gui_tabs.lock();
                    if let Some(x) = gui_tabs.get(window) {
                        let mux = Mux::get();
                        if let Some(tab) = mux.get_tab(x.tab_id) {
                            tab.set_title(&name.to_string());
                        }
                    }
                }
                Event::UnlinkedWindowClose { window } => {
                    let _ = self.remove_detached_window(*window);
                }
                _ => {}
            }
        }

        // send pending commands to tmux
        let cmd_queue = self.cmd_queue.as_ref().lock();
        if *self.state.lock() == State::Idle && !cmd_queue.is_empty() {
            TmuxDomainState::schedule_send_next_command(self.domain_id);
        }
    }

    /// send next command at the front of cmd_queue.
    /// must be called inside main thread
    fn send_next_command(&self) {
        if *self.state.lock() != State::Idle {
            return;
        }
        let domain_id = self.domain_id;
        let Some(cmd) = self.prepare_next_command(|first| first.get_command(domain_id)) else {
            return;
        };
        log::debug!("sending cmd {:?}", cmd);
        let mux = Mux::get();
        if let Some(pane) = mux.get_pane(self.pane_id) {
            let mut writer = pane.writer();
            let _ = write!(writer, "{}", cmd);
        }
        *self.state.lock() = State::WaitingForResponse;
    }

    /// Finds the first queued command that has something to send and returns
    /// what `prepare` made of it; commands with nothing to send are dropped.
    /// The command stays first in the queue, for the response to take it.
    ///
    /// `prepare` runs without the queue locked: it takes the locks of the pane
    /// map, the tabs and the supported commands, which other threads hold while
    /// they wait for the queue.
    fn prepare_next_command(
        &self,
        mut prepare: impl FnMut(&dyn TmuxCommand) -> String,
    ) -> Option<String> {
        loop {
            let first = self.cmd_queue.as_ref().lock().pop_front()?;
            let cmd = prepare(&*first);
            if cmd.is_empty() {
                continue;
            }
            let mut cmd_queue = self.cmd_queue.as_ref().lock();
            if *self.state.lock() == State::Exit {
                // The session ended while the command was prepared: nothing
                // is sent, and the queue stays as the exit left it.
                return None;
            }
            cmd_queue.push_front(first);
            return Some(cmd);
        }
    }

    /// The session is over: nothing will answer what is queued or waited for.
    /// No lock is held while another one is taken.
    fn release_on_exit(&self) {
        *self.state.lock() = State::Exit;
        // The pane map is let go of before the panes are woken and before the
        // queue is touched.
        let panes: Vec<RefTmuxRemotePane> = self.remote_panes.lock().values().cloned().collect();
        for pane in &panes {
            release_remote_pane(pane);
        }
        self.cmd_queue.as_ref().lock().clear();
        // A dropped promise fails its future: the splits that wait for a pane
        // that will not come are told so.
        let splits = std::mem::take(&mut *self.pending_splits.lock());
        drop(splits);
    }

    /// Keeps output that came before its pane was attached, after what came
    /// before it: a second block does not replace the first. What is kept is
    /// limited; past the limit the oldest output goes.
    fn add_to_backlog(&self, pane: TmuxPaneId, text: &[u8]) {
        let mut backlog = self.backlog.lock();
        let kept = backlog.entry(pane).or_default();
        kept.extend_from_slice(text);
        if kept.len() > MAX_BACKLOG_BYTES {
            let excess = kept.len() - MAX_BACKLOG_BYTES;
            kept.drain(..excess);
            log::warn!("tmux pane {pane}: more than {MAX_BACKLOG_BYTES} bytes of output came before the pane was attached; the oldest was dropped");
        }
    }

    /// Asks tmux for a split and returns the future of the pane that comes of it.
    pub(crate) fn request_split(
        &self,
        tab: TabId,
        pane_id: PaneId,
        split_request: SplitRequest,
    ) -> anyhow::Result<onlyterm_promise::Future<TmuxPaneId>> {
        let mut promise = onlyterm_promise::Promise::new();
        let future = promise.get_future().expect("a new promise has its future");
        let mut pending_splits = self.pending_splits.lock();
        anyhow::ensure!(
            *self.state.lock() != State::Exit,
            "the tmux session has ended"
        );
        self.split_tmux_pane(tab, pane_id, split_request)?;
        pending_splits.push_back(promise);
        Ok(future)
    }

    /// A pane came up for the oldest split: commands are answered in the order
    /// they were sent, so that is the split it belongs to.
    pub(crate) fn complete_oldest_split(&self, pane: TmuxPaneId) {
        let promise = self.pending_splits.lock().pop_front();
        if let Some(mut promise) = promise {
            promise.ok(pane);
        }
    }

    /// tmux refused the oldest split: its waiter gets the error.
    pub(crate) fn fail_oldest_split(&self, error: anyhow::Error) {
        let promise = self.pending_splits.lock().pop_front();
        if let Some(mut promise) = promise {
            promise.err(error);
        }
    }

    /// schedule a `send_next_command` into main thread
    pub fn schedule_send_next_command(domain_id: usize) {
        onlyterm_promise::spawn::spawn_into_main_thread(async move {
            let mux = Mux::get();
            if let Some(domain) = mux.get_domain(domain_id) {
                if let Some(tmux_domain) = domain.downcast_ref::<TmuxDomain>() {
                    tmux_domain.send_next_command();
                }
            }
        })
        .detach();
    }

    /// create a standalone window for tmux tabs
    pub fn create_gui_window(&self) {
        if self.gui_window.lock().is_none() {
            let mux = Mux::get();
            let window_builder =
                if let Some((_domain, window_id, _tab)) = mux.resolve_pane_id(self.pane_id) {
                    MuxWindowBuilder {
                        window_id,
                        activity: Some(Activity::new()),
                        notified: false,
                    }
                } else {
                    mux.new_empty_window(
                        None, /* TODO: pass session here */
                        None, /* position */
                    )
                };

            log::info!("Tmux create window id {}", window_builder.window_id);
            {
                let mut window_id = self.gui_window.lock();
                *window_id = Some(window_builder); // keep the builder so it won't be purged
            }
        };
    }

    /// create a tmux window
    pub fn create_tmux_window(&self) {
        let mut cmd_queue = self.cmd_queue.as_ref().lock();
        cmd_queue.push_back(Box::new(NewWindow));
        TmuxDomainState::schedule_send_next_command(self.domain_id);
    }

    /// split the tmux pane
    pub fn split_tmux_pane(
        &self,
        _tab: TabId,
        pane_id: PaneId,
        split_request: SplitRequest,
    ) -> anyhow::Result<()> {
        let tmux_pane_id = self
            .remote_panes
            .lock()
            .iter()
            .find(|(_, ref_pane)| ref_pane.lock().local_pane_id == pane_id)
            .map(|p| p.1.lock().pane_id);

        if let Some(id) = tmux_pane_id {
            let mut cmd_queue = self.cmd_queue.as_ref().lock();
            cmd_queue.push_back(Box::new(SplitPane {
                pane_id: id,
                direction: split_request.direction,
            }));
            TmuxDomainState::schedule_send_next_command(self.domain_id);
            Ok(())
        } else {
            anyhow::bail!("Could not find the tmux pane peer for local pane: {pane_id}");
        }
    }
}

impl TmuxDomain {
    pub fn new(pane_id: PaneId) -> Self {
        let domain_id = alloc_domain_id();
        let cmd_queue = VecDeque::new();
        let inner = Arc::new(TmuxDomainState {
            domain_id,
            pane_id,
            // parser,
            state: Mutex::new(State::WaitForInitialGuard),
            cmd_queue: Arc::new(Mutex::new(cmd_queue)),
            gui_window: Mutex::new(None),
            gui_tabs: Mutex::new(HashMap::default()),
            remote_panes: Mutex::new(HashMap::default()),
            tmux_session: Mutex::new(None),
            support_commands: Mutex::new(HashMap::default()),
            attach_state: Mutex::new(AttachState::Init),
            pending_splits: Mutex::new(VecDeque::default()),
            backlog: Mutex::new(HashMap::default()),
            subscribed: AtomicBool::new(false),
        });

        Self { inner }
    }

    fn send_next_command(&self) {
        self.inner.send_next_command();
    }
}

#[async_trait(?Send)]
impl Domain for TmuxDomain {
    async fn spawn(
        &self,
        _size: TerminalSize,
        _command: Option<CommandBuilder>,
        _command_dir: Option<String>,
        _window: WindowId,
    ) -> anyhow::Result<Arc<Tab>> {
        self.inner.create_tmux_window();
        // This is intention, we would not return a Tab, since we don't have now!
        // We use create_tmux_window to create back end tmux window, then the
        // Tmux WindowAdd event will triage us to do the rest things.
        anyhow::bail!("Intention: we use tmux command to do so");
    }

    async fn split_pane(
        &self,
        _source: SplitSource,
        tab: TabId,
        pane_id: PaneId,
        split_request: SplitRequest,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        let future = self.inner.request_split(tab, pane_id, split_request)?;
        let id = future.await.context("tmux did not make the new pane")?;
        self.inner.split_pane(tab, pane_id, id, split_request)
    }

    async fn spawn_pane(
        &self,
        _size: TerminalSize,
        _command: Option<CommandBuilder>,
        _command_dir: Option<String>,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        anyhow::bail!("Spawn_pane not yet implemented for TmuxDomain");
    }

    fn domain_id(&self) -> DomainId {
        self.inner.domain_id
    }

    fn domain_name(&self) -> &str {
        "tmux"
    }

    async fn attach(&self, _window_id: Option<crate::WindowId>) -> anyhow::Result<()> {
        Ok(())
    }

    fn detachable(&self) -> bool {
        false
    }

    fn detach(&self) -> anyhow::Result<()> {
        anyhow::bail!("detach not implemented for TmuxDomain");
    }

    fn state(&self) -> DomainState {
        DomainState::Attached
    }
}
