//! The parent side of the stand: a real ConPTY from the pair beside this
//! executable, the OnlyTerm terminal model on its output (it answers the
//! receiver's queries itself), and the model's own paste encoding for input.

use crate::fixtures::Fixture;
use crate::report::{
    summarize, CaseReport, Host, Mode, Negotiation, Received, ReceivedSummary, Report, Status,
    API_VERSION,
};
use anyhow::Context;
use onlyterm_term::{Terminal, TerminalSize};
use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const READY_TIMEOUT: Duration = Duration::from_secs(15);
const RESULT_TIMEOUT: Duration = Duration::from_secs(25);

/// The pty input, remembering every byte the model writes to it.
#[derive(Clone)]
struct Recorder {
    inner: Arc<Mutex<Box<dyn Write + Send>>>,
    log: Arc<Mutex<Vec<u8>>>,
}

impl Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.lock().unwrap().write(buf)?;
        self.log.lock().unwrap().extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.lock().unwrap().flush()
    }
}

fn sha256(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect(),
    )
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Where `conpty.dll` was loaded from, if it is loaded at all.
fn loaded_conpty() -> Option<PathBuf> {
    use winapi::um::libloaderapi::{GetModuleFileNameW, GetModuleHandleW};
    unsafe {
        let module = GetModuleHandleW(wide("conpty.dll").as_ptr());
        if module.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
        (len > 0 && len < buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// The image of the `OpenConsole.exe` that this process started.
fn started_open_console() -> Option<PathBuf> {
    use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
    use winapi::um::processthreadsapi::OpenProcess;
    use winapi::um::tlhelp32::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use winapi::um::winbase::QueryFullProcessImageNameW;
    use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;
    let me = std::process::id();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case("OpenConsole.exe") && entry.th32ParentProcessID == me {
                let process =
                    OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
                if !process.is_null() {
                    let mut buf = [0u16; 1024];
                    let mut size = buf.len() as u32;
                    if QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut size) != 0 {
                        found = Some(PathBuf::from(String::from_utf16_lossy(
                            &buf[..size as usize],
                        )));
                    }
                    CloseHandle(process);
                }
                if found.is_some() {
                    break;
                }
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (
        a.parent().map(|p| p.canonicalize()),
        b.parent().map(|p| p.canonicalize()),
    ) {
        (Some(Ok(a)), Some(Ok(b))) => a == b,
        _ => false,
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

struct Outcome {
    report: CaseReport,
    open_console: Option<PathBuf>,
}

fn run_case(
    workdir: &Path,
    index: usize,
    mode: Mode,
    fixture: &Fixture,
) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let dir = workdir.join(format!("case-{index}"));
    std::fs::create_dir_all(&dir)?;

    let pair = NativePtySystem::default().openpty(PtySize {
        rows: 30,
        cols: 100,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let (master, slave) = (pair.master, pair.slave);
    let mut command = CommandBuilder::new(std::env::current_exe()?);
    command.arg("receive");
    command.env("ONLYTERM_PROBE_DIR", &dir);
    command.env("ONLYTERM_PROBE_MODE", mode.name());
    command.cwd(&dir);
    let mut child = slave.spawn_command(command).context("spawn receiver")?;
    drop(slave);

    let log = Arc::new(Mutex::new(Vec::new()));
    let writer = Recorder {
        inner: Arc::new(Mutex::new(master.take_writer()?)),
        log: log.clone(),
    };
    let mut terminal = Terminal::new(
        TerminalSize {
            rows: 30,
            cols: 100,
            pixel_width: 800,
            pixel_height: 480,
            dpi: 96,
        },
        Arc::new(onlyterm_config::TermConfig::new()),
        "OnlyTerm",
        onlyterm_config::onlyterm_version(),
        Box::new(writer),
    );
    terminal.enable_conpty_quirks();

    let (tx, rx) = channel::<Vec<u8>>();
    let mut reader = master.try_clone_reader()?;
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = std::io::Read::read(&mut reader, &mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let open_console = started_open_console();

    let expected_wire = format!("\x1b[200~{}\x1b[201~", fixture.text);
    let mut pasted_at: Option<Instant> = None;
    let mut payload: Vec<u8> = Vec::new();
    let mut negotiation: Option<Negotiation> = None;
    let mut received: Option<Received> = None;
    let mut keyboard_encoding = String::new();

    loop {
        match rx.recv_timeout(Duration::from_millis(15)) {
            Ok(bytes) => terminal.advance_bytes(&bytes),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        match pasted_at {
            None => {
                if let Some(ready) = read_json::<Negotiation>(&dir.join("ready.json")) {
                    keyboard_encoding = format!("{:?}", terminal.get_keyboard_encoding());
                    negotiation = Some(ready);
                    let from = log.lock().unwrap().len();
                    terminal.send_paste(fixture.text)?;
                    // The model's writer queues; wait for the bytes to reach
                    // the pty. Output is not applied meanwhile, so no reply of
                    // the model can mix into the payload.
                    let until = Instant::now() + Duration::from_secs(3);
                    while log.lock().unwrap().len() < from + expected_wire.len()
                        && Instant::now() < until
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    payload = log.lock().unwrap()[from..].to_vec();
                    pasted_at = Some(Instant::now());
                } else if started.elapsed() > READY_TIMEOUT {
                    break;
                }
            }
            Some(at) => {
                received = read_json::<Received>(&dir.join("result.json"));
                if received.is_some() || at.elapsed() > RESULT_TIMEOUT {
                    break;
                }
            }
        }
    }

    // Our own receiver only: it is the process this run started.
    if child.try_wait()?.is_none() {
        std::thread::sleep(Duration::from_millis(200));
        if child.try_wait()?.is_none() {
            child.kill().ok();
        }
    }
    // Closing a pseudo console can wait on output; do it off this thread.
    std::thread::spawn(move || drop(master));

    let payload_as_expected = payload == expected_wire.as_bytes();
    let draft = received
        .as_ref()
        .and_then(|r| r.draft.as_deref())
        .map(|actual| summarize(actual, fixture.draft));
    let (status, first_divergence, detail) = judge(
        mode,
        &negotiation,
        pasted_at.is_some(),
        payload_as_expected,
        received.as_ref(),
        draft.as_ref().map(|d| d.equal),
    );
    if std::env::var_os("ONLYTERM_PROBE_DUMP").is_some() {
        if let Some(r) = &received {
            eprintln!(
                "dump {}/{}: head={:?} draft={:?}",
                mode.name(),
                fixture.id,
                r.head,
                r.draft
            );
        }
        eprintln!("dump payload={:?}", String::from_utf8_lossy(&payload));
    }
    Ok(Outcome {
        open_console,
        report: CaseReport {
            case: format!("{}/{}", mode.name(), fixture.id),
            mode,
            fixture: fixture.id.to_string(),
            status,
            first_divergence,
            detail,
            model_keyboard_encoding: keyboard_encoding,
            payload_bytes: payload.len(),
            payload_as_expected,
            negotiation,
            received: received.as_ref().map(|r| ReceivedSummary {
                records: r.records,
                wire_units: r.wire_units,
                keyboard_records: r.keyboard_records,
                literal_frame_seen: r.literal_frame_seen,
                pastes: r.pastes,
                timed_out: r.timed_out,
            }),
            draft,
            elapsed_ms: started.elapsed().as_millis(),
        },
    })
}

fn judge(
    mode: Mode,
    negotiation: &Option<Negotiation>,
    pasted: bool,
    payload_ok: bool,
    received: Option<&Received>,
    draft_equal: Option<bool>,
) -> (Status, &'static str, String) {
    let Some(negotiation) = negotiation else {
        return (
            Status::Blocked,
            "negotiation",
            "the receiver never became ready".into(),
        );
    };
    if mode == Mode::CodexFramed && !negotiation.framed {
        return (
            Status::Blocked,
            "negotiation",
            format!(
                "framed paste was not negotiated: {}",
                negotiation.fallback_reason.as_deref().unwrap_or("unknown")
            ),
        );
    }
    if !pasted {
        return (Status::Blocked, "negotiation", "nothing was pasted".into());
    }
    if !payload_ok {
        return (
            Status::Fail,
            "model_encoding",
            "bytes handed to the pty differ from ESC[200~ + text + ESC[201~".into(),
        );
    }
    let Some(received) = received else {
        return (
            Status::Fail,
            "receiver",
            "no result from the receiver".into(),
        );
    };
    if received.timed_out && received.pastes == 0 && mode == Mode::CodexFramed {
        return (
            Status::Fail,
            "receiver",
            "the paste never completed at the receiver".into(),
        );
    }
    match draft_equal {
        Some(true) => (
            Status::Pass,
            "none",
            "draft equals the expected text".into(),
        ),
        Some(false) => (
            Status::Fail,
            "draft",
            "the receiver's draft differs from the pasted text".into(),
        ),
        None => (
            Status::Fail,
            "receiver",
            "the receiver produced no draft".into(),
        ),
    }
}

fn windows_version() -> String {
    std::process::Command::new("cmd")
        .args(["/c", "ver"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Runs every case and writes the report. Exit code: 0 all pass, 1 a failure,
/// 2 a case that did not reach the mode it needs.
pub fn run(out: &Path, cases: &[(Mode, &'static Fixture)]) -> anyhow::Result<i32> {
    let exe = std::env::current_exe()?;
    let workdir = std::env::temp_dir().join(format!("onlyterm-input-probe-{}", std::process::id()));
    std::fs::create_dir_all(&workdir)?;

    let mut reports = Vec::new();
    let mut open_console = None;
    for (index, (mode, fixture)) in cases.iter().enumerate() {
        let outcome = run_case(&workdir, index, *mode, fixture)?;
        open_console = open_console.or(outcome.open_console);
        reports.push(outcome.report);
    }

    let conpty = loaded_conpty();
    let host = Host {
        conpty_loaded_beside_driver: conpty.as_deref().is_some_and(|p| same_dir(p, &exe)),
        conpty_sha256: conpty.as_deref().and_then(sha256),
        open_console_sha256: open_console.as_deref().and_then(sha256),
        open_console_found: open_console.is_some(),
    };
    let count = |status: fn(&Status) -> bool| reports.iter().filter(|r| status(&r.status)).count();
    let report = Report {
        api_version: API_VERSION,
        driver_sha256: sha256(&exe),
        os: format!("{} / {}", windows_version(), std::env::consts::ARCH),
        host,
        passed: count(|s| matches!(s, Status::Pass)),
        failed: count(|s| matches!(s, Status::Fail)),
        blocked: count(|s| matches!(s, Status::Blocked)),
        cases: reports,
    };
    std::fs::write(out, serde_json::to_vec_pretty(&report)?)?;
    std::fs::remove_dir_all(&workdir).ok();
    Ok(if report.failed > 0 {
        1
    } else if report.blocked > 0 {
        2
    } else {
        0
    })
}

/// A real application in the pty, pasted into through the model's own paste.
pub struct AppOptions {
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub envs: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub fixture: &'static Fixture,
    /// Text on the screen that says the editor is ready for input.
    pub ready: String,
    pub ready_timeout: Duration,
    pub settle: Duration,
    pub size: (u16, u16),
    pub out: PathBuf,
}

#[derive(serde::Serialize)]
struct AppReport {
    api_version: u32,
    host: Host,
    app: String,
    fixture: String,
    status: Status,
    detail: String,
    reached_ready: bool,
    ready_ms: Option<u128>,
    exited_early: bool,
    payload_as_expected: bool,
    lines_found: Vec<bool>,
    in_order: bool,
    leak_seen: bool,
}

fn visible_rows(terminal: &Terminal) -> Vec<String> {
    let screen = terminal.screen();
    let first = screen.phys_row(0);
    screen
        .lines_in_phys_range(first..first + screen.physical_rows)
        .iter()
        .map(|line| line.as_str().trim_end().to_string())
        .collect()
}

/// A screen row holds a pasted line. An application draws a tab as spaces, so
/// the pieces between tabs must come in order rather than the tab itself.
fn row_has_line(row: &str, line: &str) -> bool {
    let mut from = 0;
    for piece in line.split('\t').filter(|piece| !piece.is_empty()) {
        match row[from..].find(piece) {
            Some(at) => from += at + piece.len(),
            None => return false,
        }
    }
    true
}

pub fn run_app(options: &AppOptions) -> anyhow::Result<i32> {
    let (cols, rows) = options.size;
    let pair = NativePtySystem::default().openpty(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let (master, slave) = (pair.master, pair.slave);
    let mut command = CommandBuilder::new(&options.exe);
    for arg in &options.args {
        command.arg(arg);
    }
    // A clean environment: no token or setting of whoever runs the stand
    // reaches the application. What it needs is named in `--env`.
    command.env_clear();
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    command.env("SystemRoot", &system);
    command.env("windir", &system);
    command.env("ComSpec", format!(r"{system}\System32\cmd.exe"));
    command.env("PATH", format!(r"{system}\System32;{system}"));
    command.env("PATHEXT", ".COM;.EXE;.BAT;.CMD");
    for (key, value) in &options.envs {
        command.env(key, value);
    }
    command.cwd(&options.cwd);
    let mut child = slave
        .spawn_command(command)
        .context("spawn the application")?;
    drop(slave);

    let log = Arc::new(Mutex::new(Vec::new()));
    let writer = Recorder {
        inner: Arc::new(Mutex::new(master.take_writer()?)),
        log: log.clone(),
    };
    let mut terminal = Terminal::new(
        TerminalSize {
            rows: rows as usize,
            cols: cols as usize,
            pixel_width: cols as usize * 8,
            pixel_height: rows as usize * 16,
            dpi: 96,
        },
        Arc::new(onlyterm_config::TermConfig::new()),
        "OnlyTerm",
        onlyterm_config::onlyterm_version(),
        Box::new(writer),
    );
    terminal.enable_conpty_quirks();
    let (tx, rx) = channel::<Vec<u8>>();
    let mut reader = master.try_clone_reader()?;
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = std::io::Read::read(&mut reader, &mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let open_console = started_open_console();

    let started = Instant::now();
    let mut ready_ms = None;
    let mut exited_early = false;
    while started.elapsed() < options.ready_timeout {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(bytes) => terminal.advance_bytes(&bytes),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                exited_early = true;
                break;
            }
        }
        if visible_rows(&terminal)
            .iter()
            .any(|row| row.contains(&options.ready))
        {
            ready_ms = Some(started.elapsed().as_millis());
            break;
        }
    }

    let expected_wire = format!("\x1b[200~{}\x1b[201~", options.fixture.text);
    let mut payload_as_expected = false;
    if ready_ms.is_some() {
        // Let the application finish drawing before it is pasted into.
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(20)) {
                terminal.advance_bytes(&bytes);
            }
        }
        let from = log.lock().unwrap().len();
        terminal.send_paste(options.fixture.text)?;
        let until = Instant::now() + Duration::from_secs(3);
        while log.lock().unwrap().len() < from + expected_wire.len() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let sent = log.lock().unwrap()[from..].to_vec();
        // Without bracketed paste the model sends the bare text, with the
        // line ends its configuration asks for (LF or CR).
        payload_as_expected = sent == expected_wire.as_bytes()
            || (!sent.starts_with(b"\x1b[200~")
                && (sent == options.fixture.text.as_bytes()
                    || sent == options.fixture.text.replace('\n', "\r").as_bytes()));
        let until = Instant::now() + options.settle;
        while Instant::now() < until {
            if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(20)) {
                terminal.advance_bytes(&bytes);
            }
        }
    }

    let screen = visible_rows(&terminal);
    if std::env::var_os("ONLYTERM_PROBE_DUMP").is_some() {
        for (index, row) in screen.iter().enumerate() {
            if !row.is_empty() {
                eprintln!("screen {index:>2}: {row:?}");
            }
        }
    }
    let mut lines_found = Vec::new();
    let mut at = 0;
    let mut in_order = true;
    for line in options.fixture.text.split('\n') {
        if line.is_empty() {
            lines_found.push(true);
            continue;
        }
        match screen
            .iter()
            .skip(at)
            .position(|row| row_has_line(row, line))
        {
            Some(found) => {
                at += found + 1;
                lines_found.push(true);
            }
            None => {
                in_order = false;
                lines_found.push(false);
            }
        }
    }
    let leak_seen = screen
        .iter()
        .any(|row| row.contains('\x1b') || row.contains(";1;0;1_") || row.contains("[0;0;"));

    if child.try_wait()?.is_none() {
        // The application this run started, nothing else.
        child.kill().ok();
    }
    std::thread::spawn(move || drop(master));

    let (status, detail) = if ready_ms.is_none() {
        (
            Status::Blocked,
            "the application did not reach its editor".to_string(),
        )
    } else if lines_found.iter().all(|found| *found) && in_order && !leak_seen {
        (
            Status::Pass,
            "every pasted line is on the screen".to_string(),
        )
    } else {
        (
            Status::Fail,
            "pasted text is missing or garbled on the screen".to_string(),
        )
    };
    let conpty = loaded_conpty();
    let exe = std::env::current_exe()?;
    let report = AppReport {
        api_version: API_VERSION,
        host: Host {
            conpty_loaded_beside_driver: conpty.as_deref().is_some_and(|p| same_dir(p, &exe)),
            conpty_sha256: conpty.as_deref().and_then(sha256),
            open_console_sha256: open_console.as_deref().and_then(sha256),
            open_console_found: open_console.is_some(),
        },
        app: options
            .exe
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        fixture: options.fixture.id.to_string(),
        status,
        detail,
        reached_ready: ready_ms.is_some(),
        ready_ms,
        exited_early,
        payload_as_expected,
        lines_found,
        in_order,
        leak_seen,
    };
    let code = match report.status {
        Status::Pass => 0,
        Status::Fail => 1,
        Status::Blocked => 2,
    };
    std::fs::write(&options.out, serde_json::to_vec_pretty(&report)?)?;
    Ok(code)
}
