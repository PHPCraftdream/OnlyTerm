use crate::termwindow::render::bidi_disabled_by_foreground_process;
use crate::termwindow::visual_order::{copied_in_reading_order, is_rtl};
use crate::termwindow::TermWindowNotif;
use crate::TermWindow;
use onlyterm_config::keyassignment::{ClipboardCopyDestination, ClipboardPasteSource};
use onlyterm_mux::pane::{Pane, PaneId};
use onlyterm_mux::Mux;
use onlyterm_term::StableRowIndex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use window::{Clipboard, WindowOps};

/// The buffers that a copy goes to. Where there is no separate primary
/// selection (Windows has the one clipboard), asking for both is one write: a
/// second write of the same text only opens and fills the clipboard again.
fn clipboards_for(
    destination: ClipboardCopyDestination,
    has_primary_selection: bool,
) -> &'static [Clipboard] {
    match destination {
        ClipboardCopyDestination::Clipboard => &[Clipboard::Clipboard],
        ClipboardCopyDestination::PrimarySelection => &[Clipboard::PrimarySelection],
        ClipboardCopyDestination::ClipboardAndPrimarySelection if has_primary_selection => {
            &[Clipboard::Clipboard, Clipboard::PrimarySelection]
        }
        ClipboardCopyDestination::ClipboardAndPrimarySelection => &[Clipboard::Clipboard],
    }
}

/// How long after the last input a clipboard change may still be the answer to
/// it: Claude Code starts PowerShell to fill the clipboard, which can be slow.
const PROGRAM_COPY_TIMEOUT: Duration = Duration::from_secs(10);

impl TermWindow {
    pub(super) fn note_pane_input(&mut self, pane_id: PaneId) {
        self.last_pane_input = Some((pane_id, Instant::now()));
    }

    /// In its full-screen mode Claude Code has a selection of its own and fills
    /// the clipboard itself, with right-to-left text the way it looks on
    /// screen. Puts such text back into reading order.
    pub(super) fn clipboard_changed(&mut self, window: &::window::Window) {
        let Some((pane_id, when)) = self.last_pane_input else {
            return;
        };
        if when.elapsed() > PROGRAM_COPY_TIMEOUT {
            return;
        }
        let Some(pane) = Mux::get().get_pane(pane_id) else {
            return;
        };
        if !bidi_disabled_by_foreground_process(Some(&pane), &self.config) {
            return;
        }
        let window = window.clone();
        let future = window.get_clipboard(Clipboard::Clipboard);
        onlyterm_promise::spawn::spawn(async move {
            let Ok(text) = future.await else {
                return;
            };
            if !text.chars().any(is_rtl) {
                return;
            }
            window.notify(TermWindowNotif::Apply(Box::new(move |myself| {
                let dims = pane.get_dimensions();
                let top = myself.get_viewport(pane_id).unwrap_or(dims.physical_top);
                let (_, rows) = pane.get_lines(top..top + dims.viewport_rows as StableRowIndex);
                let fixed = copied_in_reading_order(&text, &rows);
                log::info!(
                    "right-to-left text copied by the program in pane {pane_id}: {}",
                    if fixed.is_some() {
                        "put into reading order"
                    } else {
                        "not on screen in visual order, left alone"
                    }
                );
                if let Some(text) = fixed {
                    myself.copy_to_clipboard(ClipboardCopyDestination::Clipboard, text);
                }
            })));
        })
        .detach();
    }

    pub fn copy_to_clipboard(&self, clipboard: ClipboardCopyDestination, text: String) {
        let window = self.window.as_ref().unwrap();
        let targets = clipboards_for(clipboard, !cfg!(windows));
        if let Some((last, rest)) = targets.split_last() {
            for target in rest {
                window.set_clipboard(*target, text.clone());
            }
            window.set_clipboard(*last, text);
        }
    }

    pub(crate) fn copy_terminal_text_to_clipboard(
        &self,
        clipboard: ClipboardCopyDestination,
        text: String,
    ) {
        self.copy_to_clipboard(clipboard, trim_terminal_copy(text));
    }

    pub fn paste_from_clipboard(&mut self, pane: &Arc<dyn Pane>, clipboard: ClipboardPasteSource) {
        let pane_id = pane.pane_id();
        log::trace!(
            "paste_from_clipboard in pane {} {:?}",
            pane.pane_id(),
            clipboard
        );
        let window = self.window.as_ref().unwrap().clone();
        let clipboard = match clipboard {
            ClipboardPasteSource::Clipboard => Clipboard::Clipboard,
            ClipboardPasteSource::PrimarySelection => Clipboard::PrimarySelection,
        };
        let future = window.get_clipboard(clipboard);
        onlyterm_promise::spawn::spawn(async move {
            if let Ok(clip) = future.await {
                window.notify(TermWindowNotif::Apply(Box::new(move |myself| {
                    if let Some(pane) = myself
                        .pane_state(pane_id)
                        .overlay
                        .as_ref()
                        .map(|overlay| overlay.pane.clone())
                        .or_else(|| {
                            let mux = Mux::get();
                            mux.get_pane(pane_id)
                        })
                    {
                        pane.send_paste(&clip).ok();
                    }
                })));
            }
        })
        .detach();
        self.maybe_scroll_to_bottom_for_input(pane);
    }
}

fn trim_terminal_copy(mut text: String) -> String {
    let start = text.len() - text.trim_start().len();
    let len = text[start..].trim_end().len();
    text.truncate(start + len);
    if start != 0 {
        drop(text.drain(..start));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::trim_terminal_copy;

    #[test]
    fn copied_text_trims_unicode_edges_without_changing_inner_whitespace() {
        assert_eq!(
            trim_terminal_copy("\u{a0}\t Привет🙂 \n\n  indented\ttext\r\n\u{2003}".into()),
            "Привет🙂 \n\n  indented\ttext"
        );
    }

    #[test]
    fn copying_only_whitespace_produces_empty_text() {
        assert_eq!(trim_terminal_copy("\t \r\n\u{2003}\u{a0}".into()), "");
        assert_eq!(trim_terminal_copy(String::new()), "");
    }

    #[test]
    fn already_trimmed_text_preserves_internal_spacing() {
        assert_eq!(trim_terminal_copy("a  b\n\tc".into()), "a  b\n\tc");
    }
}

#[cfg(test)]
mod clipboards_for_tests {
    use super::*;

    #[test]
    fn one_buffer_asked_for_is_one_buffer() {
        for primary in [false, true] {
            assert_eq!(
                clipboards_for(ClipboardCopyDestination::Clipboard, primary),
                &[Clipboard::Clipboard]
            );
            assert_eq!(
                clipboards_for(ClipboardCopyDestination::PrimarySelection, primary),
                &[Clipboard::PrimarySelection]
            );
        }
    }

    #[test]
    fn both_buffers_are_two_writes_where_they_differ() {
        assert_eq!(
            clipboards_for(ClipboardCopyDestination::ClipboardAndPrimarySelection, true),
            &[Clipboard::Clipboard, Clipboard::PrimarySelection]
        );
    }

    #[test]
    fn both_buffers_are_one_write_where_they_are_the_same() {
        assert_eq!(
            clipboards_for(
                ClipboardCopyDestination::ClipboardAndPrimarySelection,
                false
            ),
            &[Clipboard::Clipboard]
        );
    }
}
