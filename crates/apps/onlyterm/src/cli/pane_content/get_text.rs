use clap::Parser;
use onlyterm_client::client::Client;
use onlyterm_mux::pane::PaneId;
use onlyterm_term::{ScrollbackOrVisibleRowIndex, StableRowIndex};
use onlyterm_termwiz_funcs::lines_to_escapes;
use std::io::{ErrorKind, Write};

#[derive(Debug, Parser, Clone)]
pub struct GetText {
    /// Specify the target pane.
    /// The default is to use the current pane based on the
    /// environment variable ONLYTERM_PANE.
    #[arg(long)]
    pane_id: Option<PaneId>,

    /// The starting line number.
    /// 0 is the first line of terminal screen.
    /// Negative numbers proceed backwards into the scrollback.
    /// The default value is unspecified is 0, the first line of
    /// the terminal screen.
    #[arg(long, allow_hyphen_values = true)]
    start_line: Option<ScrollbackOrVisibleRowIndex>,

    /// The ending line number.
    /// 0 is the first line of terminal screen.
    /// Negative numbers proceed backwards into the scrollback.
    /// The default value if unspecified is the bottom of the
    /// the terminal screen.
    #[arg(long, allow_hyphen_values = true)]
    end_line: Option<ScrollbackOrVisibleRowIndex>,

    /// Include escape sequences that color and style the text.
    /// If omitted, unattributed text will be returned.
    #[arg(long)]
    escapes: bool,
}

impl GetText {
    pub async fn run(self, client: Client) -> anyhow::Result<()> {
        let pane_id = client.resolve_pane_id(self.pane_id).await?;

        let info = client
            .get_dimensions(onlyterm_codec::GetPaneRenderableDimensions { pane_id })
            .await?;

        let start_line = match self.start_line {
            None => info.dimensions.physical_top,
            Some(n) if n >= 0 => info.dimensions.physical_top + n as StableRowIndex,
            Some(n) => {
                let line = info.dimensions.physical_top as isize + n as isize;
                if line < info.dimensions.scrollback_top as isize {
                    info.dimensions.scrollback_top
                } else {
                    line as StableRowIndex
                }
            }
        };

        let end_line = match self.end_line {
            None => info.dimensions.physical_top + info.dimensions.viewport_rows as StableRowIndex,
            Some(n) if n >= 0 => info.dimensions.physical_top + n as StableRowIndex,
            Some(n) => {
                let line = info.dimensions.physical_top as isize + n as isize;
                if line < info.dimensions.scrollback_top as isize {
                    info.dimensions.scrollback_top
                } else {
                    line as StableRowIndex
                }
            }
        };

        let lines = client
            .get_lines(onlyterm_codec::GetLines {
                pane_id,
                // `GetLines::lines` is a `Vec<Range>` because the protocol supports
                // requesting multiple discontiguous ranges in one call; here we only
                // need a single range, so clippy's "collect into one range" suggestion
                // would change the wire format, not just the local code style.
                #[allow(clippy::single_range_in_vec_init)]
                lines: vec![start_line..end_line + 1],
            })
            .await?;

        let lines = lines
            .lines
            .extract_data()
            .0
            .into_iter()
            .map(|(_idx, line)| line)
            .collect();

        let mut out = std::io::stdout().lock();
        let written = if self.escapes {
            writeln!(out, "{}", lines_to_escapes(lines)?)
        } else {
            write_lines(&mut out, lines.iter().map(|line| line.as_str()))
        };
        closed_is_fine(written)
    }
}

fn write_lines<'a>(
    out: &mut impl Write,
    lines: impl Iterator<Item = std::borrow::Cow<'a, str>>,
) -> std::io::Result<()> {
    for line in lines {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

/// An output that has been closed (`| head -1`) is a normal end, not a panic.
fn closed_is_fine(result: std::io::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(err) if err.kind() == ErrorKind::BrokenPipe => Ok(()),
        other => Ok(other?),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    struct Failing(ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(self.0.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(self.0.into())
        }
    }

    fn lines() -> impl Iterator<Item = std::borrow::Cow<'static, str>> {
        ["one", "two"].into_iter().map(std::borrow::Cow::Borrowed)
    }

    #[test]
    fn lines_are_written_one_per_line() {
        let mut out = vec![];
        write_lines(&mut out, lines()).unwrap();
        assert_eq!(out, b"one\ntwo\n");
    }

    #[test]
    fn a_closed_output_is_a_normal_end() {
        let written = write_lines(&mut Failing(ErrorKind::BrokenPipe), lines());
        assert!(closed_is_fine(written).is_ok());
    }

    #[test]
    fn other_output_errors_are_reported() {
        let written = write_lines(&mut Failing(ErrorKind::PermissionDenied), lines());
        assert!(closed_is_fine(written).is_err());
    }
}
