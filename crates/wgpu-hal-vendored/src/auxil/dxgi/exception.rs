use std::{
    cell::Cell,
    string::{String, ToString as _},
};

use parking_lot::Mutex;
use windows::Win32::{Foundation, System::Diagnostics::Debug};

/// The one exception handler of the process: how many devices want it, and the
/// handle that `AddVectoredExceptionHandler` returned. That handle, not the
/// function, is what `RemoveVectoredExceptionHandler` takes.
struct HandlerState {
    users: usize,
    // A pointer as a number, so that the state is `Send`.
    handle: Option<usize>,
}

// This is a mutex as opposed to an atomic as we need to completely
// lock everyone out until we have registered or unregistered the
// exception handler, otherwise really nasty races could happen.
//
// By routing all the registration through `ExceptionHandlerGuard` we can
// guarantee there is either 1 or 0 exception handlers registered, not multiple.
static EXCEPTION_HANDLER: Mutex<HandlerState> = Mutex::new(HandlerState {
    users: 0,
    handle: None,
});

/// While it lives, the process has the handler that logs the messages of the
/// D3D12 debug layer. It is released when dropped, so every way out of the
/// creation of a device -- an error included -- takes the registration back.
#[must_use = "the handler is unregistered when the guard is dropped"]
pub struct ExceptionHandlerGuard(());

impl ExceptionHandlerGuard {
    pub fn register() -> Self {
        let mut state = EXCEPTION_HANDLER.lock();
        // Not `users == 0`: a registration that failed is tried again.
        if state.handle.is_none() {
            // SAFETY: `output_debug_string_handler` has the signature of a
            // vectored exception handler and lives for the whole process.
            let handle =
                unsafe { Debug::AddVectoredExceptionHandler(0, Some(output_debug_string_handler)) };
            if handle.is_null() {
                log::warn!("AddVectoredExceptionHandler failed; D3D12 debug messages are not logged");
            } else {
                state.handle = Some(handle as usize);
            }
        }
        state.users += 1;
        Self(())
    }
}

impl Drop for ExceptionHandlerGuard {
    fn drop(&mut self) {
        let mut state = EXCEPTION_HANDLER.lock();
        state.users = state.users.saturating_sub(1);
        if state.users == 0 {
            if let Some(handle) = state.handle.take() {
                // SAFETY: `handle` is what `AddVectoredExceptionHandler`
                // returned, and it has not been removed yet.
                let removed = unsafe { Debug::RemoveVectoredExceptionHandler(handle as *const _) };
                if removed == 0 {
                    log::warn!("RemoveVectoredExceptionHandler failed; the handler stays registered");
                }
            }
        }
    }
}

/// The handle of the registered handler, and how many guards hold it.
#[cfg(test)]
fn handler_state() -> (Option<usize>, usize) {
    let state = EXCEPTION_HANDLER.lock();
    (state.handle, state.users)
}

thread_local! {
    // Non-zero while this thread is inside a driver call this crate knows to
    // be a plausible raw-fault site (DXGI swapchain configure/present -- see
    // `RiskyDriverCallGuard`'s doc comment). A counter rather than a bool so
    // a guarded span that happens to call into another guarded span doesn't
    // have the inner guard's `Drop` clear a flag the outer one still needs;
    // not expected today, but free to make safe.
    static RISKY_DRIVER_CALL_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// RAII marker for "this thread is inside a DXGI/D3D12 driver call known to
/// raise a raw structured exception rather than return an error under some
/// conditions" -- e.g. `STATUS_NOT_IMPLEMENTED` observed live from inside
/// `CreateSwapChainForHwnd`, reached via `Surface::configure`, which took an
/// entire process down with no diagnostic beyond a bare Windows Error
/// Reporting entry.
///
/// This does **not** catch, recover from, or alter that exception in any
/// way -- see `log_if_fault_in_risky_driver_call`'s doc comment for why
/// attempting that is not safe here. It only tells
/// `output_debug_string_handler` (the sole vectored exception handler this
/// process installs) that if *some* exception reaches it right now, on this
/// thread, it is worth logging full diagnostic context before letting the
/// process go down the way it already would have.
pub struct RiskyDriverCallGuard(());

impl RiskyDriverCallGuard {
    pub fn enter() -> Self {
        RISKY_DRIVER_CALL_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self(())
    }
}

impl Drop for RiskyDriverCallGuard {
    fn drop(&mut self) {
        RISKY_DRIVER_CALL_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// The MSVC C++ EH exception code (the bytes spell "msc": `0xE0` + `'m' 's'
/// 'c'`). Rust's own SEH-based panic unwinding on this target reuses it, so
/// a panic caught by `catch_unwind` inside a `RiskyDriverCallGuard`-guarded
/// span raises exactly this code while unwinding through it. Excluded from
/// the logging below so a routine, already-handled panic -- which gets its
/// own log line from whichever `catch_unwind` caught it -- doesn't also
/// produce a misleading "risky driver call faulted" entry for the same,
/// perfectly recovered, event.
const CXX_EH_EXCEPTION_CODE: i32 = 0xE06D7363u32 as i32;

/// The actual decision of whether an exception is worth logging, factored
/// out to a pure function of primitives so it's testable without
/// constructing a Windows `EXCEPTION_RECORD` (a raw FFI struct with no safe
/// way to build a meaningful one outside a real exception context).
fn should_log_risky_fault(depth: u32, exception_code: i32) -> bool {
    depth > 0 && exception_code != CXX_EH_EXCEPTION_CODE
}

/// Best-effort diagnostic logging for an exception this handler is about to
/// let fall through to `EXCEPTION_CONTINUE_SEARCH` -- i.e. eventually to the
/// process's default unhandled-exception behaviour, which on Windows is
/// termination. Never attempts `EXCEPTION_CONTINUE_EXECUTION` or any other
/// form of recovery: resuming after an arbitrary fault inside opaque driver
/// code requires knowing precisely what partial state the faulting
/// instruction left behind, which a generic handler cannot know (see
/// `docs/per-tab-crash-isolation-investigation.md` §3 for the fuller
/// argument and sources). This is a crash *reporter*, not a crash
/// *handler*.
///
/// Only fires while this thread's `RISKY_DRIVER_CALL_DEPTH` is non-zero (see
/// `should_log_risky_fault`), so it cannot misfire for exceptions unrelated
/// to the fault this exists to diagnose -- other threads' panics, debugger
/// events, breakpoints, or anything else that happens to pass through this
/// process-wide handler outside the narrow span `RiskyDriverCallGuard`
/// marks.
fn log_if_fault_in_risky_driver_call(record: &Debug::EXCEPTION_RECORD) {
    if !should_log_risky_fault(RISKY_DRIVER_CALL_DEPTH.with(Cell::get), record.ExceptionCode.0) {
        return;
    }

    let module = module_name_containing(record.ExceptionAddress)
        .unwrap_or_else(|| "<unknown module>".to_string());

    // Matches this file's existing convention, a few lines below, of never
    // letting the act of logging itself bring the process down harder or
    // differently than the fault already would.
    let _ = std::panic::catch_unwind(|| {
        log::error!(
            "risky DXGI/D3D12 driver call raised exception {:#x} at {:?} in {} \
             ({} parameter(s)); not attempting recovery, letting it propagate",
            record.ExceptionCode.0,
            record.ExceptionAddress,
            module,
            record.NumberParameters,
        );
    });
}

/// Resolves a code address to the file name of the module containing it, via
/// `GetModuleHandleExW`'s by-address lookup. Best-effort: any failure (null
/// address, address not inside any loaded module, name unavailable) yields
/// `None` rather than panicking -- this runs inside a vectored exception
/// handler, the last place that should ever introduce a new way to fault.
fn module_name_containing(address: *mut core::ffi::c_void) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };

    if address.is_null() {
        return None;
    }
    let mut hmodule = Default::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address as *const u16),
            &mut hmodule,
        )
        .ok()?;
    }
    let mut buf = [0u16; 260];
    let len = unsafe { GetModuleFileNameW(hmodule, &mut buf) };
    if len == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    Some(path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string())
}

const MESSAGE_PREFIXES: &[(&str, log::Level)] = &[
    ("CORRUPTION", log::Level::Error),
    ("ERROR", log::Level::Error),
    ("WARNING", log::Level::Warn),
    ("INFO", log::Level::Info),
    ("MESSAGE", log::Level::Debug),
];

/// The longest message, in characters, that the handler reads from the record.
const MAX_DEBUG_MESSAGE_LEN: usize = 64 * 1024;

/// The text that `OutputDebugString` puts in an exception record.
///
/// `DBG_PRINTEXCEPTION_C` (ANSI) and `DBG_PRINTEXCEPTION_WIDE_C` carry two
/// parameters: the length of the text in characters, the terminating NUL
/// included, and a pointer to the text. The text is **behind that pointer**;
/// the parameter array itself is not the text.
///
/// # Safety
///
/// `pointer` must be null or address `length` readable characters (`u8`, or
/// `u16` when `wide`), as the record of those two exception codes guarantees.
unsafe fn read_debug_message(wide: bool, length: usize, pointer: usize) -> Option<String> {
    if pointer == 0 || length == 0 || length > MAX_DEBUG_MESSAGE_LEN {
        return None;
    }
    if wide {
        if pointer % core::mem::align_of::<u16>() != 0 {
            return None;
        }
        // SAFETY: the caller guarantees `length` readable `u16`s at `pointer`.
        let units = unsafe { core::slice::from_raw_parts(pointer as *const u16, length) };
        let units = units.split(|&unit| unit == 0).next().unwrap_or(units);
        Some(String::from_utf16_lossy(units))
    } else {
        // SAFETY: the caller guarantees `length` readable bytes at `pointer`.
        let bytes = unsafe { core::slice::from_raw_parts(pointer as *const u8, length) };
        let bytes = bytes.split(|&byte| byte == 0).next().unwrap_or(bytes);
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// The level and the text of a debug layer message, or `None` for what is not
/// worth a log line: text that is not from D3D12, and the spam.
fn classify_debug_message(message: &str) -> Option<(log::Level, &str)> {
    let message = message
        .strip_prefix("D3D12 ")?
        .trim_end_matches("\n\0")
        .trim_end_matches("[ STATE_CREATION WARNING #0: UNKNOWN]");

    let (message, level) = match MESSAGE_PREFIXES
        .iter()
        .find(|&&(prefix, _)| message.starts_with(prefix))
    {
        // Past the prefix and the ": " after it.
        Some(&(prefix, level)) => (message.get(prefix.len() + 2..)?, level),
        None => (message, log::Level::Debug),
    };

    if level == log::Level::Warn && message.contains("#82") {
        // This is are useless spammy warnings (#820, #821):
        // "The application did not pass any clear value to resource creation"
        return None;
    }

    if level == log::Level::Warn && message.contains("DRAW_EMPTY_SCISSOR_RECTANGLE") {
        // This is normal, WebGPU allows passing empty scissor rectangles.
        return None;
    }

    Some((level, message))
}

unsafe extern "system" fn output_debug_string_handler(
    exception_info: *mut Debug::EXCEPTION_POINTERS,
) -> i32 {
    // See https://stackoverflow.com/a/41480827
    let record = unsafe { &*(*exception_info).ExceptionRecord };
    if record.NumberParameters != 2 {
        log_if_fault_in_risky_driver_call(record);
        return Debug::EXCEPTION_CONTINUE_SEARCH;
    }
    let wide = match record.ExceptionCode {
        Foundation::DBG_PRINTEXCEPTION_C => false,
        Foundation::DBG_PRINTEXCEPTION_WIDE_C => true,
        _ => {
            log_if_fault_in_risky_driver_call(record);
            return Debug::EXCEPTION_CONTINUE_SEARCH;
        }
    };

    // SAFETY: for these two codes the two parameters are the length and the
    // pointer of the text (see `read_debug_message`).
    let Some(message) = (unsafe {
        read_debug_message(
            wide,
            record.ExceptionInformation[0],
            record.ExceptionInformation[1],
        )
    }) else {
        return Debug::EXCEPTION_CONTINUE_SEARCH;
    };

    let Some((level, message)) = classify_debug_message(&message) else {
        return Debug::EXCEPTION_CONTINUE_SEARCH;
    };

    let _ = std::panic::catch_unwind(|| {
        log::log!(level, "{}", message);
    });

    if cfg!(debug_assertions) && level == log::Level::Error {
        // Set canary and continue
        crate::VALIDATION_CANARY.add(message.to_string());
    }

    Debug::EXCEPTION_CONTINUE_EXECUTION
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Outside any `RiskyDriverCallGuard`-guarded span, nothing should ever
    /// be logged -- this is what keeps the diagnostic scoped to the exact
    /// call sites it was added for, instead of firing for any exception
    /// anywhere in the process.
    #[test]
    fn nothing_logs_outside_a_risky_call() {
        assert!(!should_log_risky_fault(0, 0xC0000005u32 as i32));
        assert!(!should_log_risky_fault(0, CXX_EH_EXCEPTION_CODE));
    }

    /// A genuine fault inside a guarded span must be logged.
    #[test]
    fn a_real_fault_inside_a_risky_call_logs() {
        assert!(should_log_risky_fault(1, 0xC0000005u32 as i32)); // access violation
        assert!(should_log_risky_fault(1, 0xC0000002u32 as i32)); // STATUS_NOT_IMPLEMENTED, crash #3
    }

    /// A caught Rust panic unwinding through a guarded span raises the MSVC
    /// C++ EH code as it unwinds -- it must NOT be logged here, since the
    /// `catch_unwind` that caught it already produces its own log line, and
    /// double-reporting the same, already-recovered event as though it were
    /// a fresh, unhandled fault would be actively misleading.
    #[test]
    fn a_caught_panic_unwinding_through_a_risky_call_does_not_log() {
        assert!(!should_log_risky_fault(1, CXX_EH_EXCEPTION_CODE));
    }

    /// Nested guards (not expected in practice today, but cheap to make
    /// safe) must not have the inner guard's `Drop` clear a depth the outer
    /// guard still needs.
    #[test]
    fn nested_guards_do_not_clear_each_others_depth() {
        RISKY_DRIVER_CALL_DEPTH.with(|d| assert_eq!(d.get(), 0, "test isolation assumption"));

        let outer = RiskyDriverCallGuard::enter();
        assert!(should_log_risky_fault(
            RISKY_DRIVER_CALL_DEPTH.with(Cell::get),
            0xC0000005u32 as i32
        ));
        {
            let inner = RiskyDriverCallGuard::enter();
            assert!(should_log_risky_fault(
                RISKY_DRIVER_CALL_DEPTH.with(Cell::get),
                0xC0000005u32 as i32
            ));
            drop(inner);
        }
        // The inner guard dropped, but the outer one is still live: a fault
        // right now is still inside a risky call as far as the outer caller
        // is concerned.
        assert!(should_log_risky_fault(
            RISKY_DRIVER_CALL_DEPTH.with(Cell::get),
            0xC0000005u32 as i32
        ));
        drop(outer);
        assert!(!should_log_risky_fault(
            RISKY_DRIVER_CALL_DEPTH.with(Cell::get),
            0xC0000005u32 as i32
        ));
    }

    /// The text is behind the pointer of the record; reading the parameter
    /// array as if it were the text gave noise, and every message was dropped.
    #[test]
    fn an_ansi_message_is_read_from_its_pointer() {
        let text = b"D3D12 ERROR: something\n\0";
        // SAFETY: `text` is `len` readable bytes.
        let message = unsafe { read_debug_message(false, text.len(), text.as_ptr() as usize) };
        assert_eq!(message.as_deref(), Some("D3D12 ERROR: something\n"));
    }

    #[test]
    fn a_wide_message_is_read_from_its_pointer() {
        let text: Vec<u16> = "D3D12 WARNING: ключ\0".encode_utf16().collect();
        // SAFETY: `text` is `len` readable `u16`s.
        let message = unsafe { read_debug_message(true, text.len(), text.as_ptr() as usize) };
        assert_eq!(message.as_deref(), Some("D3D12 WARNING: ключ"));
    }

    /// What the record may carry that cannot be read: nothing, or a length that
    /// no message has.
    #[test]
    fn an_unreadable_record_gives_no_message() {
        let text = b"x\0";
        // SAFETY: none of these reads touches memory.
        unsafe {
            assert_eq!(read_debug_message(false, 2, 0), None);
            assert_eq!(read_debug_message(false, 0, text.as_ptr() as usize), None);
            assert_eq!(
                read_debug_message(false, MAX_DEBUG_MESSAGE_LEN + 1, text.as_ptr() as usize),
                None
            );
            assert_eq!(read_debug_message(true, 2, 1), None, "misaligned");
        }
    }

    /// Text after a NUL is not part of the message, whatever the length says.
    #[test]
    fn a_message_ends_at_its_first_nul() {
        let text = b"D3D12 INFO: one\0two\0";
        // SAFETY: `text` is `len` readable bytes.
        let message = unsafe { read_debug_message(false, text.len(), text.as_ptr() as usize) };
        assert_eq!(message.as_deref(), Some("D3D12 INFO: one"));
    }

    #[test]
    fn the_level_and_the_text_of_a_message_are_split() {
        use log::Level;
        assert_eq!(
            classify_debug_message("D3D12 ERROR: bad thing\n\0"),
            Some((Level::Error, "bad thing"))
        );
        assert_eq!(
            classify_debug_message("D3D12 CORRUPTION: heap"),
            Some((Level::Error, "heap"))
        );
        assert_eq!(
            classify_debug_message("D3D12 INFO: fine"),
            Some((Level::Info, "fine"))
        );
        assert_eq!(
            classify_debug_message("D3D12 something else"),
            Some((Level::Debug, "something else"))
        );
    }

    /// Text that is not from D3D12 is not ours, and the spam is not logged.
    #[test]
    fn what_is_not_worth_a_log_line_is_dropped() {
        assert_eq!(classify_debug_message("DXGI ERROR: not ours"), None);
        assert_eq!(classify_debug_message(""), None);
        assert_eq!(
            classify_debug_message("D3D12 WARNING: #820 no clear value"),
            None
        );
        assert_eq!(
            classify_debug_message("D3D12 WARNING: DRAW_EMPTY_SCISSOR_RECTANGLE"),
            None
        );
        // A prefix with nothing after it used to panic on the slice.
        assert_eq!(classify_debug_message("D3D12 ERROR"), None);
    }

    /// Serialises the tests that use the one handler of the process.
    static HANDLER_TESTS: Mutex<()> = Mutex::new(());

    /// The handler is removed by the handle that was returned for it. Removing
    /// it by the address of the function, as this used to, fails and leaves it
    /// registered for good.
    #[test]
    fn the_last_guard_removes_the_handler_by_its_handle() {
        let _serial = HANDLER_TESTS.lock();
        assert_eq!(handler_state(), (None, 0), "test isolation assumption");

        let first = ExceptionHandlerGuard::register();
        let (handle, users) = handler_state();
        let handle = handle.expect("the handler is registered");
        assert_eq!(users, 1);

        // A second device shares the one registration.
        let second = ExceptionHandlerGuard::register();
        assert_eq!(handler_state(), (Some(handle), 2));

        drop(first);
        assert_eq!(handler_state(), (Some(handle), 1), "still needed");

        drop(second);
        assert_eq!(handler_state(), (None, 0));
        // SAFETY: a stale handle is passed on purpose; the call only looks it up.
        let removed_again = unsafe { Debug::RemoveVectoredExceptionHandler(handle as *const _) };
        assert_eq!(removed_again, 0, "the handler was already removed");
    }

    /// A device that fails to be created drops its guard on the way out.
    #[test]
    fn a_failed_creation_takes_the_registration_back() {
        let _serial = HANDLER_TESTS.lock();
        assert_eq!(handler_state(), (None, 0), "test isolation assumption");

        let creation = || -> Result<(), ()> {
            let _guard = ExceptionHandlerGuard::register();
            assert_eq!(handler_state().1, 1);
            Err(())
        };
        assert_eq!(creation(), Err(()));

        assert_eq!(handler_state(), (None, 0));
    }

    /// Guards against a future accidental edit of the magic constant: it's
    /// the documented MSVC C++ EH exception code (the bytes spell "msc"),
    /// which Rust's own SEH-based unwinding on this target reuses.
    #[test]
    fn cxx_eh_exception_code_is_the_documented_value() {
        assert_eq!(CXX_EH_EXCEPTION_CODE as u32, 0xE06D7363);
    }
}
