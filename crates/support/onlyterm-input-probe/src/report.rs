//! What the stand reports. Texts are never written here, only sizes and the
//! first place where two texts differ.

use serde::{Deserialize, Serialize};

pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// 2004 on, then 9001 + VT input after the DECRQM checks, as Codex 0.178 does.
    CodexFramed,
    /// 2004 on, console left in record mode: the former input path.
    Native,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::CodexFramed => "codex-framed",
            Mode::Native => "native",
        }
    }

    pub fn parse(text: &str) -> Option<Mode> {
        match text {
            "codex-framed" => Some(Mode::CodexFramed),
            "native" => Some(Mode::Native),
            _ => None,
        }
    }
}

/// Written by the receiver, read by the driver.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Negotiation {
    pub reply_2004: Option<u8>,
    pub reply_9001: Option<u8>,
    /// Milliseconds from the queries to the last needed reply.
    pub reply_ms: Option<u128>,
    /// Both modes were answered as Codex requires and the console was switched.
    pub framed: bool,
    pub console_mode_before: u32,
    pub console_mode_after: u32,
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Received {
    /// The text the receiver's editor model holds (synthetic fixtures only).
    pub draft: Option<String>,
    pub records: usize,
    pub wire_units: usize,
    pub keyboard_records: usize,
    pub literal_frame_seen: bool,
    pub pastes: usize,
    pub timed_out: bool,
    /// The first records, compact, for the dump switch.
    pub head: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct TextSummary {
    pub chars: usize,
    pub line_feeds: usize,
    pub equal: bool,
    /// Char index of the first difference.
    pub first_difference: Option<usize>,
    pub escape_chars: usize,
}

pub fn summarize(actual: &str, expected: &str) -> TextSummary {
    let first_difference = if actual == expected {
        None
    } else {
        Some(
            actual
                .chars()
                .zip(expected.chars())
                .position(|(a, e)| a != e)
                .unwrap_or_else(|| actual.chars().count().min(expected.chars().count())),
        )
    };
    TextSummary {
        chars: actual.chars().count(),
        line_feeds: actual.matches('\n').count(),
        equal: actual == expected,
        first_difference,
        escape_chars: actual.matches('\x1b').count(),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    /// The case did not reach the mode it needs; it proves nothing.
    Blocked,
}

#[derive(Debug, Serialize)]
pub struct Host {
    /// `conpty.dll` was loaded from the folder of the driver (not the system one).
    pub conpty_loaded_beside_driver: bool,
    pub conpty_sha256: Option<String>,
    pub open_console_sha256: Option<String>,
    pub open_console_found: bool,
}

#[derive(Debug, Serialize)]
pub struct CaseReport {
    pub case: String,
    pub mode: Mode,
    pub fixture: String,
    pub status: Status,
    /// `none`, `negotiation`, `model_encoding`, `receiver`, `draft`.
    pub first_divergence: &'static str,
    pub detail: String,
    pub model_keyboard_encoding: String,
    pub payload_bytes: usize,
    /// The bytes handed to the pty are exactly `ESC[200~` + text + `ESC[201~`.
    pub payload_as_expected: bool,
    pub negotiation: Option<Negotiation>,
    pub received: Option<ReceivedSummary>,
    pub draft: Option<TextSummary>,
    pub elapsed_ms: u128,
}

#[derive(Debug, Serialize)]
pub struct ReceivedSummary {
    pub records: usize,
    pub wire_units: usize,
    pub keyboard_records: usize,
    pub literal_frame_seen: bool,
    pub pastes: usize,
    pub timed_out: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub api_version: u32,
    pub driver_sha256: Option<String>,
    pub os: String,
    pub host: Host,
    pub cases: Vec<CaseReport>,
    pub passed: usize,
    pub failed: usize,
    pub blocked: usize,
}
