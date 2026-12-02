//! Elevated single-pane tab spawn helper for OnlyTerm.
//!
//! On Windows, a non-elevated process cannot spawn an elevated child that
//! shares its existing ConPTY handle. Elevation is only reachable via
//! `ShellExecuteExW` with `lpVerb = "runas"`, which triggers a UAC prompt
//! and produces a process at a different integrity level that cannot share
//! the calling process's PTY/console the normal way.
//!
//! This module spawns the elevated `onlyterm-mux-server` for one pane and
//! waits for it to connect back, with the result indicating success, user
//! cancellation, or failure.
//!
//! Called from the "New Tab Options" dialog's admin path
//! (`crates/apps/onlyterm-gui/src/termwindow/newtab_options.rs`), off the GUI
//! thread via `onlyterm_promise::spawn::spawn_into_new_thread` -- the
//! blocking `ShellExecuteExW` call cannot run on the GUI thread's
//! cooperative executor without freezing the whole application for as
//! long as the UAC prompt is up.

use onlyterm_config::ProcessPriority;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::Instant;

/// Result of attempting to spawn an elevated single-pane tab.
#[derive(Debug)]
pub enum ElevatedSinglePaneResult {
    /// The elevated child connected and authenticated; here is the live stream.
    Success(onlyterm_uds::UnixStream),
    /// User declined the UAC prompt (ERROR_CANCELLED / 1223).
    UserCancelled,
    /// Spawn, connect, or handshake failed, with a human-readable reason.
    Failed(String),
}

/// Convert a rust string to a NUL-terminated UTF-16 wide string.
fn wide_string(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Quotes one argument so the C runtime / `CommandLineToArgvW` splits it back
/// into exactly `arg`.
///
/// Backslashes are literal unless they precede a double quote: a run of them
/// before a `"` is doubled and the quote gets one more backslash. The run
/// before the closing quote is doubled too, otherwise `C:\dir\` would swallow
/// it.
/// The process that may connect to the rendezvous: the one that was started,
/// by the id that `GetProcessId` gave for it. Zero is how that call says that it
/// failed, and is no process.
fn peer_to_expect(child_pid: u32) -> Option<u32> {
    (child_pid != 0).then_some(child_pid)
}

fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut result = String::with_capacity(arg.len() + 2);
    result.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                result.push_str(&"\\".repeat(backslashes * 2 + 1));
                backslashes = 0;
                result.push('"');
            }
            _ => {
                result.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                result.push(c);
            }
        }
    }
    result.push_str(&"\\".repeat(backslashes * 2));
    result.push('"');
    result
}

/// Construct a command line string for spawning an elevated single-pane child.
///
/// The format is: `--single-pane --connect-ws-port <port> --token <token> --supervise-pid <pid>
/// [--cwd <dir>] [--priority <name>] [-- <shell> <arg1> <arg2> ...]`
///
/// Arguments are properly quoted if they contain spaces or special characters.
fn construct_single_pane_command_line(
    port: u16,
    token: &str,
    cwd: Option<&std::path::Path>,
    priority: ProcessPriority,
    shell_args: &[String],
) -> String {
    let mut result = format!(
        "--single-pane --connect-ws-port {} --token {} --supervise-pid {}",
        port,
        token,
        std::process::id()
    );

    if let Some(cwd) = cwd {
        if let Some(cwd_str) = cwd.to_str() {
            result.push_str(" --cwd ");
            result.push_str(&quote_arg(cwd_str));
        }
    }

    #[cfg(windows)]
    if priority != ProcessPriority::Normal {
        result.push_str(" --priority ");
        result.push_str(&format!("{:?}", priority));
    }

    if !shell_args.is_empty() {
        result.push_str(" --");
        for arg in shell_args {
            result.push(' ');
            result.push_str(&quote_arg(arg));
        }
    }

    result
}

/// Spawn an elevated single-pane tab and wait for the WebSocket rendezvous.
///
/// This function:
/// 1. Binds a WebSocket rendezvous listener (`RendezvousListener::bind()`).
/// 2. Resolves the path to `onlyterm-mux-server.exe`.
/// 3. Constructs a `--single-pane --connect-ws-port <port> --token <token>`
///    command line (plus optional `--cwd`, `--priority`, and shell args).
/// 4. Calls `ShellExecuteExW` with `lpVerb = "runas"` to trigger UAC.
/// 5. Waits for the elevated child to connect back to the rendezvous listener.
/// 6. Returns the connected stream, or an error if the user cancelled UAC
///    or if spawn/connect/handshake fails.
///
/// # Important Notes
///
/// - This function MUST be called off the GUI thread on a real OS
///   thread (e.g., via `onlyterm_promise::spawn::spawn_into_new_thread`, NOT
///   `onlyterm_promise::spawn::spawn`) because:
///   - `ShellExecuteExW("runas")` blocks until the user responds to UAC.
///   - `RendezvousListener::accept` blocks on the calling thread while
///     polling for the connection.
/// - The elevated child runs as `onlyterm-mux-server.exe` with `--single-pane`
///   mode, connecting back to the GUI via the rendezvous channel (WebSocket on
///   loopback). Its pane is rendered inside the existing non-elevated GUI window
///   via the mux protocol once connected, so the child itself is launched with
///   `SW_HIDE` to avoid a confusing console-window flash.
///
/// # Parameters
///
/// * `shell_args` - The shell command and arguments to run in the elevated tab
///   (e.g., `["cmd.exe", "/k", "echo elevated"]`).
/// * `cwd` - Optional working directory for the spawned program.
/// * `priority` - Process priority class for the elevated child.
/// * `connect_timeout` - Maximum time to wait for the elevated child to connect
///   after successful spawn (applies to the WebSocket handshake wait, not the UAC
///   prompt wait itself).
///
/// # Returns
///
/// * `ElevatedSinglePaneResult::Success(stream)` - Elevated child spawned,
///   connected, and authenticated; `stream` carries the mux protocol.
/// * `ElevatedSinglePaneResult::UserCancelled` - User cancelled the UAC prompt.
/// * `ElevatedSinglePaneResult::Failed(message)` - Spawn, connect, or handshake
///   failed with an error message.
pub fn spawn_elevated_single_pane(
    shell_args: &[String],
    cwd: Option<&std::path::Path>,
    priority: ProcessPriority,
    connect_timeout: std::time::Duration,
) -> ElevatedSinglePaneResult {
    use winapi::shared::winerror::ERROR_CANCELLED;
    use winapi::um::errhandlingapi::GetLastError;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::shellapi::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS};
    use winapi::um::synchapi::WaitForSingleObject;
    use winapi::um::winbase::WAIT_OBJECT_0;
    use winapi::um::winuser::SW_HIDE;

    // Step 1: Bind the rendezvous listener FIRST, before spawning anything.
    // See `RendezvousListener::bind`'s doc comment for why this ordering matters.
    let mut listener = match onlyterm_elevated_transport::RendezvousListener::bind() {
        Ok(listener) => listener,
        Err(err) => {
            log::error!(
                "spawn_elevated_single_pane: failed to bind rendezvous listener: {:#}",
                err
            );
            return ElevatedSinglePaneResult::Failed(format!(
                "Failed to bind rendezvous listener: {:#}",
                err
            ));
        }
    };

    let port = listener.port();
    let token = listener.token().to_string();

    // Step 2: Resolve the mux-server executable path.
    // Use the same strategy as `crates/apps/onlyterm-gui/src/spawn.rs`.
    let mux_server_path = match std::env::current_exe() {
        Ok(path) => path.with_file_name("onlyterm-mux-server.exe"),
        Err(err) => {
            log::error!(
                "spawn_elevated_single_pane: failed to resolve current executable: {}",
                err
            );
            return ElevatedSinglePaneResult::Failed(format!(
                "Failed to resolve current executable: {}",
                err
            ));
        }
    };

    let mux_server_path_str = match mux_server_path.to_str() {
        Some(s) => s,
        None => {
            log::error!("spawn_elevated_single_pane: mux-server path is not valid UTF-8");
            return ElevatedSinglePaneResult::Failed(
                "Mux-server path is not valid UTF-8".to_string(),
            );
        }
    };

    // Step 3: Construct the command line parameters.
    let parameters = construct_single_pane_command_line(port, &token, cwd, priority, shell_args);

    // Convert to wide strings
    let mux_server_wide = wide_string(mux_server_path_str);
    let operation = wide_string("runas");
    let params_wide = wide_string(&parameters);

    // Step 4: Prepare SHELLEXECUTEINFOW with SEE_MASK_NOCLOSEPROCESS (to get hProcess)
    // and SW_HIDE (console subsystem with no UI should not flash a window).
    // SAFETY: SHELLEXECUTEINFOW is a plain C struct of integers/pointers;
    // an all-zero bit pattern is a valid value for every field, and every
    // field this code actually reads (cbSize, lpVerb, lpFile, lpParameters,
    // nShow, fMask) is explicitly set below before the struct is passed to
    // ShellExecuteExW.
    let mut sei = unsafe { std::mem::zeroed::<winapi::um::shellapi::SHELLEXECUTEINFOW>() };
    sei.cbSize = std::mem::size_of::<winapi::um::shellapi::SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.lpVerb = operation.as_ptr();
    sei.lpFile = mux_server_wide.as_ptr();
    sei.lpParameters = params_wide.as_ptr();
    sei.nShow = SW_HIDE;

    // Call ShellExecuteExW
    // SAFETY: All pointers are valid NUL-terminated wide strings that
    // outlive this synchronous call. cbSize is correctly set to the
    // struct size. Other fields are zero-initialized or set as above.
    let result = unsafe { ShellExecuteExW(&mut sei) };

    if result == 0 {
        // Failed - check for ERROR_CANCELLED (user cancelled UAC prompt)
        // SAFETY: GetLastError() takes no arguments and has no preconditions;
        // it just reads the calling thread's last-error TLS slot.
        let error_code = unsafe { GetLastError() };
        if error_code == ERROR_CANCELLED {
            return ElevatedSinglePaneResult::UserCancelled;
        } else {
            let error_msg = format!("ShellExecuteExW failed: error {}", error_code);
            log::error!("spawn_elevated_single_pane: {}", error_msg);
            return ElevatedSinglePaneResult::Failed(error_msg);
        }
    }

    // Success: we now own the process handle (must CloseHandle it on every return path)
    let h_process = sei.hProcess;

    // Only the process that was just started may connect: the token is on its
    // command line, where other processes of this user can read it.
    // SAFETY: h_process is a valid process handle returned by ShellExecuteExW.
    let child_pid = unsafe { winapi::um::processthreadsapi::GetProcessId(h_process) };
    match peer_to_expect(child_pid) {
        Some(pid) => listener.expect_peer_process(pid),
        None => {
            log::warn!("spawn_elevated_single_pane: could not read the pid of the elevated process")
        }
    }

    // Build the child_exited closure for RendezvousListener::accept.
    // This uses WaitForSingleObject with timeout=0 to check liveness without blocking.
    let child_exited = || {
        // SAFETY: h_process is a valid process handle returned by ShellExecuteExW.
        // WaitForSingleObject with timeout 0 returns immediately: WAIT_OBJECT_0 if
        // the process has exited, WAIT_TIMEOUT if still running.
        let wait_result = unsafe { WaitForSingleObject(h_process, 0) };
        wait_result == WAIT_OBJECT_0
    };

    // Step 7: Wait for the elevated child to connect via WebSocket rendezvous.
    let deadline = Instant::now() + connect_timeout;
    let stream = match listener.accept(deadline, child_exited) {
        Ok(stream) => stream,
        Err(err) => {
            log::error!(
                "spawn_elevated_single_pane: failed to accept rendezvous connection: {:#}",
                err
            );
            let error_msg = format!("{:#}", err);
            // SAFETY: h_process is valid and we own it.
            unsafe { CloseHandle(h_process) };
            return ElevatedSinglePaneResult::Failed(error_msg);
        }
    };

    // SAFETY: h_process is valid and we own it.
    unsafe { CloseHandle(h_process) };

    ElevatedSinglePaneResult::Success(stream)
}

#[cfg(test)]
mod peer_tests {
    use super::peer_to_expect;

    #[test]
    fn the_started_process_is_the_one_to_expect() {
        assert_eq!(peer_to_expect(4242), Some(4242));
    }

    #[test]
    fn a_pid_that_could_not_be_read_is_no_process() {
        assert_eq!(peer_to_expect(0), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wide_string() {
        let s = wide_string("hello");
        assert_eq!(
            s,
            vec!['h' as u16, 'e' as u16, 'l' as u16, 'l' as u16, 'o' as u16, 0]
        );
    }

    #[test]
    fn test_construct_single_pane_command_line_minimal() {
        let result = construct_single_pane_command_line(
            12345,
            "test-token-abc123",
            None,
            ProcessPriority::Normal,
            &[],
        );
        let current_pid = std::process::id();
        assert_eq!(
            result,
            format!(
                "--single-pane --connect-ws-port 12345 --token test-token-abc123 --supervise-pid {}",
                current_pid
            )
        );
    }

    #[test]
    fn test_construct_single_pane_command_line_with_cwd() {
        let result = construct_single_pane_command_line(
            12345,
            "test-token-abc123",
            Some(std::path::Path::new("C:\\Users\\Test")),
            ProcessPriority::Normal,
            &[],
        );
        let current_pid = std::process::id();
        assert_eq!(
            result,
            format!(
                "--single-pane --connect-ws-port 12345 --token test-token-abc123 --supervise-pid {} --cwd C:\\Users\\Test",
                current_pid
            )
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_construct_single_pane_command_line_with_priority() {
        let result = construct_single_pane_command_line(
            12345,
            "test-token-abc123",
            None,
            ProcessPriority::High,
            &[],
        );
        let current_pid = std::process::id();
        assert_eq!(
            result,
            format!(
                "--single-pane --connect-ws-port 12345 --token test-token-abc123 --supervise-pid {} --priority High",
                current_pid
            )
        );
    }

    #[test]
    fn test_construct_single_pane_command_line_with_shell_args() {
        let result = construct_single_pane_command_line(
            12345,
            "test-token-abc123",
            None,
            ProcessPriority::Normal,
            &[
                "cmd.exe".to_string(),
                "/k".to_string(),
                "echo hello".to_string(),
            ],
        );
        let current_pid = std::process::id();
        assert_eq!(
            result,
            format!(
                "--single-pane --connect-ws-port 12345 --token test-token-abc123 --supervise-pid {} -- cmd.exe /k \"echo hello\"",
                current_pid
            )
        );
    }

    #[test]
    fn test_construct_single_pane_command_line_full() {
        let result = construct_single_pane_command_line(
            12345,
            "test-token-abc123",
            Some(std::path::Path::new("C:\\Program Files\\App")),
            ProcessPriority::High,
            &["powershell.exe".to_string(), "-NoProfile".to_string()],
        );
        let current_pid = std::process::id();
        #[cfg(windows)]
        assert_eq!(
            result,
            format!(
                "--single-pane --connect-ws-port 12345 --token test-token-abc123 --supervise-pid {} --cwd \"C:\\Program Files\\App\" --priority High -- powershell.exe -NoProfile",
                current_pid
            )
        );
        #[cfg(not(windows))]
        assert_eq!(
            result,
            format!(
                "--single-pane --connect-ws-port 12345 --token test-token-abc123 --supervise-pid {} --cwd \"C:\\Program Files\\App\" -- powershell.exe -NoProfile",
                current_pid
            )
        );
    }

    #[test]
    fn test_quote_arg_simple() {
        assert_eq!(quote_arg("simple"), "simple");
    }

    #[test]
    fn test_quote_arg_with_spaces() {
        assert_eq!(quote_arg("path with spaces"), "\"path with spaces\"");
    }

    #[test]
    fn test_quote_arg_with_tabs() {
        assert_eq!(quote_arg("path\twith\ttabs"), "\"path\twith\ttabs\"");
    }

    #[test]
    fn test_quote_arg_with_quotes() {
        assert_eq!(
            quote_arg("path\"with\"quotes"),
            "\"path\\\"with\\\"quotes\""
        );
    }

    #[test]
    fn test_quote_arg_empty() {
        assert_eq!(quote_arg(""), "\"\"");
    }

    #[test]
    fn test_quote_arg_doubles_trailing_backslashes() {
        assert_eq!(quote_arg(r"C:\Program Files\"), r#""C:\Program Files\\""#);
        assert_eq!(quote_arg(r"a b\\"), r#""a b\\\\""#);
    }

    #[test]
    fn test_quote_arg_escapes_backslashes_before_quote() {
        assert_eq!(quote_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_arg(r#"a\\"b"#), r#""a\\\\\"b""#);
    }

    #[test]
    fn test_quote_arg_leaves_inner_backslashes_alone() {
        assert_eq!(quote_arg(r"C:\a b\c"), r#""C:\a b\c""#);
        assert_eq!(quote_arg(r"C:\nospace\"), r"C:\nospace\");
    }

    /// Splits a command line the way the Microsoft C runtime does, for
    /// checking that `quote_arg` output survives a round trip.
    fn split_command_line(line: &str) -> Vec<String> {
        let chars: Vec<char> = line.chars().collect();
        let mut args = Vec::new();
        let mut i = 0;
        loop {
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                i += 1;
            }
            if i >= chars.len() {
                break;
            }
            let mut arg = String::new();
            let mut in_quotes = false;
            loop {
                let mut backslashes = 0;
                while i < chars.len() && chars[i] == '\\' {
                    backslashes += 1;
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    arg.push_str(&"\\".repeat(backslashes / 2));
                    if backslashes % 2 == 1 {
                        arg.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                    i += 1;
                } else {
                    arg.push_str(&"\\".repeat(backslashes));
                    if i >= chars.len() || (!in_quotes && (chars[i] == ' ' || chars[i] == '\t')) {
                        break;
                    }
                    arg.push(chars[i]);
                    i += 1;
                }
            }
            args.push(arg);
        }
        args
    }

    #[test]
    fn test_quote_arg_round_trips_through_command_line_parsing() {
        let args = [
            "",
            "simple",
            "with space",
            "tab\there",
            r"C:\Program Files\",
            r"C:\Program Files\App",
            r#"a"b"#,
            r#"a\"b"#,
            r#"a\\"b"#,
            r"\",
            r"\\",
            r"\ ",
            "trailing \\",
            r#""quoted""#,
            r#"echo "hello world" & more"#,
            "unicode \u{8def}\u{5f84} \u{fc}",
        ];
        let line = args
            .iter()
            .map(|arg| quote_arg(arg))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(split_command_line(&line), args);
    }

    #[test]
    fn test_single_pane_command_line_keeps_a_cwd_with_trailing_backslash_intact() {
        let line = construct_single_pane_command_line(
            1,
            "tok",
            Some(std::path::Path::new(r"C:\Program Files\App\")),
            ProcessPriority::Normal,
            &["cmd.exe".to_string()],
        );
        let args = split_command_line(&line);
        let cwd = args.iter().position(|arg| arg == "--cwd").unwrap();
        assert_eq!(args[cwd + 1], r"C:\Program Files\App\");
        assert_eq!(args.last().map(String::as_str), Some("cmd.exe"));
    }

    /// Measures what the `hProcess` handle from `ShellExecuteExW` can actually
    /// do: whether a medium-integrity parent can assign its elevated child to a
    /// job object using the handle returned with `SEE_MASK_NOCLOSEPROCESS`. If
    /// it can, that is a stronger mechanism than the parent-death watchdog and
    /// this code should be revisited.
    ///
    /// Ignored by default, and it must stay that way: it really does elevate,
    /// so an ordinary `cargo test` run would throw a UAC dialog at whoever
    /// happened to be at the keyboard and then fail if they declined. Run it
    /// deliberately, and only when you want the answer:
    ///
    /// ```text
    /// cargo test -p onlyterm-gui --
    ///     test_can_assign_elevated_child_to_job_via_shell_execute_handle
    ///     --ignored --nocapture
    /// ```
    #[test]
    #[cfg(windows)]
    #[ignore = "spawns a real UAC prompt; run explicitly with --ignored"]
    fn test_can_assign_elevated_child_to_job_via_shell_execute_handle() {
        use std::ptr;
        use winapi::um::errhandlingapi::GetLastError;
        use winapi::um::handleapi::CloseHandle;
        use winapi::um::jobapi2::{AssignProcessToJobObject, CreateJobObjectW};
        use winapi::um::shellapi::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS};
        use winapi::um::winuser::SW_HIDE;

        // SAFETY: every call in this block is a plain Win32 FFI call made with
        // arguments this function owns and keeps alive across it: the wide
        // strings outlive the SHELLEXECUTEINFOW that borrows their pointers,
        // the struct itself is zero-initialised before its fields are set, and
        // each handle obtained is checked for null and closed on every path
        // out. Nothing here is shared with another thread.
        unsafe {
            // Resolve the path to onlyterm-mux-server.exe
            let exe_path = match std::env::current_exe() {
                Ok(path) => path.with_file_name("onlyterm-mux-server.exe"),
                Err(err) => {
                    panic!("Failed to resolve current executable: {}", err)
                }
            };

            let exe_path_str = match exe_path.to_str() {
                Some(s) => s,
                None => {
                    panic!("Mux-server path is not valid UTF-8")
                }
            };

            // Build a minimal command line that just exits immediately
            // Use --help which exits without needing a full mux server setup
            let parameters = "--help";

            let exe_wide = wide_string(exe_path_str);
            let operation = wide_string("runas");
            let params_wide = wide_string(parameters);

            let mut sei = std::mem::zeroed::<winapi::um::shellapi::SHELLEXECUTEINFOW>();
            sei.cbSize = std::mem::size_of::<winapi::um::shellapi::SHELLEXECUTEINFOW>() as u32;
            sei.fMask = SEE_MASK_NOCLOSEPROCESS;
            sei.lpVerb = operation.as_ptr();
            sei.lpFile = exe_wide.as_ptr();
            sei.lpParameters = params_wide.as_ptr();
            sei.nShow = SW_HIDE;

            // Try to spawn the elevated process
            let result = ShellExecuteExW(&mut sei);

            if result == 0 {
                let error_code = GetLastError();
                panic!(
                    "ShellExecuteExW failed: error {}. This test requires UAC approval.",
                    error_code
                );
            }

            let h_process = sei.hProcess;

            // Create a job object
            let job_name = wide_string(&format!("test-job-{}", std::process::id()));
            let h_job = CreateJobObjectW(ptr::null_mut(), job_name.as_ptr());

            if h_job.is_null() {
                let error_code = GetLastError();
                CloseHandle(h_process);
                panic!("CreateJobObjectW failed: error {}", error_code);
            }

            // Try to assign the elevated process to the job
            let assign_result = AssignProcessToJobObject(h_job, h_process);

            if assign_result == 0 {
                let error_code = GetLastError();
                CloseHandle(h_process);
                CloseHandle(h_job);
                panic!(
                    "AssignProcessToJobObject FAILED with error {}: \
                     medium-integrity parent CANNOT assign elevated child to job via hProcess handle. \
                     This confirms the integrity boundary blocks this approach.",
                    error_code
                );
            }

            // If we get here, assignment succeeded
            CloseHandle(h_process);
            CloseHandle(h_job);
        }
    }
}
