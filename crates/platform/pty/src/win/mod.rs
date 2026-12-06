use crate::{Child, ChildKiller, ExitStatus};
use anyhow::Context as _;
use std::io::{Error as IoError, Result as IoResult};
use std::os::windows::io::AsRawHandle;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use winapi::shared::minwindef::DWORD;
use winapi::um::minwinbase::STILL_ACTIVE;
use winapi::um::processthreadsapi::*;
use winapi::um::synchapi::WaitForSingleObject;
use winapi::um::winbase::INFINITE;

pub mod conpty;
pub mod detach;
mod procthreadattr;
mod pseudocon;

use filedescriptor::OwnedHandle;

/// How long to wait for the child to exit on its own (eg. because the pty
/// was already closed, or the process is shutting down for an unrelated
/// reason) before forcefully terminating it (and any surviving descendants
/// via the Job Object).
///
/// This used to also send CTRL_BREAK_EVENT as a "polite" first step, which
/// required creating the child with CREATE_NEW_PROCESS_GROUP so the signal
/// could be scoped to just this child. That flag has a Windows-documented
/// side effect: processes created with it stop receiving CTRL_C_EVENT (ie.
/// the user's physical Ctrl+C) entirely, only CTRL_BREAK_EVENT reaches them.
/// That silently broke Ctrl+C for everything running in the pane, which is
/// far more important than a slightly gentler kill sequence, so the
/// CTRL_BREAK_EVENT step and CREATE_NEW_PROCESS_GROUP were both removed.
const GRACEFUL_KILL_TIMEOUT_MS: DWORD = 5000;

/// Handle to the Windows Job Object that a child (and any descendants it
/// spawns) is assigned to, shared between a `WinChild` and any
/// `WinChildKiller`s split out from it via `clone_killer()`. While
/// `kill_on_close` is set the job carries `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`,
/// so closing this handle force-kills every process still assigned to it,
/// grandchildren that a direct `TerminateProcess` on the main process handle
/// would not reach. It is off by default: closing a pane ends the shell and
/// leaves what the user started running.
///
/// This is shared (`Arc<Mutex<..>>>`) rather than owned outright by
/// `WinChild` because the actual kill in normal pane-close operation goes
/// through a `WinChildKiller` split out via `clone_killer()` (see
/// `onlyterm_mux::localpane::split_child`), not through `WinChild::kill()` directly.
/// Whichever kill path runs takes the handle out of the `Option` so the
/// job is only ever closed once.
#[derive(Debug, Default)]
struct JobState {
    handle: Option<OwnedHandle>,
    preserve_root: bool,
    /// What the job does with its processes when `handle` closes.
    kill_on_close: bool,
}

impl JobState {
    fn new(handle: Option<OwnedHandle>, kill_on_close: bool) -> Self {
        Self {
            handle,
            preserve_root: false,
            kill_on_close,
        }
    }

    /// Changes what closing the job does to the processes in it, now.
    fn set_kill_on_close(&mut self, kill: bool) -> anyhow::Result<()> {
        let job = self
            .handle
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("The pane is closing"))?;
        pseudocon::set_kill_on_close(job.as_raw_handle() as _, kill)?;
        self.kill_on_close = kill;
        Ok(())
    }

    fn take(&mut self) -> Option<OwnedHandle> {
        self.handle.take()
    }
}

type SharedJobHandle = Arc<Mutex<JobState>>;

static REQUIRE_JOB_OBJECT: AtomicBool = AtomicBool::new(false);

/// Require atomic Job Object assignment for every later PTY child in this process.
#[doc(hidden)]
pub fn require_job_object_for_children() {
    REQUIRE_JOB_OBJECT.store(true, Ordering::SeqCst);
}

fn job_object_required() -> bool {
    REQUIRE_JOB_OBJECT.load(Ordering::SeqCst)
}

#[derive(Debug)]
pub struct WinChild {
    proc: Mutex<OwnedHandle>,
    job: SharedJobHandle,
    /// The one thread that waits for the process to exit, once the child has
    /// been polled as a future; it wakes whoever polled last.
    exit_waiter: Option<ExitWaiter>,
}

/// Where the waiter thread finds the waker to wake.
type ExitWaiter = Arc<Mutex<Option<std::task::Waker>>>;

impl WinChild {
    fn is_complete(&mut self) -> IoResult<Option<ExitStatus>> {
        let mut status: DWORD = 0;
        let proc = self.proc.lock().unwrap().try_clone().unwrap();
        // SAFETY: `proc` is a duplicated, valid process handle. `&mut status`
        // is a valid `*mut DWORD`.
        let res = unsafe { GetExitCodeProcess(proc.as_raw_handle() as _, &mut status) };
        if res != 0 {
            if status == STILL_ACTIVE {
                Ok(None)
            } else {
                Ok(Some(ExitStatus::with_exit_code(status)))
            }
        } else {
            Ok(None)
        }
    }

    fn do_kill(&mut self) -> IoResult<()> {
        let mut job_state = self.job.lock().unwrap();
        if job_state.preserve_root {
            drop(job_state.take());
            return Ok(());
        }
        let cloned = self.proc.lock().unwrap().try_clone();
        let proc = match cloned {
            Ok(proc) => proc,
            Err(error) => {
                let job = job_state.take();
                drop(job);
                return Err(IoError::other(format!("Failed to clone handle: {}", error)));
            }
        };
        // Take the job handle out so that we own its lifetime for the
        // duration of the background thread below; there's nothing else
        // that needs it once a kill has been requested.
        let job = job_state.take();
        drop(job_state);
        std::thread::spawn(move || {
            kill_gracefully_then_forcefully(proc, job);
        });
        Ok(())
    }
}

/// Give the child up to `GRACEFUL_KILL_TIMEOUT_MS` to exit on its own, then
/// forcefully terminate it and close the Job Object handle (if we have one).
/// When the job is set to kill on close (see `JobState`), closing it also
/// force-kills any surviving descendant processes, whether or not the child
/// exited on its own within the timeout; otherwise they are left running.
///
/// This runs on a background thread (spawned by `do_kill`/`WinChildKiller::kill`)
/// so blocking here for up to 5 seconds does not stall the GUI/mux thread.
fn kill_gracefully_then_forcefully(proc: OwnedHandle, job: Option<OwnedHandle>) {
    // SAFETY: `proc` is a duplicated, valid process handle.
    let wait_result =
        unsafe { WaitForSingleObject(proc.as_raw_handle() as _, GRACEFUL_KILL_TIMEOUT_MS) };
    const WAIT_OBJECT_0: DWORD = 0;
    if wait_result != WAIT_OBJECT_0 {
        // Still running after the grace period: escalate to a forceful
        // kill of the direct child.
        // SAFETY: `proc` is a valid process handle.
        unsafe { TerminateProcess(proc.as_raw_handle() as _, 1) };
    }

    // OwnedHandle closes the job exactly once and reaps assigned descendants.
    drop(job);
}

impl ChildKiller for WinChild {
    fn kill(&mut self) -> IoResult<()> {
        self.do_kill().ok();
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        // Duplicating the process handle is a fallible kernel operation
        // (eg: handle table exhaustion). `clone_killer` has an infallible
        // signature, so rather than panicking here (which used to bring
        // down the whole process just because a `ChildKiller` was cloned;
        // see wezterm/wezterm#5107) we degrade gracefully: produce a
        // killer with no process handle, which can still close its Job.
        let proc = self.proc.lock().unwrap().try_clone().ok();
        if proc.is_none() {
            log::warn!(
                "WinChild::clone_killer: failed to duplicate the process \
                 handle; the returned killer will rely on its Job Object"
            );
        }
        Box::new(WinChildKiller {
            proc,
            job: Arc::clone(&self.job),
        })
    }
}

#[derive(Debug)]
pub struct WinChildKiller {
    proc: Option<OwnedHandle>,
    job: SharedJobHandle,
}

impl ChildKiller for WinChildKiller {
    fn kill(&mut self) -> IoResult<()> {
        let mut job_state = self.job.lock().unwrap();
        if job_state.preserve_root {
            drop(job_state.take());
            return Ok(());
        }
        let proc = match &self.proc {
            Some(proc) => match proc.try_clone() {
                Ok(proc) => proc,
                Err(error) => {
                    let job = job_state.take();
                    drop(job);
                    return Err(IoError::other(format!("Failed to clone handle: {}", error)));
                }
            },
            None => {
                let job = job_state.take();
                drop(job);
                return Ok(());
            }
        };
        // Take the job handle out so that we own its lifetime for the
        // duration of the background thread below; there's nothing else
        // that needs it once a kill has been requested. This also ensures
        // the job is only ever closed once, even if `kill()` is called
        // more than once or from multiple cloned killers.
        let job = job_state.take();
        drop(job_state);
        std::thread::spawn(move || {
            kill_gracefully_then_forcefully(proc, job);
        });
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        let proc = self.proc.as_ref().and_then(|proc| proc.try_clone().ok());
        Box::new(WinChildKiller {
            proc,
            job: Arc::clone(&self.job),
        })
    }
}

impl Child for WinChild {
    fn try_wait(&mut self) -> IoResult<Option<ExitStatus>> {
        self.is_complete()
    }

    fn wait(&mut self) -> IoResult<ExitStatus> {
        if let Ok(Some(status)) = self.try_wait() {
            return Ok(status);
        }
        let proc = self.proc.lock().unwrap().try_clone().unwrap();
        // SAFETY: `proc` is a duplicated, valid process handle.
        unsafe {
            WaitForSingleObject(proc.as_raw_handle() as _, INFINITE);
        }
        let mut status: DWORD = 0;
        // SAFETY: `proc` is a valid process handle; `&mut status` is valid.
        let res = unsafe { GetExitCodeProcess(proc.as_raw_handle() as _, &mut status) };
        if res != 0 {
            Ok(ExitStatus::with_exit_code(status))
        } else {
            Err(IoError::last_os_error())
        }
    }

    fn process_id(&self) -> Option<u32> {
        // SAFETY: The handle is valid for the lifetime of `WinChild`.
        let res = unsafe { GetProcessId(self.proc.lock().unwrap().as_raw_handle() as _) };
        if res == 0 {
            None
        } else {
            Some(res)
        }
    }

    fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        let proc = self.proc.lock().unwrap();
        Some(proc.as_raw_handle())
    }
}

impl std::future::Future for WinChild {
    type Output = anyhow::Result<ExitStatus>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<anyhow::Result<ExitStatus>> {
        match self.is_complete() {
            Ok(Some(status)) => Poll::Ready(Ok(status)),
            Err(err) => Poll::Ready(Err(err).context("Failed to retrieve process exit status")),
            Ok(None) => {
                match &self.exit_waiter {
                    // The thread is there already: only who it wakes changes.
                    Some(slot) => *slot.lock().unwrap() = Some(cx.waker().clone()),
                    None => {
                        let slot: ExitWaiter = Arc::new(Mutex::new(Some(cx.waker().clone())));
                        // The thread owns this copy of the handle and keeps it
                        // open until the wait is over (`OwnedHandle` is `Send`).
                        let proc = self.proc.lock().unwrap().try_clone()?;
                        let waiter = Arc::clone(&slot);
                        std::thread::spawn(move || {
                            // SAFETY: `proc` is a duplicated, valid process handle
                            // that this thread owns, so it is open for the whole
                            // of the wait.
                            unsafe {
                                WaitForSingleObject(proc.as_raw_handle() as _, INFINITE);
                            }
                            if let Some(waker) = waiter.lock().unwrap().take() {
                                waker.wake();
                            }
                        });
                        self.exit_waiter = Some(slot);
                    }
                }
                Poll::Pending
            }
        }
    }
}

#[cfg(test)]
mod waiter_tests {
    use super::*;
    use std::future::Future;
    use std::os::windows::io::{FromRawHandle, IntoRawHandle};
    use std::process::{Command, Stdio};

    fn child_of(command: &mut Command) -> WinChild {
        let child = command.spawn().expect("spawning the test child");
        // SAFETY: the handle of a std `Child` is a process handle that is
        // owned by it; `into_raw_handle` gives that ownership up.
        let proc = unsafe { OwnedHandle::from_raw_handle(child.into_raw_handle()) };
        WinChild {
            proc: Mutex::new(proc),
            job: Arc::new(Mutex::new(JobState::new(None, false))),
            exit_waiter: None,
        }
    }

    /// The wait for a process that runs for a second costs two polls: one that
    /// finds it running, and the one that its exit wakes. A waiter that waits
    /// on a handle that is already closed wakes at once, and the future is
    /// polled again and again (a thread each time) until the process is over.
    #[test]
    fn waiting_for_a_child_is_two_polls_not_a_spin() {
        let mut child = child_of(
            Command::new("ping")
                .args(["-n", "2", "127.0.0.1"])
                .stdout(Stdio::null()),
        );

        let mut polls = 0u32;
        let status = futures::executor::block_on(futures::future::poll_fn(|cx| {
            polls += 1;
            Pin::new(&mut child).poll(cx)
        }));

        assert!(status.is_ok(), "{status:?}");
        assert!(polls <= 4, "the child was polled {polls} times");
    }

    #[test]
    fn polling_again_before_the_exit_starts_no_second_thread() {
        let mut child = child_of(
            Command::new("ping")
                .args(["-n", "2", "127.0.0.1"])
                .stdout(Stdio::null()),
        );
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);

        assert!(Pin::new(&mut child).poll(&mut cx).is_pending());
        let first = child.exit_waiter.as_ref().map(Arc::as_ptr);
        assert!(Pin::new(&mut child).poll(&mut cx).is_pending());
        let second = child.exit_waiter.as_ref().map(Arc::as_ptr);

        assert!(first.is_some());
        assert_eq!(first, second, "the same waiter serves both polls");
        let _ = child.wait();
    }
}
