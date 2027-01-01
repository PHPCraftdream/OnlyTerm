use crate::overlay::CopyOverlay;
use crate::selection::{Selection, SelectionCoordinate, SelectionMode, SelectionRange, SelectionX};
use crate::termwindow::render::bidi_disabled_by_foreground_process;
use crate::termwindow::visual_order::{continues_on_next_row, is_rtl, reading_order};
use ::window::WindowOps;
use onlyterm_mux::pane::{LogicalLine, Pane, PaneId};
use onlyterm_term::StableRowIndex;
use std::cell::RefMut;
use std::sync::Arc;

/// `visual_order` says that right-to-left text is stored the way it looks and
/// has to be put back into reading order.
fn selected_text(
    lines: &[LogicalLine],
    sel: &SelectionRange,
    rectangular: bool,
    visual_order: bool,
) -> String {
    let mut s = String::new();
    let mut last_was_wrapped = false;
    let rows = sel.rows();

    for line in lines {
        if !s.is_empty() && !last_was_wrapped {
            s.push('\n');
        }
        let reordered = if visual_order {
            selected_in_reading_order(line, sel, rectangular)
        } else {
            None
        };
        let last_idx = line.physical_lines.len().saturating_sub(1);
        for (idx, phys) in line.physical_lines.iter().enumerate() {
            let this_row = line.first_row + idx as StableRowIndex;
            if rows.contains(&this_row) {
                let last_phys_idx = phys.len().saturating_sub(1);
                let cols = sel.cols_for_row(this_row, rectangular);
                let last_col_idx = cols.end.saturating_sub(1).min(last_phys_idx);
                if reordered.is_none() {
                    let col_span = phys.columns_as_str(cols);
                    // Only trim trailing whitespace if we are the last line
                    // in a wrapped sequence
                    if idx == last_idx {
                        s.push_str(col_span.trim_end());
                    } else {
                        s.push_str(&col_span);
                    }
                }

                last_was_wrapped = last_col_idx == last_phys_idx
                    && phys
                        .get_cell(last_col_idx)
                        .map(|c| c.attrs().wrapped())
                        .unwrap_or(false);
            }
        }
        if let Some(text) = reordered {
            s.push_str(text.trim_end());
        }
    }

    s
}

/// Splits lines that only look joined, see `continues_on_next_row`.
fn split_at_row_ends(lines: Vec<LogicalLine>, cols: usize) -> Vec<LogicalLine> {
    let mut split: Vec<LogicalLine> = vec![];
    for line in lines {
        let mut joined = false;
        for (idx, mut phys) in line.physical_lines.into_iter().enumerate() {
            let seqno = phys.current_seqno();
            let continues = continues_on_next_row(&phys, cols);
            if !continues {
                phys.set_last_cell_was_wrapped(false, seqno);
            }
            match split.last_mut() {
                Some(prior) if joined => {
                    prior.logical.append_line(phys.clone(), seqno);
                    prior.physical_lines.push(phys);
                }
                _ => split.push(LogicalLine {
                    logical: phys.clone(),
                    physical_lines: vec![phys],
                    first_row: line.first_row + idx as StableRowIndex,
                }),
            }
            joined = continues;
        }
    }
    split
}

/// The selected part of `line` in reading order, or `None` if the line has no
/// right-to-left text. The order depends on the whole line, so cells outside
/// the selection take part in working it out.
fn selected_in_reading_order(
    line: &LogicalLine,
    sel: &SelectionRange,
    rectangular: bool,
) -> Option<String> {
    let rows = sel.rows();
    let mut first_chars = vec![];
    let mut cells = vec![];
    for (idx, phys) in line.physical_lines.iter().enumerate() {
        let row = line.first_row + idx as StableRowIndex;
        let cols = if rows.contains(&row) {
            sel.cols_for_row(row, rectangular)
        } else {
            0..0
        };
        for cell in phys.visible_cells() {
            first_chars.push(cell.str().chars().next().unwrap_or(' '));
            cells.push(if cols.contains(&cell.cell_index()) {
                cell.str().to_string()
            } else {
                String::new()
            });
        }
    }
    if !first_chars.iter().any(|&c| is_rtl(c)) {
        return None;
    }
    Some(
        reading_order(&first_chars)
            .into_iter()
            .map(|i| cells[i].as_str())
            .collect(),
    )
}

impl super::TermWindow {
    pub fn selection(&self, pane_id: PaneId) -> RefMut<'_, Selection> {
        RefMut::map(self.pane_state(pane_id), |state| &mut state.selection)
    }

    /// Returns the selection text in reading order, for use outside the pane.
    pub fn selection_text(&self, pane: &Arc<dyn Pane>) -> String {
        // Such a program has already laid right-to-left text out for display.
        let visual_order = bidi_disabled_by_foreground_process(Some(pane), &self.config);
        self.selection_text_impl(pane, visual_order)
    }

    /// Returns the selection text in the order of the cells on screen.
    pub fn displayed_selection_text(&self, pane: &Arc<dyn Pane>) -> String {
        self.selection_text_impl(pane, false)
    }

    fn selection_text_impl(&self, pane: &Arc<dyn Pane>, visual_order: bool) -> String {
        // If a CopyOverlay is active for this pane, read the selection from its
        // authoritative state rather than the TermWindow mirror. The mirror is
        // updated asynchronously via deferred window.notify, so CopyTo inside a
        // Multiple action that first modifies the selection (e.g. SetSelectionMode
        // + MoveToEndOfLineContent) would otherwise read stale state. See #3302.
        if let Some(text) = self.overlay_selection_text(pane, visual_order) {
            return text;
        }

        let selection = self.selection(pane.pane_id());
        let rectangular = selection.rectangular;
        match selection.range.as_ref().map(|r| r.normalize()) {
            Some(sel) => Self::extract_selection_text(pane, &sel, rectangular, visual_order),
            None => String::new(),
        }
    }

    /// Returns the selection text from an active CopyOverlay's authoritative
    /// state, bypassing the deferred TermWindow mirror update.
    fn overlay_selection_text(&self, pane: &Arc<dyn Pane>, visual_order: bool) -> Option<String> {
        let (range, rectangular) = {
            let state = self.pane_state(pane.pane_id());
            let overlay = state.overlay.as_ref()?;
            let copy = overlay.pane.downcast_ref::<CopyOverlay>()?;
            copy.current_selection()?
        };
        Some(Self::extract_selection_text(
            pane,
            &range,
            rectangular,
            visual_order,
        ))
    }

    /// Extracts the textual content of a selection range from the pane's
    /// logical lines. Shared between the TermWindow mirror path and the
    /// CopyOverlay authoritative path.
    fn extract_selection_text(
        pane: &Arc<dyn Pane>,
        sel: &SelectionRange,
        rectangular: bool,
        visual_order: bool,
    ) -> String {
        let mut lines = pane.get_logical_lines(sel.rows());
        if visual_order {
            lines = split_at_row_ends(lines, pane.get_dimensions().cols);
            let rows = sel.rows();
            lines.retain(|line| {
                line.first_row < rows.end
                    && line.first_row + line.physical_lines.len() as StableRowIndex > rows.start
            });
        }
        selected_text(&lines, sel, rectangular, visual_order)
    }

    pub fn clear_selection(&mut self, pane: &Arc<dyn Pane>) {
        let mut selection = self.selection(pane.pane_id());
        selection.clear();
        selection.seqno = pane.get_current_seqno();
        self.window.as_ref().unwrap().invalidate();
    }

    pub fn extend_selection_at_mouse_cursor(&mut self, mode: SelectionMode, pane: &Arc<dyn Pane>) {
        self.selection(pane.pane_id()).seqno = pane.get_current_seqno();
        let (position, y) = match self.pane_state(pane.pane_id()).mouse_terminal_coords {
            Some(coords) => coords,
            None => return,
        };
        let x = position.column;
        match mode {
            SelectionMode::Cell | SelectionMode::Block => {
                // Origin is the cell in which the selection action started. E.g. the cell
                // that had the mouse over it when the left mouse button was pressed
                let origin = self
                    .selection(pane.pane_id())
                    .origin
                    .unwrap_or(SelectionCoordinate::x_y(x, y));
                self.selection(pane.pane_id()).origin = Some(origin);
                self.selection(pane.pane_id()).rectangular = mode == SelectionMode::Block;

                // Compute the start and end horizontall cell of the selection.
                // The selection extent depends on the mouse cursor position in relation
                // to the origin.
                let (start_x, end_x) = if mode == SelectionMode::Block {
                    if x >= origin.x {
                        // If the selection is extending forwards from the origin,
                        // it includes the origin
                        (origin.x, SelectionX::Cell(x).saturating_sub(1))
                    } else {
                        // If the selection is extending backwards from the origin,
                        // it doesn't include the origin
                        (origin.x.saturating_sub(1), SelectionX::Cell(x))
                    }
                } else {
                    if (x >= origin.x && y == origin.y) || y > origin.y {
                        // If the selection is extending forwards from the origin, it includes the
                        // origin and doesn't include the cell under the cursor. Note that the
                        // reported cell here is offset by -50% from the real cell you see on the
                        // screen, so this causes a visual cell on the screen to be selected when
                        // the mouse moves over 50% of its width, which effectively means the next
                        // cell is being reported here, hence it's excluded
                        (origin.x, SelectionX::Cell(x).saturating_sub(1))
                    } else {
                        // If the selection is extending backwards from the origin, it doesn't
                        // include the origin and includes the cell under the cursor, which has
                        // the same effect as described above when going backwards
                        (origin.x.saturating_sub(1), SelectionX::Cell(x))
                    }
                };

                self.selection(pane.pane_id()).range =
                    if mode == SelectionMode::Block && origin.x == x {
                        // Ignore rectangle selections with a width of zero
                        None
                    } else if origin.x != x || origin.y != y {
                        // Only considers a selection if the cursor moved from the origin point
                        Some(
                            SelectionRange::start(SelectionCoordinate {
                                x: start_x,
                                y: origin.y,
                            })
                            .extend(SelectionCoordinate { x: end_x, y }),
                        )
                    } else {
                        None
                    };
            }
            SelectionMode::Word => {
                let end_word = SelectionRange::word_around(SelectionCoordinate::x_y(x, y), &**pane);

                let start_coord = self
                    .selection(pane.pane_id())
                    .origin
                    .unwrap_or(end_word.start);
                let start_word = SelectionRange::word_around(start_coord, &**pane);

                let selection_range = start_word.extend_with(end_word);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
            }
            SelectionMode::Line => {
                let end_line = SelectionRange::line_around(SelectionCoordinate::x_y(x, y), &**pane);

                let start_coord = self
                    .selection(pane.pane_id())
                    .origin
                    .unwrap_or(end_line.start);
                let start_line = SelectionRange::line_around(start_coord, &**pane);

                let selection_range = start_line.extend_with(end_line);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
            }
            SelectionMode::SemanticZone => {
                let end_word = SelectionRange::zone_around(SelectionCoordinate::x_y(x, y), &**pane);

                let start_coord = self
                    .selection(pane.pane_id())
                    .origin
                    .unwrap_or(end_word.start);
                let start_word = SelectionRange::zone_around(start_coord, &**pane);

                let selection_range = start_word.extend_with(end_word);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
            }
        }

        let dims = pane.get_dimensions();

        // Scroll viewport when mouse mouves out of its vertical bounds
        if position.row == 0 && position.y_pixel_offset < 0 {
            self.set_viewport(pane.pane_id(), Some(y.saturating_sub(1)), dims);
        } else if position.row >= dims.viewport_rows as i64 {
            let top = self
                .get_viewport(pane.pane_id())
                .unwrap_or(dims.physical_top);
            self.set_viewport(pane.pane_id(), Some(top + 1), dims);
        }

        self.window.as_ref().unwrap().invalidate();
    }

    pub fn select_text_at_mouse_cursor(&mut self, mode: SelectionMode, pane: &Arc<dyn Pane>) {
        let (x, y) = match self.pane_state(pane.pane_id()).mouse_terminal_coords {
            Some(coords) => (coords.0.column, coords.1),
            None => return,
        };
        match mode {
            SelectionMode::Line => {
                let start = SelectionCoordinate::x_y(x, y);
                let selection_range = SelectionRange::line_around(start, &**pane);

                self.selection(pane.pane_id()).origin = Some(start);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
            }
            SelectionMode::Word => {
                let selection_range =
                    SelectionRange::word_around(SelectionCoordinate::x_y(x, y), &**pane);

                self.selection(pane.pane_id()).origin = Some(selection_range.start);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
            }
            SelectionMode::SemanticZone => {
                let selection_range =
                    SelectionRange::zone_around(SelectionCoordinate::x_y(x, y), &**pane);

                self.selection(pane.pane_id()).origin = Some(selection_range.start);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
            }
            SelectionMode::Cell | SelectionMode::Block => {
                self.selection(pane.pane_id())
                    .begin(SelectionCoordinate::x_y(x, y));
                self.selection(pane.pane_id()).rectangular = mode == SelectionMode::Block;
            }
        }

        self.selection(pane.pane_id()).seqno = pane.get_current_seqno();
        self.window.as_ref().unwrap().invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyterm_term::{CellAttributes, Line};

    fn logical(first_row: StableRowIndex, rows: &[&str]) -> LogicalLine {
        let line = |text: &str| Line::from_text(text, &CellAttributes::default(), 1, None);
        LogicalLine {
            physical_lines: rows.iter().map(|text| line(text)).collect(),
            logical: line(&rows.concat()),
            first_row,
        }
    }

    fn range(start: (usize, StableRowIndex), end: (usize, StableRowIndex)) -> SelectionRange {
        SelectionRange {
            start: SelectionCoordinate::x_y(start.0, start.1),
            end: SelectionCoordinate::x_y(end.0, end.1),
        }
    }

    /// The line as reported: vowel points stay on their letters, and the full
    /// stop at the left edge is outside the selection.
    #[test]
    fn copies_pointed_hebrew_in_reading_order() {
        let words = ["עִבְדוּ", "אֶת", "ה׳", "בְּשִׂמְחָה,", "בֹּאוּ", "לְפָנָיו", "בִּרְנָנָה"];
        let text = words.join(" ");
        let logical_line = logical(0, &[&text]);
        let cells: Vec<String> = logical_line.physical_lines[0]
            .visible_cells()
            .map(|cell| cell.str().to_string())
            .collect();
        let visual: String = cells.iter().rev().map(String::as_str).collect();
        let lines = [logical(0, &[&format!(".{visual} ▎")])];
        let sel = range((1, 0), (cells.len(), 0));

        assert_eq!(selected_text(&lines, &sel, false, true), text);
        assert_eq!(selected_text(&lines, &sel, false, false), visual);
    }

    #[test]
    fn only_the_selected_word_is_copied() {
        let lines = [logical(0, &["!רבח ,םולש"])];
        assert_eq!(
            selected_text(&lines, &range((6, 0), (9, 0)), false, true),
            "שלום"
        );
    }

    #[test]
    fn lines_keep_their_order_and_plain_ones_their_text() {
        let lines = [
            logical(0, &["1. Привет:  "]),
            logical(1, &["  !םולש   "]),
            logical(2, &["конец"]),
        ];
        assert_eq!(
            selected_text(&lines, &range((0, 0), (10, 2)), false, true),
            "1. Привет:\n  שלום!\nконец"
        );
    }

    #[test]
    fn a_wrapped_line_is_read_as_a_whole() {
        let lines = [logical(0, &["!רבח ", ",םולש"])];
        assert_eq!(
            selected_text(&lines, &range((0, 0), (10, 1)), false, true),
            "שלום, חבר!"
        );
    }

    /// As reported: ConPTY marked every row as wrapped, so a whole answer was
    /// taken for one line and copied without line ends.
    #[test]
    fn rows_marked_as_wrapped_by_conpty_stay_separate() {
        let blank = " ".repeat(40);
        let mut joined = logical(
            5,
            &[
                "● 1. Привет, друг!",
                &blank,
                "  !רבח ,םולש ▎",
                "  ▎ Шалом, хавер!",
            ],
        );
        for row in &mut joined.physical_lines {
            row.set_last_cell_was_wrapped(true, 2);
        }
        let lines = split_at_row_ends(vec![joined], 40);
        assert_eq!(
            lines.iter().map(|l| l.first_row).collect::<Vec<_>>(),
            [5, 6, 7, 8]
        );
        assert_eq!(
            selected_text(&lines, &range((2, 5), (40, 8)), false, true),
            "1. Привет, друг!\n\n  ▎ שלום, חבר!\n  ▎ Шалом, хавер!"
        );
    }

    #[test]
    fn a_row_full_of_text_stays_joined() {
        let mut line = logical(0, &["abcdef", "gh"]);
        line.physical_lines[0].set_last_cell_was_wrapped(true, 2);
        let lines = split_at_row_ends(vec![line], 6);
        assert_eq!(lines.len(), 1);
        assert_eq!(
            selected_text(&lines, &range((0, 0), (5, 1)), false, true),
            "abcdefgh"
        );
    }
}
