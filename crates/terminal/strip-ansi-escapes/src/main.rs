use clap::Parser;
use std::io::{ErrorKind, Read, Result, Write};
use termwiz::escape::parser::Parser as TWParser;
use termwiz::escape::{Action, ControlCode};

#[derive(Debug, Parser)]
/// This is a little utility that strips escape sequences from
/// stdin and prints the result on stdout.
/// It preserves only printable characters and CR, LF and HT.
///
/// This utility is part of OnlyTerm.
///
/// https://github.com/wezterm/wezterm
struct Opt {}

fn main() -> Result<()> {
    let _ = Opt::parse();
    run(std::io::stdin().lock(), std::io::stdout().lock())
}

/// Copies `input` to `output` with the escape sequences removed. An output that
/// has been closed (the reader of the pipe went away, as with `| head -1`) is a
/// normal end, not an error and not a panic.
fn run(mut input: impl Read, mut output: impl Write) -> Result<()> {
    let mut buf = [0u8; 4096];
    let mut parser = TWParser::new();

    loop {
        let len = input.read(&mut buf)?;
        if len == 0 {
            return closed_is_fine(output.flush());
        }
        if let Err(err) = output.write_all(strip(&mut parser, &buf[0..len]).as_bytes()) {
            return closed_is_fine(Err(err));
        }
    }
}

fn closed_is_fine(result: Result<()>) -> Result<()> {
    match result {
        Err(err) if err.kind() == ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

/// Returns the printable text and CR/LF/HT found in `bytes`, with every
/// escape sequence removed. The parser reports runs of printable text as
/// `PrintString` (single characters as `Print`), so both must be kept.
fn strip(parser: &mut TWParser, bytes: &[u8]) -> String {
    let mut out = String::new();
    parser.parse(bytes, |action| match action {
        Action::Print(c) => out.push(c),
        Action::PrintString(s) => out.push_str(&s),
        Action::Control(c) => match c {
            ControlCode::HorizontalTab | ControlCode::LineFeed | ControlCode::CarriageReturn => {
                out.push(c as u8 as char)
            }
            _ => {}
        },
        _ => {}
    });
    out
}

#[cfg(test)]
mod test {
    use super::*;

    /// A writer whose reader has gone away.
    struct Failing(ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> Result<usize> {
            Err(self.0.into())
        }
        fn flush(&mut self) -> Result<()> {
            Err(self.0.into())
        }
    }

    #[test]
    fn a_closed_output_ends_quietly() {
        let input = &b"\x1b[31mhello\x1b[0m world"[..];
        assert!(run(input, Failing(ErrorKind::BrokenPipe)).is_ok());
    }

    #[test]
    fn other_output_errors_are_returned() {
        let input = &b"hello"[..];
        let err = run(input, Failing(ErrorKind::PermissionDenied)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn run_writes_the_stripped_text() {
        let mut out = vec![];
        run(&b"\x1b[1mbold\x1b[0m text\n"[..], &mut out).unwrap();
        assert_eq!(out, b"bold text\n");
    }

    #[test]
    fn keeps_text_runs_and_strips_escapes() {
        let mut parser = TWParser::new();
        let out = strip(&mut parser, b"\x1b[31mhello\x1b[0m world\r\n\x07x\ty");
        assert_eq!(out, "hello world\r\nx\ty");
    }

    #[test]
    fn keeps_single_characters_and_text_split_across_reads() {
        let mut parser = TWParser::new();
        let mut out = String::new();
        for chunk in [&b"a"[..], b"bc\x1b[1", b"mdef", b"g"] {
            out.push_str(&strip(&mut parser, chunk));
        }
        assert_eq!(out, "abcdefg");
    }

    #[test]
    fn keeps_unicode_text_when_escapes_and_utf8_are_split_across_reads() {
        let bytes = "λsame same\x1b[31m界repeat repeat\x1b[0m🧪\x1b]2;title-Ж\x07lastδ".as_bytes();

        for chunk_size in [1, 3, bytes.len()] {
            let mut parser = TWParser::new();
            let mut out = String::new();
            for chunk in bytes.chunks(chunk_size) {
                out.push_str(&strip(&mut parser, chunk));
            }
            assert_eq!(
                out, "λsame same界repeat repeat🧪lastδ",
                "chunk size {}",
                chunk_size
            );
        }
    }
}
