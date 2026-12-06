use super::*;
use crate::win::pseudocon::{create_job, create_kill_on_close_job, set_kill_on_close};
use winapi::um::winbase::CREATE_SUSPENDED;

struct TestProcess {
    handle: OwnedHandle,
    _thread: OwnedHandle,
    pid: u32,
}

impl TestProcess {
    fn spawn(job: Option<HANDLE>) -> Self {
        let mut command: Vec<u16> = "cmd.exe /c exit".encode_utf16().chain(Some(0)).collect();
        // SAFETY: Both WinAPI structs contain only zero-valid fields.
        let mut startup: STARTUPINFOEXW = unsafe { mem::zeroed() };
        // SAFETY: The exclusively owned PROCESS_INFORMATION is a zero-valid output.
        let mut info: PROCESS_INFORMATION = unsafe { mem::zeroed() };
        startup.StartupInfo.cb = mem::size_of_val(&startup.StartupInfo) as DWORD;
        // SAFETY: The command is mutable/NUL-terminated and output storage is valid.
        // CREATE_SUSPENDED keeps this owned fixture deterministic and idle.
        let ok = unsafe {
            CreateProcessW(
                ptr::null(),
                command.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                FALSE,
                CREATE_SUSPENDED | CREATE_NO_WINDOW,
                ptr::null_mut(),
                ptr::null(),
                &mut startup.StartupInfo,
                &mut info,
            )
        };
        assert_ne!(
            ok,
            0,
            "Cannot create owned test process: {}",
            io::Error::last_os_error()
        );
        eprintln!("Owned detachment test PID {}", info.dwProcessId);
        // SAFETY: Successful CreateProcessW transferred these two handles to us.
        let handle = unsafe { OwnedHandle::from_raw_handle(info.hProcess as _) };
        // SAFETY: The new thread handle is separately owned by this fixture.
        let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread as _) };
        let child = Self {
            handle,
            _thread: thread,
            pid: info.dwProcessId,
        };
        if let Some(job) = job {
            assign_protected(child.handle.as_raw_handle() as _, job).unwrap();
        }
        child
    }

    fn wait(&self, timeout: DWORD) -> DWORD {
        // SAFETY: This is the exact owned process handle captured at fixture launch.
        unsafe { WaitForSingleObject(self.handle.as_raw_handle() as _, timeout) }
    }
}

impl Drop for TestProcess {
    fn drop(&mut self) {
        if self.wait(0) == WAIT_TIMEOUT {
            // SAFETY: Only this fixture's launched PID is terminated through its
            // original owned handle; no process discovery or image-name kill occurs.
            unsafe { TerminateProcess(self.handle.as_raw_handle() as _, 1) };
            self.wait(5000);
        }
    }
}

#[test]
fn retained_job_preserves_only_protected_processes_until_holder_exits() {
    let root = create_kill_on_close_job().unwrap();
    // SAFETY: Null attributes/name request a new non-inheritable empty job.
    let raw = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
    assert!(!raw.is_null());
    // SAFETY: The newly created job is uniquely owned by this test.
    let protected = unsafe { OwnedHandle::from_raw_handle(raw as _) };
    let selected = TestProcess::spawn(Some(root.as_raw_handle() as _));
    let attached = TestProcess::spawn(Some(root.as_raw_handle() as _));
    assign_protected(
        selected.handle.as_raw_handle() as _,
        protected.as_raw_handle() as _,
    )
    .unwrap();
    let holder = root.try_clone().unwrap();
    drop(root);
    close_attached_processes(holder.as_raw_handle() as _, protected.as_raw_handle() as _).unwrap();
    assert_eq!(attached.wait(5000), WAIT_OBJECT_0);
    assert_eq!(selected.wait(0), WAIT_TIMEOUT);
    drop(holder);
    assert_eq!(selected.wait(5000), WAIT_OBJECT_0);
}

#[test]
fn detachment_rejects_recycled_identity_and_processes_outside_the_pane_job() {
    let root = create_kill_on_close_job().unwrap();
    let inside = TestProcess::spawn(Some(root.as_raw_handle() as _));
    let outside = TestProcess::spawn(None);
    let created = process_created(inside.handle.as_raw_handle() as _).unwrap();
    let stale = ProcessIdentity {
        pid: inside.pid,
        created: created ^ 1,
    };
    assert!(selected_processes(root.as_raw_handle() as _, &[stale]).is_err());
    let foreign = ProcessIdentity {
        pid: outside.pid,
        created: process_created(outside.handle.as_raw_handle() as _).unwrap(),
    };
    assert!(selected_processes(root.as_raw_handle() as _, &[foreign]).is_err());
    assert_eq!(inside.wait(0), WAIT_TIMEOUT);
    assert_eq!(outside.wait(0), WAIT_TIMEOUT);
}

#[test]
fn killer_without_process_handle_still_reaps_its_owned_job_children() {
    use crate::ChildKiller;
    let root = create_kill_on_close_job().unwrap();
    let child = TestProcess::spawn(Some(root.as_raw_handle() as _));
    let mut killer = crate::win::WinChildKiller {
        proc: None,
        job: Arc::new(std::sync::Mutex::new(crate::win::JobState::new(
            Some(root),
            true,
        ))),
    };
    let mut cloned = killer.clone_killer();
    cloned.kill().unwrap();
    assert_eq!(child.wait(5000), WAIT_OBJECT_0);
    killer.kill().unwrap();
}

#[test]
fn closing_a_job_that_does_not_kill_on_close_leaves_its_processes() {
    let job = create_job(false).unwrap();
    let child = TestProcess::spawn(Some(job.as_raw_handle() as _));
    drop(job);
    assert_eq!(
        child.wait(500),
        WAIT_TIMEOUT,
        "the process outlives its job"
    );
}

#[test]
fn closing_a_job_that_kills_on_close_ends_its_processes() {
    let job = create_job(true).unwrap();
    let child = TestProcess::spawn(Some(job.as_raw_handle() as _));
    drop(job);
    assert_eq!(child.wait(5000), WAIT_OBJECT_0);
}

#[test]
fn the_choice_changes_while_the_job_is_open() {
    let job = create_job(false).unwrap();
    let child = TestProcess::spawn(Some(job.as_raw_handle() as _));
    set_kill_on_close(job.as_raw_handle() as _, true).unwrap();
    drop(job);
    assert_eq!(
        child.wait(5000),
        WAIT_OBJECT_0,
        "switched on: ended with the job"
    );

    let job = create_job(true).unwrap();
    let child = TestProcess::spawn(Some(job.as_raw_handle() as _));
    set_kill_on_close(job.as_raw_handle() as _, false).unwrap();
    drop(job);
    assert_eq!(child.wait(500), WAIT_TIMEOUT, "switched off: left running");
}

#[test]
fn a_pane_job_state_applies_and_reports_the_choice() {
    let job = create_job(false).unwrap();
    let child = TestProcess::spawn(Some(job.as_raw_handle() as _));
    let mut state = crate::win::JobState::new(Some(job), false);
    assert!(!state.kill_on_close);
    state.set_kill_on_close(true).unwrap();
    assert!(state.kill_on_close);
    drop(state.take());
    assert_eq!(child.wait(5000), WAIT_OBJECT_0);
    assert!(
        state.set_kill_on_close(false).is_err(),
        "a closed job cannot be changed"
    );
    assert!(state.kill_on_close, "a failed change keeps the old choice");
}

#[test]
fn a_killer_leaves_the_tree_when_the_pane_does_not_end_it() {
    use crate::ChildKiller;
    let root = create_job(false).unwrap();
    let child = TestProcess::spawn(Some(root.as_raw_handle() as _));
    let mut killer = crate::win::WinChildKiller {
        proc: None,
        job: Arc::new(std::sync::Mutex::new(crate::win::JobState::new(
            Some(root),
            false,
        ))),
    };
    killer.kill().unwrap();
    assert_eq!(child.wait(500), WAIT_TIMEOUT);
}

#[test]
fn process_names_lists_only_the_pane_jobs_own_processes() {
    let root = create_kill_on_close_job().unwrap();
    let inside = TestProcess::spawn(Some(root.as_raw_handle() as _));
    // Same executable, but not in the job: it must not be counted.
    let outside = TestProcess::spawn(None);

    let names = process_names(root.as_raw_handle() as _).unwrap();

    assert_eq!(names.len(), 1, "{:?}", names);
    assert!(names[0].eq_ignore_ascii_case("cmd.exe"), "{:?}", names);
    assert_eq!(inside.wait(0), WAIT_TIMEOUT);
    assert_eq!(outside.wait(0), WAIT_TIMEOUT);
}

#[test]
fn process_names_of_an_empty_job_is_empty() {
    let root = create_kill_on_close_job().unwrap();
    assert!(process_names(root.as_raw_handle() as _).unwrap().is_empty());
}

#[test]
fn process_names_includes_processes_moved_to_a_nested_protected_job() {
    // A detached process (F4) lives in a nested job but must still count as
    // part of the pane: a program the user detached is still running there.
    let root = create_kill_on_close_job().unwrap();
    // SAFETY: Null attributes/name request a new non-inheritable empty job.
    let raw = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
    assert!(!raw.is_null());
    // SAFETY: The newly created job is uniquely owned by this test.
    let protected = unsafe { OwnedHandle::from_raw_handle(raw as _) };
    let process = TestProcess::spawn(Some(root.as_raw_handle() as _));
    assign_protected(
        process.handle.as_raw_handle() as _,
        protected.as_raw_handle() as _,
    )
    .unwrap();

    let names = process_names(root.as_raw_handle() as _).unwrap();

    assert_eq!(names.len(), 1, "{:?}", names);
}

fn new_job() -> OwnedHandle {
    // SAFETY: Null attributes/name request a new non-inheritable empty job.
    let raw = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
    assert!(!raw.is_null());
    // SAFETY: The newly created job is uniquely owned by the caller.
    unsafe { OwnedHandle::from_raw_handle(raw as _) }
}

#[test]
fn a_command_in_a_wrapper_job_joins_the_protected_job_when_it_goes_first() {
    let root = create_kill_on_close_job().unwrap();
    let wrapper = TestProcess::spawn(Some(root.as_raw_handle() as _));
    let command = TestProcess::spawn(Some(root.as_raw_handle() as _));
    // Like `wnice`: the wrapper runs its command in a job of its own and stays
    // outside that job itself.
    let wrapper_job = new_job();
    assign_protected(
        command.handle.as_raw_handle() as _,
        wrapper_job.as_raw_handle() as _,
    )
    .unwrap();
    let protected = new_job();

    for process in [&command, &wrapper] {
        assign_protected(
            process.handle.as_raw_handle() as _,
            protected.as_raw_handle() as _,
        )
        .unwrap();
    }

    for process in [&command, &wrapper] {
        assert!(process_in_job(
            process.handle.as_raw_handle() as _,
            protected.as_raw_handle() as _
        )
        .unwrap());
    }
}

#[test]
fn the_wrapper_first_order_is_refused_for_a_command_in_a_wrapper_job() {
    // The reason `detachment_targets` puts descendants first.
    let root = create_kill_on_close_job().unwrap();
    let wrapper = TestProcess::spawn(Some(root.as_raw_handle() as _));
    let command = TestProcess::spawn(Some(root.as_raw_handle() as _));
    let wrapper_job = new_job();
    assign_protected(
        command.handle.as_raw_handle() as _,
        wrapper_job.as_raw_handle() as _,
    )
    .unwrap();
    let protected = new_job();

    assign_protected(
        wrapper.handle.as_raw_handle() as _,
        protected.as_raw_handle() as _,
    )
    .unwrap();

    assert!(assign_protected(
        command.handle.as_raw_handle() as _,
        protected.as_raw_handle() as _,
    )
    .is_err());
}

fn row(pid: u32, created: u64, parent_pid: u32) -> PtyProcessInfo {
    PtyProcessInfo {
        identity: ProcessIdentity { pid, created },
        parent_pid,
        name: format!("p{pid}.exe"),
        detached: false,
    }
}

/// shell -> wnice -> claude -> node, and a second child of the shell, in the
/// order the job lists them.
fn wrapped_command_rows() -> Vec<PtyProcessInfo> {
    vec![
        row(10, 1, 1),
        row(20, 2, 10),
        row(30, 3, 20),
        row(40, 4, 30),
        row(50, 5, 10),
    ]
}

#[test]
fn descendants_go_before_their_ancestors_and_unrelated_rows_keep_their_order() {
    let rows = wrapped_command_rows();
    assert_eq!(descendants_first(&rows, &[1, 2, 3]), [3, 2, 1]);
    assert_eq!(descendants_first(&rows, &[1, 2, 3, 4]), [3, 2, 1, 4]);
    assert_eq!(descendants_first(&rows, &[4, 1]), [4, 1]);
    assert_eq!(descendants_first(&rows, &[]), Vec::<usize>::new());
}

#[test]
fn a_recycled_parent_pid_is_not_taken_for_an_ancestor() {
    // PID 20 now belongs to a process younger than the row that names it.
    let rows = vec![row(20, 9, 10), row(30, 3, 20)];
    assert_eq!(descendants_first(&rows, &[0, 1]), [0, 1]);
}

#[test]
fn selecting_a_command_also_picks_the_wrapper_but_not_the_pane_root() {
    let rows = wrapped_command_rows();
    let claude = rows[2].identity;
    let mut picked = with_descendants(&rows, &[claude]).unwrap();
    assert_eq!(picked, [2, 3]);

    with_wrappers(&rows, &mut picked, Some(10));

    assert_eq!(picked, [1, 2, 3]);
}

#[test]
fn wrappers_are_not_added_without_a_known_pane_root() {
    let rows = wrapped_command_rows();
    let mut picked = vec![2, 3];
    with_wrappers(&rows, &mut picked, None);
    assert_eq!(picked, [2, 3]);
}

#[test]
fn a_selected_wrapper_brings_its_whole_tree_and_nothing_else() {
    let rows = wrapped_command_rows();
    let wnice = rows[1].identity;
    let mut picked = with_descendants(&rows, &[wnice]).unwrap();
    with_wrappers(&rows, &mut picked, Some(10));
    assert_eq!(picked, [1, 2, 3]);
    assert_eq!(descendants_first(&rows, &picked), [3, 2, 1]);
}

#[test]
fn a_selection_that_is_no_longer_in_the_job_is_rejected() {
    let rows = wrapped_command_rows();
    let stale = ProcessIdentity {
        pid: 30,
        created: 99,
    };
    assert!(with_descendants(&rows, &[stale]).is_err());
}
