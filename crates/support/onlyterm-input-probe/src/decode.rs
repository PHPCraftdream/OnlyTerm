//! A pure model of what Codex 0.178.0 does with Windows console input records
//! that carry a bracketed paste, so that the stand can name the layer where
//! text is lost without running Codex itself.
//!
//! Sources, pinned: crossterm fork `openai-oss-forks/crossterm` at
//! `dba8a0c326f197ff20ad2653cbecd736eb8374d0`
//! (`src/event/sys/windows/{vt_input,win32_report}.rs`), and Codex tag
//! `rust-v0.178.0` (`tui/src/bottom_pane/chat_composer/paste_input.rs`,
//! `utils/cli/src/terminal_text.rs`). This is a port of the paste path only:
//! it is not Codex, and a pass here is not a pass of the real application.

const ESC: u16 = 0x1b;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const VK_MENU: u16 = 0x12;
/// RIGHT_ALT | LEFT_ALT | RIGHT_CTRL | LEFT_CTRL | SHIFT
pub const MODIFIER_FLAGS: u32 = 0x1f;

/// One `KEY_EVENT_RECORD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRecord {
    pub key_down: bool,
    pub repeat: u16,
    pub vk: u16,
    pub scan: u16,
    pub unit: u16,
    pub state: u32,
}

/// Decoder of the "framed paste" input (VT input + Win32 input mode).
#[derive(Default)]
pub struct FramedDecoder {
    buffer: Vec<u8>,
    report: Vec<u8>,
    high: Option<u16>,
    literal_paste: bool,
    /// Texts of completed pastes, before the composer's own clean-up.
    pub pastes: Vec<String>,
    /// Records that took the keyboard path (never text).
    pub keyboard_records: usize,
    /// Plain character records (virtual key 0, key down, no modifiers).
    pub wire_units: usize,
    /// A literal `ESC[200~` was seen: the text inside is not decoded as keys.
    pub literal_frame_seen: bool,
}

impl FramedDecoder {
    pub fn push(&mut self, key: KeyRecord) {
        if key.key_down && key.vk == 0 && key.state & MODIFIER_FLAGS == 0 {
            self.wire_units += key.repeat as usize;
            for _ in 0..key.repeat {
                self.wire_unit(key.unit);
            }
        } else {
            self.record(key);
        }
    }

    fn in_paste(&self) -> bool {
        self.buffer.starts_with(PASTE_START)
    }

    fn wire_unit(&mut self, unit: u16) {
        if self.literal_paste {
            if unit == u16::from(b'_') && finish_whitespace_pair(&mut self.buffer) {
                return;
            }
            self.push_utf16(unit);
            return;
        }
        if !self.report.is_empty() {
            if unit == u16::from(b'_') {
                if let Some(key) = decode_report(&self.report) {
                    self.report.clear();
                    self.record(key);
                    return;
                }
            }
            let next = u8::try_from(unit).ok().filter(|b| {
                if self.report.len() == 1 {
                    *b == b'['
                } else {
                    self.report.len() < 38 && (b.is_ascii_digit() || *b == b';')
                }
            });
            if let Some(byte) = next {
                self.report.push(byte);
                return;
            }
            self.flush_report_prefix();
        }
        if unit == ESC {
            self.report.push(0x1b);
        } else {
            self.push_utf16(unit);
            self.literal_paste = self.buffer == PASTE_START;
            self.literal_frame_seen |= self.literal_paste;
        }
    }

    fn flush_report_prefix(&mut self) {
        let prefix = std::mem::take(&mut self.report);
        for byte in prefix {
            self.push_utf16(u16::from(byte));
        }
    }

    fn record(&mut self, key: KeyRecord) {
        if self.in_paste()
            || !self.buffer.is_empty()
            || (key.vk == 0 && key.state & MODIFIER_FLAGS == 0)
        {
            let alt_code = !key.key_down && key.vk == VK_MENU;
            if (key.key_down || alt_code) && key.unit != 0 {
                for _ in 0..key.repeat {
                    self.push_utf16(key.unit);
                }
            }
            return;
        }
        self.keyboard_records += 1;
    }

    fn push_utf16(&mut self, unit: u16) {
        if let Some(high) = self.high.take() {
            if (0xdc00..=0xdfff).contains(&unit) {
                if let Some(Ok(ch)) = char::decode_utf16([high, unit]).next() {
                    self.push_char(ch);
                    return;
                }
            }
            self.push_char(char::REPLACEMENT_CHARACTER);
        }
        if (0xd800..=0xdbff).contains(&unit) {
            self.high = Some(unit);
        } else {
            self.push_char(char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
    }

    fn push_char(&mut self, ch: char) {
        let mut bytes = [0; 4];
        self.buffer
            .extend_from_slice(ch.encode_utf8(&mut bytes).as_bytes());
        if self.in_paste() {
            if self.buffer.len() >= PASTE_START.len() + PASTE_END.len()
                && self.buffer.ends_with(PASTE_END)
            {
                let inner = &self.buffer[PASTE_START.len()..self.buffer.len() - PASTE_END.len()];
                self.pastes
                    .push(String::from_utf8_lossy(inner).into_owned());
            } else {
                return;
            }
        } else if self.buffer.starts_with(b"\x1b[") {
            if !(self.buffer.len() > 2 && ('@'..='~').contains(&ch)) {
                return;
            }
        } else if self.buffer.starts_with(b"\x1b]") {
            if !(ch == '\x07' || self.buffer.ends_with(b"\x1b\\")) {
                return;
            }
        } else if self.buffer == b"\x1b" {
            return;
        }
        self.buffer.clear();
        self.literal_paste = false;
    }

    /// Whether a sequence is still being assembled.
    #[cfg(test)]
    pub fn is_buffering(&self) -> bool {
        !self.buffer.is_empty() || !self.report.is_empty()
    }
}

/// `CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`, as the fork's `win32_report::decode`.
fn decode_report(prefix: &[u8]) -> Option<KeyRecord> {
    let params = prefix.strip_prefix(b"\x1b[")?;
    if params.len() > 36 {
        return None;
    }
    let mut fields = std::str::from_utf8(params).ok()?.split(';');
    let vk = fields.next()?.parse().ok()?;
    let scan = fields.next()?.parse().ok()?;
    let unit = fields.next()?.parse().ok()?;
    let key_down = match fields.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let state = fields.next()?.parse().ok()?;
    let repeat = fields.next()?.parse().ok()?;
    if fields.next().is_some() {
        return None;
    }
    Some(KeyRecord {
        key_down,
        repeat,
        vk,
        scan,
        unit,
        state,
    })
}

/// The fork's `finish_whitespace_pair`: a matching down/up report of Tab, LF or
/// CR inside a literal paste collapses to the character.
fn finish_whitespace_pair(buffer: &mut Vec<u8>) -> bool {
    let tail = buffer.len().saturating_sub(78);
    let Some(pos) = buffer[tail..].iter().rposition(|&b| b == 0x1b) else {
        return false;
    };
    let release_at = tail + pos;
    let Some(mut up) = decode_report(&buffer[release_at..]) else {
        return false;
    };
    if up.key_down || up.repeat != 1 || !matches!(up.unit, 9 | 10 | 13) {
        return false;
    }
    let Some(first) = buffer[tail..release_at].strip_suffix(b"_") else {
        return false;
    };
    let Some(down_at) = first.iter().rposition(|&b| b == 0x1b) else {
        return false;
    };
    up.key_down = true;
    if decode_report(&first[down_at..]).as_ref() == Some(&up) {
        buffer.truncate(tail + down_at);
        buffer.push(up.unit as u8);
        return true;
    }
    false
}

/// What the Codex composer keeps of a paste: line endings to LF, then
/// `sanitize_terminal_text` (CSI sequences and controls other than LF/Tab go).
pub fn codex_draft(paste: &str) -> String {
    let text = paste.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    loop {
        let Some(at) = rest.find(|c: char| c.is_control() && !matches!(c, '\n' | '\t')) else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..at]);
        let control = &rest[at..];
        let tail = if let Some(sequence) = control
            .strip_prefix("\x1b[")
            .or_else(|| control.strip_prefix('\u{9b}'))
        {
            sequence
                .split_once(|c: char| ('@'..='~').contains(&c))
                .map(|(_, tail)| tail)
        } else {
            control.split_once(char::is_control).map(|(_, tail)| tail)
        };
        match tail {
            Some(tail) => rest = tail,
            None => return out,
        }
    }
}

/// Text of the records of an application that reads the console natively
/// (no VT input): characters of key-down records, Enter and Ctrl+Enter as
/// line ends. Used as the control for the former input mode.
#[derive(Default)]
pub struct NativeDecoder {
    text: Vec<u16>,
    pub records: usize,
}

impl NativeDecoder {
    pub fn push(&mut self, key: KeyRecord) {
        self.records += 1;
        if key.key_down && key.unit != 0 {
            for _ in 0..key.repeat {
                self.text.push(key.unit);
            }
        }
    }

    pub fn draft(&self) -> String {
        let text = String::from_utf16_lossy(&self.text);
        text.replace("\r\n", "\n").replace('\r', "\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(text: &str) -> Vec<KeyRecord> {
        text.encode_utf16()
            .map(|unit| KeyRecord {
                key_down: true,
                repeat: 1,
                vk: 0,
                scan: 0,
                unit,
                state: 0,
            })
            .collect()
    }

    fn feed(decoder: &mut FramedDecoder, records: Vec<KeyRecord>) {
        for record in records {
            decoder.push(record);
        }
    }

    const LF_PAIR: &str = "[17;29;0;1;8;1_[13;28;10;1;8;1_[13;28;10;0;8;1_[17;29;0;0;0;1_";
    const CR_PAIR: &str = "[13;28;13;1;0;1_[13;28;13;0;0;1_";

    /// The records that the comparison host (1.22.250204002) delivered for
    /// `ab<LF>c` inside a bracketed paste, observed on the stand: every
    /// character is a serialized key report, not a character. A bare LF is a
    /// Ctrl+Enter pair.
    fn old_host_stream() -> String {
        let mut text = String::from("[200~");
        for unit in ["97", "98"] {
            text.push_str(&format!("[0;0;{unit};1;0;1_[0;0;{unit};0;0;1_"));
        }
        text.push_str(LF_PAIR);
        text.push_str("[0;0;99;1;0;1_[0;0;99;0;0;1_");
        text.push_str("[201~");
        text
    }

    /// The same paste on 1.25.261109001: characters stay characters, only
    /// line ends and tabs are reports.
    fn new_host_stream() -> String {
        format!("[200~ab{LF_PAIR}c[201~")
    }

    #[test]
    fn serialized_characters_do_not_survive_the_composer() {
        let mut decoder = FramedDecoder::default();
        feed(&mut decoder, wire(&old_host_stream()));
        assert_eq!(decoder.pastes.len(), 1);
        assert!(decoder.literal_frame_seen);
        // Only the line end comes back; the letters are gone.
        assert_eq!(
            codex_draft(&decoder.pastes[0]),
            "
"
        );
    }

    #[test]
    fn characters_and_line_ends_survive() {
        let mut decoder = FramedDecoder::default();
        feed(&mut decoder, wire(&new_host_stream()));
        assert_eq!(decoder.pastes.len(), 1);
        assert_eq!(
            codex_draft(&decoder.pastes[0]),
            "ab
c"
        );
    }

    /// CR then LF arrive with the Ctrl reports of the LF between them, so the
    /// composer does not see a CRLF pair. OnlyTerm normalizes clipboard text to
    /// LF before it is pasted, so this does not occur on its path.
    #[test]
    fn a_crlf_split_by_modifier_reports_is_two_line_ends() {
        let mut decoder = FramedDecoder::default();
        feed(
            &mut decoder,
            wire(&format!("[200~a{CR_PAIR}{LF_PAIR}b[201~")),
        );
        assert_eq!(
            codex_draft(&decoder.pastes[0]),
            "a

b"
        );
    }

    #[test]
    fn a_paste_without_line_ends_loses_everything_on_the_old_host() {
        let mut text = String::from("\x1b[200~");
        for unit in ["97", "98", "99"] {
            text.push_str(&format!("\x1b[0;0;{unit};1;0;1_\x1b[0;0;{unit};0;0;1_"));
        }
        text.push_str("\x1b[201~");
        let mut decoder = FramedDecoder::default();
        feed(&mut decoder, wire(&text));
        assert_eq!(codex_draft(&decoder.pastes[0]), "");
    }

    #[test]
    fn surrogate_pairs_are_joined() {
        let mut decoder = FramedDecoder::default();
        feed(&mut decoder, wire("\x1b[200~界 🦀\x1b[201~"));
        assert_eq!(decoder.pastes, ["界 🦀"]);
    }

    #[test]
    fn a_tab_report_pair_is_a_tab() {
        let mut decoder = FramedDecoder::default();
        feed(
            &mut decoder,
            wire("\x1b[200~a\x1b[9;15;9;1;0;1_\x1b[9;15;9;0;0;1_b\x1b[201~"),
        );
        assert_eq!(codex_draft(&decoder.pastes[0]), "a\tb");
    }

    #[test]
    fn composer_cleanup_keeps_text_and_drops_sequences() {
        assert_eq!(codex_draft("a\r\nb\rc"), "a\nb\nc");
        assert_eq!(codex_draft("x\x1b[31my\x1b[0m"), "xy");
        assert_eq!(codex_draft("\x1b[0;0;97;1;0;1_\n"), "\n");
        assert_eq!(codex_draft("p\x07q"), "pq");
    }

    #[test]
    fn unrelated_replies_do_not_start_a_paste() {
        let mut decoder = FramedDecoder::default();
        feed(&mut decoder, wire("\x1b[?62;4c\x1b[?2004;1$y"));
        assert!(decoder.pastes.is_empty());
        assert!(!decoder.is_buffering());
    }

    #[test]
    fn native_decoder_reads_characters_and_line_ends() {
        let mut decoder = NativeDecoder::default();
        for (vk, unit) in [(0, 'a'), (0x0d, '\r'), (0x0d, '\n'), (0, 'c')] {
            decoder.push(KeyRecord {
                key_down: true,
                repeat: 1,
                vk,
                scan: 0,
                unit: unit as u16,
                state: 0,
            });
        }
        assert_eq!(decoder.draft(), "a\nc");
    }
}
