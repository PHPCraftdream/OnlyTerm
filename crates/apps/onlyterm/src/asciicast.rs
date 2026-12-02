use anyhow::Context;
use chrono::serde::ts_seconds_option;
use chrono::{DateTime, Utc};
use clap::Parser;
use filedescriptor::FileDescriptor;
use onlyterm_config::ConfigHandle;
use onlyterm_term::color::ColorPalette;
use portable_pty::{native_pty_system, PtySize};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use termwiz::escape::parser::Parser as TWParser;
use termwiz::escape::Action;
use win::WinTty as Tty;

/// See <https://github.com/asciinema/asciinema/blob/develop/doc/asciicast-v2.md>
/// for file format specification
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Header {
    /// Must be 2 or higher
    pub version: u32,
    /// Initial terminal width (number of columns)
    pub width: u32,
    /// Initial terminal height (number of columns)
    pub height: u32,
    /// Unix timestamp of starting time of session
    #[serde(
        default,
        with = "ts_seconds_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub timestamp: Option<DateTime<Utc>>,
    /// Duration of the whole recording in seconds
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f32>,
    /// Used to reduce terminal inactivity (delays between frames)
    /// to a maximum of this amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_time_limit: Option<f32>,
    /// Command that was recorded
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Title of the asciicast
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Map of captured environment variables
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    /// Color theme of the recorded terminal
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<Theme>,
}

impl Header {
    fn new(config: &ConfigHandle, size: PtySize, prog: &[&OsStr]) -> Self {
        let mut env = HashMap::new();
        env.insert("TERM".to_string(), config.term.to_string());
        env.insert(
            "ONLYTERM_VERSION".to_string(),
            onlyterm_config::onlyterm_version().to_string(),
        );
        env.insert(
            "ONLYTERM_TARGET_TRIPLE".to_string(),
            onlyterm_config::onlyterm_target_triple().to_string(),
        );
        if let Ok(shell) = std::env::var("SHELL") {
            env.insert("SHELL".to_string(), shell);
        }
        if let Ok(lang) = std::env::var("LANG") {
            env.insert("LANG".to_string(), lang);
        }

        let palette: ColorPalette = config.resolved_palette.clone().into();
        let ansi_colors: Vec<String> = palette.colors.0[0..16]
            .iter()
            .map(|c| c.to_rgb_string())
            .collect();

        let theme = Theme {
            fg: palette.foreground.to_rgb_string(),
            bg: palette.background.to_rgb_string(),
            palette: ansi_colors.join(":"),
        };

        let command = if prog.is_empty() {
            None
        } else {
            let args: Vec<String> = prog
                .iter()
                .map(|s| s.to_string_lossy().to_string())
                .collect();
            Some(shell_words::join(&args))
        };

        Header {
            version: 2,
            height: size.rows.into(),
            width: size.cols.into(),
            timestamp: Some(Utc::now()),
            env,
            command,
            theme: Some(theme),
            ..Default::default()
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Theme {
    /// Normal text color
    pub fg: String,
    /// Normal background color
    pub bg: String,
    /// List of 8 or 16 colors separated by a colon character
    pub palette: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Event(pub f32, pub String, pub String);

/// Parses an event line. `number` counts from 1; the header is line 1.
fn parse_event(line: &str, number: usize) -> anyhow::Result<Event> {
    serde_json::from_str(line).with_context(|| format!("parsing the event on line {number}"))
}

/// The longest offset an event may have, about 100 years. Past that the replay
/// would wait for ever, and what an `Instant` can hold depends on the system.
const MAX_OFFSET_SECONDS: f32 = 3.2e9;

/// The moment of an event: its offset in seconds from `start`. The offset comes
/// from the file: negative, not-a-number or huge values are errors, not panics.
fn event_time(start: Instant, seconds: f32) -> anyhow::Result<Instant> {
    let offset = Duration::try_from_secs_f32(seconds)
        .map_err(|err| anyhow::anyhow!("invalid time offset {seconds}: {err}"))?;
    anyhow::ensure!(
        seconds <= MAX_OFFSET_SECONDS,
        "time offset {seconds} is too large"
    );
    start
        .checked_add(offset)
        .ok_or_else(|| anyhow::anyhow!("time offset {seconds} is too large"))
}

/// The actions of the output that was sent, for `--explain`. Parsing is work
/// and memory that grows with the recording, so it only happens when asked for.
struct SentLog {
    enabled: bool,
    parser: TWParser,
    actions: Vec<Action>,
}

impl SentLog {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            parser: TWParser::new(),
            actions: vec![],
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.enabled {
            let actions = &mut self.actions;
            self.parser.parse(bytes, |act| actions.push(act));
        }
    }
}

impl Event {
    fn log_output<W: Write>(mut w: W, elapsed: f32, output: &str) -> std::io::Result<()> {
        let event = Event(elapsed, "o".to_string(), output.to_string());
        writeln!(w, "{}", serde_json::to_string(&event)?)
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use filedescriptor::AsRawFileDescriptor;
    use std::fs::OpenOptions;
    use std::os::windows::io::AsRawHandle;
    use winapi::um::consoleapi::*;
    use winapi::um::wincon::*;
    use winapi::um::winnls::CP_UTF8;

    /// `Ok` for the non-zero result of a Win32 call that sets the last error
    /// when it fails; otherwise the error says which call it was.
    pub(super) fn check_win32(result: i32, what: &str) -> anyhow::Result<()> {
        if result != 0 {
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "{what} failed: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    pub struct WinTty {
        saved_input: u32,
        saved_output: u32,
        saved_cp: u32,
        read: FileDescriptor,
        write: FileDescriptor,
    }

    impl WinTty {
        pub fn new() -> anyhow::Result<Self> {
            let read =
                FileDescriptor::new(OpenOptions::new().read(true).write(true).open("CONIN$")?);
            let write =
                FileDescriptor::new(OpenOptions::new().read(true).write(true).open("CONOUT$")?);

            let mut saved_input = 0;
            let mut saved_output = 0;
            // SAFETY: read/write are valid console handles opened from CONIN$/CONOUT$;
            // GetConsoleMode/GetConsoleOutputCP are the documented console APIs and
            // the out-pointers (`&mut saved_input`/`saved_output`) are valid locals.
            // What is to be restored is read first, and checked: nothing is changed
            // until all of it is known, and a value that was not read is never
            // "restored".
            let saved_cp = unsafe {
                check_win32(
                    GetConsoleMode(read.as_raw_file_descriptor() as *mut _, &mut saved_input),
                    "GetConsoleMode(CONIN$)",
                )?;
                check_win32(
                    GetConsoleMode(write.as_raw_file_descriptor() as *mut _, &mut saved_output),
                    "GetConsoleMode(CONOUT$)",
                )?;
                let saved_cp = GetConsoleOutputCP();
                // Zero is how this function says that it failed.
                check_win32(i32::from(saved_cp != 0), "GetConsoleOutputCP")?;
                saved_cp
            };
            // SAFETY: SetConsoleOutputCP is the documented console API and CP_UTF8
            // is a valid code-page constant.
            check_win32(unsafe { SetConsoleOutputCP(CP_UTF8) }, "SetConsoleOutputCP")?;

            Ok(Self {
                saved_input,
                saved_output,
                saved_cp,
                read,
                write,
            })
        }

        /// Puts back what was there. Every step is tried even if one fails; the
        /// first failure is what is returned.
        pub fn set_cooked(&mut self) -> anyhow::Result<()> {
            // SAFETY: SetConsoleOutputCP/SetConsoleMode are the documented console
            // APIs; the read/write handles are valid, and saved_cp/saved_input/
            // saved_output are the mode values captured (and checked) at
            // construction time.
            let results = unsafe {
                [
                    check_win32(SetConsoleOutputCP(self.saved_cp), "SetConsoleOutputCP"),
                    check_win32(
                        SetConsoleMode(self.read.as_raw_handle() as *mut _, self.saved_input),
                        "SetConsoleMode(CONIN$)",
                    ),
                    check_win32(
                        SetConsoleMode(self.write.as_raw_handle() as *mut _, self.saved_output),
                        "SetConsoleMode(CONOUT$)",
                    ),
                ]
            };
            results.into_iter().collect()
        }

        pub fn set_raw(&mut self) -> anyhow::Result<()> {
            // SAFETY: SetConsoleMode is the documented console API; the read/write
            // handles are valid and the flag combinations
            // (ENABLE_VIRTUAL_TERMINAL_INPUT for input; ENABLE_PROCESSED_OUTPUT |
            // ENABLE_WRAP_AT_EOL_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING |
            // DISABLE_NEWLINE_AUTO_RETURN for output) are all valid documented modes.
            unsafe {
                check_win32(
                    SetConsoleMode(
                        self.read.as_raw_file_descriptor() as *mut _,
                        ENABLE_VIRTUAL_TERMINAL_INPUT,
                    ),
                    "SetConsoleMode(CONIN$)",
                )?;
                if let Err(err) = check_win32(
                    SetConsoleMode(
                        self.write.as_raw_file_descriptor() as *mut _,
                        ENABLE_PROCESSED_OUTPUT
                            | ENABLE_WRAP_AT_EOL_OUTPUT
                            | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                            | DISABLE_NEWLINE_AUTO_RETURN,
                    ),
                    "SetConsoleMode(CONOUT$)",
                ) {
                    // Half of a mode is worse than none: put the input back.
                    let _ = check_win32(
                        SetConsoleMode(self.read.as_raw_handle() as *mut _, self.saved_input),
                        "SetConsoleMode(CONIN$)",
                    );
                    return Err(err);
                }
            }
            Ok(())
        }

        pub fn get_size(&self) -> anyhow::Result<PtySize> {
            // SAFETY: CONSOLE_SCREEN_BUFFER_INFO is a repr(C) POD struct; zero
            // initialisation is valid (the value is overwritten below).
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
            // SAFETY: GetConsoleScreenBufferInfo is the documented console API;
            // self.write is a valid console handle and &mut info is a valid
            // out-pointer.
            let ok = unsafe {
                GetConsoleScreenBufferInfo(
                    self.write.as_raw_handle() as *mut _,
                    &mut info as *mut _,
                )
            };
            if ok == 0 {
                anyhow::bail!(
                    "GetConsoleScreenBufferInfo failed: {}",
                    std::io::Error::last_os_error()
                );
            }

            let cols = 1 + (info.srWindow.Right - info.srWindow.Left);
            let rows = 1 + (info.srWindow.Bottom - info.srWindow.Top);

            Ok(PtySize {
                rows: rows as u16,
                cols: cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
        }

        pub fn reader(&self) -> anyhow::Result<FileDescriptor> {
            Ok(self.read.try_clone()?)
        }

        pub fn write_all(&mut self, data: &[u8]) -> anyhow::Result<()> {
            Ok(self.write.write_all(data)?)
        }
    }

    impl Drop for WinTty {
        fn drop(&mut self) {
            let _ = self.set_cooked();
        }
    }
}

#[derive(Debug)]
enum Message {
    /// Input from the user
    Stdin(Vec<u8>),
    /// Output from the child tty
    Stdout(Vec<u8>),
    /// The output of the child tty has ended (end of file, or a read error).
    /// This is not the same as the child exiting: output can still be on its
    /// way after the child's exit status arrives, and the other way round.
    OutputEnded,
    /// Child process terminated
    Terminated(portable_pty::ExitStatus),
}

/// How long the rest of the output of an exited child is waited for.
const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// What a recording does with the messages of a session.
trait Session {
    /// Input from the user, for a child that is still running.
    fn stdin(&mut self, data: &[u8]) -> anyhow::Result<()>;
    fn stdout(&mut self, data: Vec<u8>) -> anyhow::Result<()>;
    /// The child has exited. Its output may still be on its way: close the
    /// pty here, so that the output ends.
    fn child_exited(&mut self);
}

/// Handles messages until the child has exited *and* its output has ended, so
/// that the last output is not lost to an exit status that arrives first.
/// After the exit, the end of the output is waited for at most `drain`.
/// Returns the exit status, if the child exited.
fn run_session(
    rx: &Receiver<Message>,
    session: &mut impl Session,
    drain: Duration,
) -> anyhow::Result<Option<portable_pty::ExitStatus>> {
    let mut status = None;
    let mut output_ended = false;
    let mut deadline = None;
    while !(status.is_some() && output_ended) {
        let msg = match deadline {
            None => match rx.recv() {
                Ok(msg) => msg,
                Err(_) => break,
            },
            Some(deadline) => {
                match rx.recv_timeout(Instant::now().saturating_duration_since(deadline)) {
                    Ok(msg) => msg,
                    Err(RecvTimeoutError::Timeout) => {
                        eprintln!("*** Gave up waiting for the end of the output");
                        break;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        };
        match msg {
            Message::Stdin(data) => {
                if status.is_none() {
                    session.stdin(&data)?;
                }
            }
            Message::Stdout(data) => session.stdout(data)?,
            Message::OutputEnded => output_ended = true,
            Message::Terminated(exit) => {
                status = Some(exit);
                deadline = Some(Instant::now() + drain);
                session.child_exited();
            }
        }
    }
    Ok(status)
}

/// Writes output to a cast file as events. JSON requires strings to be utf-8,
/// so only valid text is written: invalid bytes are skipped, and an incomplete
/// sequence at the end (it may straddle the buffer boundary) is held back
/// until the next chunk.
struct CastWriter<W: Write> {
    out: W,
    pending: Vec<u8>,
}

impl<W: Write> CastWriter<W> {
    fn new(out: W) -> Self {
        Self {
            out,
            pending: vec![],
        }
    }

    fn output(&mut self, elapsed: f32, data: &[u8]) -> std::io::Result<()> {
        self.pending.extend_from_slice(data);
        let mut text = String::new();
        let mut start = 0;
        loop {
            match std::str::from_utf8(&self.pending[start..]) {
                Ok(valid) => {
                    text.push_str(valid);
                    start = self.pending.len();
                    break;
                }
                Err(error) => {
                    let valid_len = error.valid_up_to();
                    // valid_up_to() guarantees the prefix is valid UTF-8, so this
                    // re-validation cannot fail.
                    let valid = std::str::from_utf8(&self.pending[start..start + valid_len])
                        .expect("Utf8Error::valid_up_to guarantees validity");
                    text.push_str(valid);
                    start += valid_len;
                    match error.error_len() {
                        // Invalid bytes: skip them and carry on with what follows
                        Some(invalid) => start += invalid,
                        // Incomplete sequence at the end: wait for more bytes
                        None => break,
                    }
                }
            }
        }
        self.pending.drain(..start);
        if text.is_empty() {
            return Ok(());
        }
        Event::log_output(&mut self.out, elapsed, &text)
    }

    /// An incomplete sequence left at the end can never become valid: drop it.
    fn finish(&mut self) -> std::io::Result<()> {
        self.pending.clear();
        self.out.flush()
    }
}

/// The recording of a live session.
struct Recording<'a, W: Write> {
    tty: &'a mut Tty,
    cast: CastWriter<W>,
    first_output: Instant,
    writer: Box<dyn Write + Send>,
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
}

impl<W: Write> Session for Recording<'_, W> {
    fn stdin(&mut self, data: &[u8]) -> anyhow::Result<()> {
        Ok(self.writer.write_all(data)?)
    }

    fn stdout(&mut self, data: Vec<u8>) -> anyhow::Result<()> {
        let elapsed = self.first_output.elapsed().as_secs_f32();
        self.tty.write_all(&data)?;
        Ok(self.cast.output(elapsed, &data)?)
    }

    fn child_exited(&mut self) {
        // Closing the pty makes the pending output arrive, then end.
        self.master.take();
    }
}

#[derive(Debug, Parser, Clone)]
pub struct RecordCommand {
    /// Start in the specified directory, instead of
    /// the default_cwd defined by your onlyterm configuration
    #[arg(long)]
    cwd: Option<std::path::PathBuf>,

    /// Save asciicast to the specified file, instead of
    /// using a random file name in the temp directory
    #[arg(short)]
    outfile: Option<std::path::PathBuf>,

    /// Start prog instead of the default_prog defined by your
    /// onlyterm configuration
    #[arg(value_parser)]
    prog: Vec<OsString>,
}

impl RecordCommand {
    pub fn run(&self, config: ConfigHandle) -> anyhow::Result<()> {
        let prog = self.prog.iter().map(|s| s.as_os_str()).collect::<Vec<_>>();

        let mut tty = Tty::new()?;
        let size = tty.get_size()?;

        let header = Header::new(&config, size, &prog);

        let (cast_file, cast_file_name) = match self.outfile.as_ref() {
            Some(outfile) => (
                std::fs::File::options()
                    .write(true)
                    .truncate(true)
                    .create(true)
                    .open(outfile)?,
                outfile.clone(),
            ),
            None => {
                tempfile::Builder::new()
                    .prefix("onlyterm-recording-")
                    // We use a .txt suffix for convenice when uploading to GH
                    .suffix(".cast.txt")
                    .tempfile()?
                    .keep()?
            }
        };
        let mut cast_file = BufWriter::new(cast_file);
        writeln!(cast_file, "{}", serde_json::to_string(&header)?)?;

        let pty_system = native_pty_system();
        let pair = pty_system.openpty(size)?;

        let cmd = config.build_prog(
            if self.prog.is_empty() {
                None
            } else {
                Some(prog)
            },
            config.default_prog.as_ref(),
            self.cwd.as_ref().or(config.default_cwd.as_ref()),
        )?;

        let mut child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let mut child_output = pair.master.try_clone_reader()?;

        tty.set_raw()?;

        let (tx, rx) = channel();

        {
            let tx = tx.clone();
            std::thread::spawn(move || -> anyhow::Result<()> {
                let mut buf = [0u8; 8192];
                let result = loop {
                    match child_output.read(&mut buf) {
                        Ok(0) => break Ok(()),
                        Ok(size) => tx.send(Message::Stdout(buf[0..size].to_vec()))?,
                        Err(err) => break Err(err),
                    }
                };
                // Always announced: the recording waits for it after the exit.
                tx.send(Message::OutputEnded).ok();
                Ok(result?)
            });
        }

        {
            let mut stdin = tty.reader()?;
            let tx = tx.clone();
            std::thread::spawn(move || -> anyhow::Result<()> {
                let mut buf = [0u8; 8192];
                loop {
                    let size = stdin.read(&mut buf)?;
                    if size == 0 {
                        break;
                    }
                    tx.send(Message::Stdin(buf[0..size].to_vec()))?;
                }
                Ok(())
            });
        }

        {
            let tx = tx;
            std::thread::spawn(move || -> anyhow::Result<()> {
                let status = child.wait()?;
                tx.send(Message::Terminated(status))?;
                Ok(())
            });
        }

        let first_output = Instant::now();
        let writer = pair.master.take_writer()?;
        let child_status = {
            let mut recording = Recording {
                tty: &mut tty,
                cast: CastWriter::new(&mut cast_file),
                first_output,
                writer,
                master: Some(pair.master),
            };
            let status = run_session(&rx, &mut recording, OUTPUT_DRAIN_TIMEOUT);
            // Flushed even when the session failed: keep what was recorded.
            let flushed = recording.cast.finish();
            let status = status?;
            flushed?;
            status
        };

        tty.set_cooked()?;
        eprintln!("Child status: {:?}", child_status);
        eprintln!("*** Finished recording to {}", cast_file_name.display());

        Ok(())
    }
}

#[derive(Debug, Parser, Clone)]
pub struct PlayCommand {
    /// Explain what is being sent/received
    #[arg(long)]
    explain: bool,

    /// Don't replay, just show the explanation
    #[arg(long, conflicts_with = "explain")]
    explain_only: bool,

    /// Just emit raw escape sequences all at once, with no timing information
    #[arg(long, conflicts_with = "explain")]
    cat: bool,

    cast_file: PathBuf,
}

impl PlayCommand {
    pub fn run(&self) -> anyhow::Result<()> {
        let mut cast_file = BufReader::new(
            std::fs::File::open(&self.cast_file)
                .with_context(|| format!("reading cast file {}", self.cast_file.display()))?,
        );
        let mut header_line = String::new();
        cast_file
            .read_line(&mut header_line)
            .context("reading Header line")?;

        let header: Header = serde_json::from_str(&header_line).context("parsing Header")?;

        if self.cat {
            for (index, line) in cast_file.lines().enumerate() {
                let line = line?;
                let event = parse_event(&line, index + 2)?;
                if event.1 != "o" {
                    continue;
                }
                std::io::stdout().write_all(event.2.as_bytes())?;
            }

            return Ok(());
        }

        let (tx, rx) = channel();
        let mut sent = SentLog::new(self.explain || self.explain_only);

        if self.explain_only {
            for (index, line) in cast_file.lines().enumerate() {
                let line = line?;
                let event = parse_event(&line, index + 2)?;
                if event.1 != "o" {
                    continue;
                }
                sent.feed(event.2.as_bytes());
            }
            drop(tx);
        } else {
            let mut tty = Tty::new()?;
            let size = tty.get_size()?;
            if u32::from(size.cols) < header.width || u32::from(size.rows) < header.height {
                anyhow::bail!(
                    "{} was recorded with width={} and height={}
                     but the current screen dimensions {}x{} are
                     too small to display it",
                    self.cast_file.display(),
                    header.width,
                    header.height,
                    size.cols,
                    size.rows
                );
            }

            tty.set_raw()?;

            {
                let mut stdin = tty.reader()?;
                let tx = tx;
                std::thread::spawn(move || -> anyhow::Result<()> {
                    let mut buf = [0u8; 8192];
                    loop {
                        let size = stdin.read(&mut buf)?;
                        if size == 0 {
                            break;
                        }
                        tx.send(Message::Stdin(buf[0..size].to_vec()))?;
                    }
                    Ok(())
                });
            }

            let start = Instant::now();

            for (index, line) in cast_file.lines().enumerate() {
                let line = line?;
                let event = parse_event(&line, index + 2)?;
                if event.1 != "o" {
                    continue;
                }
                let target = event_time(start, event.0)
                    .with_context(|| format!("event on line {}", index + 2))?;
                let duration = target.saturating_duration_since(Instant::now());
                std::thread::sleep(duration);

                tty.write_all(event.2.as_bytes())?;
                sent.feed(event.2.as_bytes());
            }

            std::thread::sleep(Duration::from_millis(100));

            tty.set_cooked()?;
        }

        if self.explain || self.explain_only {
            println!("> SENT");
            for s in summarize(sent.actions) {
                println!("\t{:?}", s);
            }
        }

        if !self.explain_only {
            if self.explain {
                println!("< RECV");
            }
            let mut parser = TWParser::new();
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    Message::Stdin(data) => {
                        if self.explain {
                            let answer_back = String::from_utf8_lossy(&data);
                            println!("\t{:?}", answer_back);
                            parser.parse(&data, |action| {
                                println!("\t{:?}", action);
                            });
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }

        Ok(())
    }
}

#[allow(dead_code)]
#[derive(Debug)]
enum Summarized {
    Action(Action),
    Print(String),
}

fn summarize(actions: Vec<Action>) -> Vec<Summarized> {
    let mut print = String::new();
    let mut res = vec![];
    for act in actions {
        match act {
            Action::Print(c) => print.push(c),
            act => {
                if !print.is_empty() {
                    res.push(Summarized::Print(print.escape_default().to_string()));
                    print.clear();
                }
                res.push(Summarized::Action(act));
            }
        }
    }
    if !print.is_empty() {
        res.push(Summarized::Print(print.escape_default().to_string()));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use portable_pty::ExitStatus;
    use std::sync::mpsc::channel;

    /// Records what a session was told, in order.
    #[derive(Default)]
    struct Log {
        stdin: Vec<Vec<u8>>,
        stdout: Vec<Vec<u8>>,
        exited: usize,
    }

    impl Session for Log {
        fn stdin(&mut self, data: &[u8]) -> anyhow::Result<()> {
            self.stdin.push(data.to_vec());
            Ok(())
        }
        fn stdout(&mut self, data: Vec<u8>) -> anyhow::Result<()> {
            self.stdout.push(data);
            Ok(())
        }
        fn child_exited(&mut self) {
            self.exited += 1;
        }
    }

    fn status() -> Message {
        Message::Terminated(ExitStatus::with_exit_code(0))
    }

    fn out(text: &str) -> Message {
        Message::Stdout(text.as_bytes().to_vec())
    }

    fn run(messages: Vec<Message>, drain: Duration) -> (Log, Option<ExitStatus>) {
        let (tx, rx) = channel();
        for message in messages {
            tx.send(message).unwrap();
        }
        // `tx` stays alive, like the stdin thread's sender: the end of the
        // session must come from the messages, not from a closed channel.
        let mut log = Log::default();
        let status = run_session(&rx, &mut log, drain).unwrap();
        drop(tx);
        (log, status)
    }

    #[test]
    fn output_that_arrives_after_the_exit_status_is_kept() {
        let (log, status) = run(
            vec![
                out("first"),
                status(),
                out("last line"),
                Message::OutputEnded,
            ],
            Duration::from_secs(30),
        );
        assert!(status.unwrap().success());
        assert_eq!(log.stdout, vec![b"first".to_vec(), b"last line".to_vec()]);
        assert_eq!(log.exited, 1);
    }

    #[test]
    fn the_end_of_the_output_before_the_exit_status_finishes_normally() {
        let (log, status) = run(
            vec![out("all"), Message::OutputEnded, status()],
            Duration::from_secs(30),
        );
        assert!(status.is_some());
        assert_eq!(log.stdout, vec![b"all".to_vec()]);
    }

    #[test]
    fn an_exit_without_the_end_of_the_output_gives_up_after_the_drain_time() {
        let started = Instant::now();
        let (log, status) = run(vec![out("some"), status()], Duration::from_millis(50));
        assert!(status.is_some());
        assert_eq!(log.stdout, vec![b"some".to_vec()]);
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn input_after_the_exit_is_not_sent_to_the_child() {
        let (log, _) = run(
            vec![
                Message::Stdin(b"before".to_vec()),
                status(),
                Message::Stdin(b"after".to_vec()),
                Message::OutputEnded,
            ],
            Duration::from_secs(30),
        );
        assert_eq!(log.stdin, vec![b"before".to_vec()]);
    }

    #[test]
    fn a_closed_channel_without_an_exit_ends_the_session() {
        let (tx, rx) = channel();
        tx.send(out("x")).unwrap();
        drop(tx);
        let mut log = Log::default();
        let status = run_session(&rx, &mut log, Duration::from_secs(30)).unwrap();
        assert!(status.is_none());
        assert_eq!(log.stdout.len(), 1);
    }

    fn events(cast: &[u8]) -> Vec<Event> {
        std::str::from_utf8(cast)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn valid_text_after_an_invalid_byte_is_written_in_the_same_chunk() {
        let mut cast = vec![];
        let mut writer = CastWriter::new(&mut cast);
        writer.output(1.0, b"A\xffB").unwrap();
        writer.finish().unwrap();
        let events = events(&cast);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].2, "AB");
    }

    #[test]
    fn several_invalid_bytes_in_a_row_are_all_skipped() {
        let mut cast = vec![];
        let mut writer = CastWriter::new(&mut cast);
        writer.output(0.5, b"\xff\xfeX\xffY\xfe").unwrap();
        writer.finish().unwrap();
        assert_eq!(events(&cast)[0].2, "XY");
    }

    #[test]
    fn a_sequence_split_across_chunks_is_joined() {
        let mut cast = vec![];
        let mut writer = CastWriter::new(&mut cast);
        let bytes = "é".as_bytes();
        writer.output(1.0, &[b'a', bytes[0]]).unwrap();
        writer.output(2.0, &[bytes[1], b'b']).unwrap();
        writer.finish().unwrap();
        let events = events(&cast);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].2, "a");
        assert_eq!(events[1].2, "éb");
    }

    #[test]
    fn an_invalid_byte_then_an_incomplete_sequence_keeps_only_the_incomplete_part() {
        let mut cast = vec![];
        let mut writer = CastWriter::new(&mut cast);
        let bytes = "é".as_bytes();
        writer.output(1.0, &[b'a', 0xff, b'b', bytes[0]]).unwrap();
        writer.output(2.0, &[bytes[1]]).unwrap();
        writer.finish().unwrap();
        let events = events(&cast);
        assert_eq!(events[0].2, "ab");
        assert_eq!(events[1].2, "é");
    }

    #[test]
    fn an_incomplete_sequence_at_the_very_end_is_dropped() {
        let mut cast = vec![];
        let mut writer = CastWriter::new(&mut cast);
        writer.output(1.0, &[b'a', "é".as_bytes()[0]]).unwrap();
        writer.finish().unwrap();
        let events = events(&cast);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].2, "a");
    }

    #[test]
    fn only_invalid_bytes_write_nothing() {
        let mut cast = vec![];
        let mut writer = CastWriter::new(&mut cast);
        writer.output(1.0, b"\xff\xff").unwrap();
        writer.finish().unwrap();
        assert!(cast.is_empty());
    }

    #[test]
    fn replay_keeps_no_actions_unless_it_explains() {
        let mut quiet = SentLog::new(false);
        quiet.feed(b"hello \x1b[1mworld\x1b[0m");
        assert!(quiet.actions.is_empty());

        let mut explained = SentLog::new(true);
        explained.feed(b"hello \x1b[1mworld\x1b[0m");
        assert!(!explained.actions.is_empty());
    }

    #[test]
    fn a_normal_time_offset_is_added_to_the_start() {
        let start = Instant::now();
        assert_eq!(
            event_time(start, 1.5).unwrap(),
            start + Duration::from_millis(1500)
        );
        assert_eq!(event_time(start, 0.0).unwrap(), start);
        assert!(event_time(start, 1e9).is_ok());
    }

    #[test]
    fn a_bad_time_offset_is_an_error_not_a_panic() {
        let start = Instant::now();
        for bad in [-1.0, f32::NAN, f32::INFINITY, f32::MAX, 1e19, 1e10] {
            assert!(event_time(start, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_bad_event_line_names_its_line_number() {
        let err = parse_event("not json", 7).unwrap_err();
        assert!(format!("{err:#}").contains("line 7"), "{err:#}");
        assert!(parse_event(r#"[0.5,"o","x"]"#, 2).is_ok());
    }
}

#[cfg(all(test, windows))]
mod win_tests {
    use super::win::check_win32;

    #[test]
    fn a_non_zero_result_is_success() {
        assert!(check_win32(1, "X").is_ok());
    }

    #[test]
    fn zero_is_an_error_that_names_the_call() {
        let err = check_win32(0, "SetConsoleMode(CONIN$)").unwrap_err();
        assert!(
            err.to_string()
                .starts_with("SetConsoleMode(CONIN$) failed: "),
            "{err}"
        );
    }
}
