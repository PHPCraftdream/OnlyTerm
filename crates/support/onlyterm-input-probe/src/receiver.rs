//! The child side of the stand. It reads the console the way the Codex
//! 0.178.0 terminal UI does on Windows: bracketed paste on, then (in
//! `codex-framed` mode) a DECRQM check of 2004 and 9001, and only if both are
//! answered as Codex requires, Win32 input mode plus `ENABLE_VIRTUAL_TERMINAL_INPUT`.
//! It reports to the driver through files, never through the pty it studies.

use crate::decode::{codex_draft, FramedDecoder, KeyRecord, NativeDecoder};
use crate::report::{Mode, Negotiation, Received};
use anyhow::{bail, Context};
use std::io::Write;
use std::path::Path;
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use winapi::shared::minwindef::DWORD;
use winapi::um::consoleapi::{
    GetConsoleMode, GetNumberOfConsoleInputEvents, ReadConsoleInputW, SetConsoleMode,
};
use winapi::um::fileapi::{CreateFileW, OPEN_EXISTING};
use winapi::um::handleapi::INVALID_HANDLE_VALUE;
use winapi::um::synchapi::WaitForSingleObject;
use winapi::um::winbase::WAIT_OBJECT_0;
use winapi::um::wincon::{
    ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
    INPUT_RECORD, KEY_EVENT,
};
use winapi::um::winnt::{FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GENERIC_WRITE, HANDLE};

/// Codex gives the terminal 250 ms; the stand allows more and reports the time.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const OVERALL: Duration = Duration::from_secs(15);
const NATIVE_QUIET: Duration = Duration::from_millis(500);

struct Console(HANDLE);

impl Console {
    fn open() -> anyhow::Result<Console> {
        let name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            bail!("open CONIN$: {}", std::io::Error::last_os_error());
        }
        Ok(Console(handle))
    }

    fn mode(&self) -> anyhow::Result<DWORD> {
        let mut mode = 0;
        if unsafe { GetConsoleMode(self.0, &mut mode) } == 0 {
            bail!("GetConsoleMode: {}", std::io::Error::last_os_error());
        }
        Ok(mode)
    }

    fn set_mode(&self, mode: DWORD) -> std::io::Result<()> {
        if unsafe { SetConsoleMode(self.0, mode) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Whether input is queued within `timeout`.
    fn wait(&self, timeout: Duration) -> bool {
        let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }

    fn pending(&self) -> usize {
        let mut count = 0;
        unsafe { GetNumberOfConsoleInputEvents(self.0, &mut count) };
        count as usize
    }

    /// Reads what is queued; returns key records and the number of all records.
    fn read(&self) -> anyhow::Result<(Vec<KeyRecord>, usize)> {
        let mut records: [INPUT_RECORD; 256] = unsafe { std::mem::zeroed() };
        let mut count: DWORD = 0;
        if unsafe { ReadConsoleInputW(self.0, records.as_mut_ptr(), 256, &mut count) } == 0 {
            bail!("ReadConsoleInputW: {}", std::io::Error::last_os_error());
        }
        let mut keys = Vec::new();
        for record in &records[..count as usize] {
            if record.EventType != KEY_EVENT {
                continue;
            }
            let key = unsafe { record.Event.KeyEvent() };
            keys.push(KeyRecord {
                key_down: key.bKeyDown != 0,
                repeat: key.wRepeatCount,
                vk: key.wVirtualKeyCode,
                scan: key.wVirtualScanCode,
                unit: unsafe { *key.uChar.UnicodeChar() },
                state: key.dwControlKeyState,
            });
        }
        Ok((keys, count as usize))
    }

    /// Reads and drops everything queued until the queue stays empty.
    fn drain(&self, quiet: Duration) -> anyhow::Result<usize> {
        let mut dropped = 0;
        let mut last = Instant::now();
        while last.elapsed() < quiet {
            if self.pending() > 0 {
                dropped += self.read()?.1;
                last = Instant::now();
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(dropped)
    }
}

fn out(text: &str) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

/// `ESC [ ? <code> ; <n> $ y` in `text`, as the mode value `n`.
fn mode_reply(text: &str, code: &str) -> Option<u8> {
    let head = format!("\x1b[?{code};");
    let at = text.find(&head)? + head.len();
    let rest = &text[at..];
    let digit = rest.chars().next()?.to_digit(10)? as u8;
    rest[1..].starts_with("$y").then_some(digit)
}

fn negotiate(console: &Console, mode: Mode) -> anyhow::Result<Negotiation> {
    let before = console.mode()?;
    let record_mode = before
        & !(ENABLE_LINE_INPUT
            | ENABLE_ECHO_INPUT
            | ENABLE_PROCESSED_INPUT
            | ENABLE_VIRTUAL_TERMINAL_INPUT);
    console.set_mode(record_mode)?;
    let mut negotiation = Negotiation {
        console_mode_before: before,
        console_mode_after: record_mode,
        ..Negotiation::default()
    };
    out("\x1b[?2004h")?;
    if mode == Mode::Native {
        return Ok(negotiation);
    }

    out("\x1b[?2004$p\x1b[?9001$p")?;
    let started = Instant::now();
    let mut units: Vec<u16> = Vec::new();
    while started.elapsed() < PROBE_TIMEOUT {
        if !console.wait(PROBE_TIMEOUT - started.elapsed()) {
            break;
        }
        for key in console.read()?.0 {
            if key.key_down && key.vk == 0 {
                units.push(key.unit);
            }
        }
        let text = String::from_utf16_lossy(&units);
        negotiation.reply_2004 = mode_reply(&text, "2004");
        negotiation.reply_9001 = mode_reply(&text, "9001");
        if negotiation.reply_2004.is_some() && negotiation.reply_9001.is_some() {
            negotiation.reply_ms = Some(started.elapsed().as_millis());
            break;
        }
    }

    // The fork accepts 1 or 3 for 2004, and 1 or 2 for 9001.
    let accepted = matches!(negotiation.reply_2004, Some(1 | 3))
        && matches!(negotiation.reply_9001, Some(1 | 2));
    if !accepted {
        negotiation.fallback_reason = Some(format!(
            "replies 2004={:?} 9001={:?}",
            negotiation.reply_2004, negotiation.reply_9001
        ));
        return Ok(negotiation);
    }
    out("\x1b[?9001h")?;
    match console.set_mode(record_mode | ENABLE_VIRTUAL_TERMINAL_INPUT) {
        Ok(()) => {
            negotiation.console_mode_after = console.mode()?;
            negotiation.framed =
                negotiation.console_mode_after & ENABLE_VIRTUAL_TERMINAL_INPUT != 0;
            if !negotiation.framed {
                negotiation.fallback_reason = Some("VT input flag did not stick".into());
            }
        }
        Err(err) => negotiation.fallback_reason = Some(format!("SetConsoleMode: {err}")),
    }
    Ok(negotiation)
}

fn publish(dir: &Path, name: &str, value: &impl serde::Serialize) -> anyhow::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(value)?)?;
    std::fs::rename(&tmp, dir.join(name))?;
    Ok(())
}

pub fn run(dir: &Path, mode: Mode) -> anyhow::Result<()> {
    let console = Console::open()?;
    let negotiation = negotiate(&console, mode).context("negotiate")?;
    // Replies to the terminal's own start-up queries must not read as input.
    console.drain(Duration::from_millis(300))?;
    publish(dir, "ready.json", &negotiation)?;

    let started = Instant::now();
    let mut received = Received::default();
    let mut framed = FramedDecoder::default();
    let mut native = NativeDecoder::default();
    let mut last_record: Option<Instant> = None;
    let framed_mode = mode == Mode::CodexFramed && negotiation.framed;

    loop {
        if started.elapsed() >= OVERALL {
            received.timed_out = true;
            break;
        }
        let mut wait = OVERALL - started.elapsed();
        if !framed_mode {
            if let Some(last) = last_record {
                match NATIVE_QUIET.checked_sub(last.elapsed()) {
                    Some(left) => wait = wait.min(left),
                    None => break,
                }
            }
        }
        if !console.wait(wait) {
            continue;
        }
        let (keys, count) = console.read()?;
        received.records += count;
        for key in keys {
            if received.head.len() < 60 {
                received.head.push(format!(
                    "{}/{}/{}/{}",
                    key.vk,
                    key.unit,
                    u8::from(key.key_down),
                    key.state
                ));
            }
            last_record = Some(Instant::now());
            if framed_mode {
                framed.push(key);
            } else {
                native.push(key);
            }
        }
        if framed_mode && !framed.pastes.is_empty() {
            break;
        }
    }

    if framed_mode {
        received.wire_units = framed.wire_units;
        received.keyboard_records = framed.keyboard_records;
        received.literal_frame_seen = framed.literal_frame_seen;
        received.pastes = framed.pastes.len();
        received.draft = framed.pastes.first().map(|paste| codex_draft(paste));
    } else {
        received.keyboard_records = native.records;
        received.draft = (native.records > 0).then(|| codex_draft(&native.draft()));
    }
    publish(dir, "result.json", &received)?;
    Ok(())
}
