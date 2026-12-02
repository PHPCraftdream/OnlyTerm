//! Regression test for a Windows-only debug-build bug where `onlyterm cli
//! <subcommand>` overflowed the process main thread's stack.
//!
//! Root cause: `onlyterm::cli::run_cli` drove a single large async state
//! machine (covering every `CliSubCommand` variant) directly on the calling
//! thread via `onlyterm_promise::spawn::block_on`. In debug builds, without
//! optimizations collapsing the generated future's size, that state machine
//! was large enough to overflow the small (~1MB) default stack that Windows
//! gives a process's main thread. `RUST_MIN_STACK` does not help here because
//! it only affects threads spawned via `std::thread`, not the main thread.
//!
//! The fix runs the CLI's async dispatch on a scoped thread with an 8MB
//! stack. This test does not attempt to reproduce the overflow directly
//! (that depended on debug-profile codegen specifics and this environment's
//! default stack limits); instead it asserts the invariant that must hold
//! either way: invoking the CLI never aborts the process. A stack overflow
//! on Windows terminates the process abnormally (not a normal `Result::Err`
//! exit), so any such regression will fail this test regardless of which
//! exit code the "no server available" error path happens to produce.
use std::process::Command;

fn onlyterm_exe() -> &'static str {
    env!("CARGO_BIN_EXE_onlyterm")
}

#[test]
fn cli_help_does_not_crash() {
    let output = Command::new(onlyterm_exe())
        .args(["cli", "--help"])
        .output()
        .expect("failed to run onlyterm cli --help");

    assert!(
        output.status.success(),
        "onlyterm cli --help did not exit successfully: {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_list_does_not_crash_without_server() {
    // The endpoint is one that nothing serves: a socket path of our own that
    // does not exist. Without it the CLI would look for the default endpoint,
    // which is the mux server or the GUI of whoever runs the test, and the
    // call could succeed. `--no-auto-start` keeps it from starting a server.
    let socket = std::env::temp_dir().join(format!(
        "onlyterm-cli-test-{}-{}.sock",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    assert!(!socket.exists(), "the test endpoint is already there");

    let output = Command::new(onlyterm_exe())
        .args(["cli", "--no-auto-start", "list"])
        .env("ONLYTERM_UNIX_SOCKET", &socket)
        .output()
        .expect("failed to run onlyterm cli --no-auto-start list");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("overflowed its stack"),
        "onlyterm cli list overflowed its stack: {}",
        stderr
    );

    // A failed connection is an ordinary error that ends the process with
    // status 1. Any other status is a crash or an abort (on Windows a stack
    // overflow ends the process with an NTSTATUS such as 0xC00000FD), and
    // zero would mean that something answered.
    assert_eq!(
        output.status.code(),
        Some(1),
        "expected the ordinary failure to connect, got {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(
        !socket.exists(),
        "something created the endpoint that nothing was to serve"
    );
}
