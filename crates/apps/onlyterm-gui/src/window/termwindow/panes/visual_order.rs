//! Recovers reading order from text that a program (Claude Code) has already
//! laid out in visual order, so that copied right-to-left text reads correctly.
//!
//! The layout loses information: several source lines can look the same. Each
//! paragraph direction is tried, and a result counts only if laying it out again
//! gives what is on screen; punctuation decides between the remaining two.
use onlyterm_bidi::{bidi_class_for_char, BidiClass, BidiContext, ParagraphDirectionHint};
use onlyterm_term::{CellAttributes, Line};
use std::ops::Range;

pub(super) fn is_rtl(c: char) -> bool {
    matches!(
        bidi_class_for_char(c),
        BidiClass::RightToLeft | BidiClass::ArabicLetter
    )
}

/// Returns the indices of `visual` in reading order. `visual` holds the first
/// character of every cell of one line.
pub(super) fn reading_order(visual: &[char]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..visual.len()).collect();
    if !visual.iter().any(|&c| is_rtl(c)) {
        return order;
    }
    let (start, end) = text_bounds(visual);
    let text = &visual[start..end];

    let candidates = (
        Candidate::new(text, ParagraphDirectionHint::LeftToRight),
        Candidate::new(text, ParagraphDirectionHint::RightToLeft),
    );
    let (Some(ltr), Some(rtl)) = candidates else {
        return order;
    };
    let best = if ltr.round_trips != rtl.round_trips {
        if ltr.round_trips {
            ltr
        } else {
            rtl
        }
    } else {
        let rtl_letters = text.iter().filter(|&&c| is_rtl(c)).count();
        let ltr_letters = text
            .iter()
            .filter(|&&c| bidi_class_for_char(c) == BidiClass::LeftToRight)
            .count();
        if (rtl.fit, rtl_letters) > (ltr.fit, ltr_letters) {
            rtl
        } else {
            ltr
        }
    };
    let best = move_numbers_back(text, best.order);
    for (slot, idx) in order[start..end].iter_mut().zip(best) {
        *slot = start + idx;
    }
    order
}

struct Candidate {
    order: Vec<usize>,
    round_trips: bool,
    fit: i32,
}

impl Candidate {
    /// `None` if the text holds formatting characters that reordering drops.
    fn new(visual: &[char], direction: ParagraphDirectionHint) -> Option<Self> {
        Self::from_order(visual, reorder(visual, direction)?)
    }

    fn from_order(visual: &[char], order: Vec<usize>) -> Option<Self> {
        let text: Vec<char> = order.iter().map(|&i| visual[i]).collect();
        let again = reorder(&text, ParagraphDirectionHint::AutoLeftToRight)?;
        Some(Self {
            round_trips: again.iter().map(|&i| text[i]).eq(visual.iter().copied()),
            fit: punctuation_fit(&text),
            order,
        })
    }
}

fn reorder(text: &[char], direction: ParagraphDirectionHint) -> Option<Vec<usize>> {
    let mut context = BidiContext::new();
    context.resolve_paragraph(text, direction);
    let (_, order) = context.reorder_line(0..text.len());
    (order.len() == text.len()).then_some(order)
}

/// "№30 אום — 1-я" looks the same as "№30 1 — אום-я" would. Where the letters
/// that end a number ("1-я", "2-го") have come to follow a right-to-left word,
/// the number in front of that word belongs after it.
fn move_numbers_back(visual: &[char], mut order: Vec<usize>) -> Vec<usize> {
    let ltr = |c: char| bidi_class_for_char(c) == BidiClass::LeftToRight;
    let mut pos = 0;
    while let Some(first) = (pos..visual.len()).find(|&i| is_rtl(visual[i])) {
        let limit = (first..visual.len())
            .find(|&i| ltr(visual[i]))
            .unwrap_or(visual.len());
        let end = (first..limit)
            .rfind(|&i| is_rtl(visual[i]))
            .unwrap_or(first)
            + 1;
        pos = limit.max(end);

        let ending = visual[end..].strip_prefix(&['-']).map_or(0, |rest| {
            rest.iter().take_while(|c| c.is_alphabetic()).count()
        });
        let ends_number = (1..=3).contains(&ending);
        let Some(number) = number_before(visual, first) else {
            continue;
        };
        if !ends_number || order[number.start..first] != *(number.start..first).collect::<Vec<_>>()
        {
            continue;
        }
        let Some(part) = reorder(
            &visual[number.start..end],
            ParagraphDirectionHint::RightToLeft,
        ) else {
            continue;
        };
        let mut moved = order.clone();
        for (slot, idx) in moved[number.start..end].iter_mut().zip(part) {
            *slot = number.start + idx;
        }
        // Still has to hold every character once and to look the same.
        let mut seen = moved.clone();
        seen.sort_unstable();
        if seen.into_iter().eq(0..visual.len())
            && Candidate::from_order(visual, moved.clone()).is_some_and(|c| c.round_trips)
        {
            order = moved;
        }
    }
    order
}

/// The number that stands before `end` with only spaces and signs in between.
fn number_before(text: &[char], end: usize) -> Option<Range<usize>> {
    let last = (0..end).rfind(|&i| text[i].is_alphanumeric())?;
    let mut start = last + 1;
    while start > 0
        && (text[start - 1].is_ascii_digit()
            || (start > 1
                && matches!(text[start - 1], '.' | ',' | ':' | '/')
                && text[start - 2].is_ascii_digit()))
    {
        start -= 1;
    }
    (start <= last).then_some(start..last + 1)
}

/// Puts text that a program copied from its own screen into reading order.
/// `rows` is what the screen shows. `None` if the text is not laid out the way
/// it looks there: it is then in reading order already, or from elsewhere.
pub(super) fn copied_in_reading_order(text: &str, rows: &[Line]) -> Option<String> {
    let rows: Vec<Vec<char>> = rows.iter().map(|row| Cells::new(row).bases).collect();
    let mut on_screen = false;
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            if !line.chars().any(is_rtl) {
                return line.to_string();
            }
            let cells = Cells::new(&Line::from_text(line, &CellAttributes::default(), 0, None));
            if let Some(read) = read_from_screen(&cells, &rows) {
                on_screen |= read != line;
                return read;
            }
            // Scrolled away. Right only if the rest is found on screen.
            read_cells(&cells.bases, 0..cells.bases.len(), &cells.text)
        })
        .collect();
    on_screen.then(|| lines.join("\n"))
}

/// Text split into cells. Only the base character of each is compared with the
/// screen: Claude Code copies vowel points that it does not display.
struct Cells {
    text: Vec<String>,
    bases: Vec<char>,
}

impl Cells {
    fn new(line: &Line) -> Self {
        let text: Vec<String> = line
            .visible_cells()
            .map(|cell| cell.str().to_string())
            .collect();
        let bases = text
            .iter()
            .map(|cell| cell.chars().next().unwrap_or(' '))
            .collect();
        Self { text, bases }
    }
}

/// `cells` stand in `part` of `row`; returns them in the reading order that the
/// whole row has.
fn read_cells(row: &[char], part: Range<usize>, cells: &[String]) -> String {
    reading_order(row)
        .into_iter()
        .filter(|i| part.contains(i))
        .map(|i| cells[i - part.start].as_str())
        .collect()
}

/// The range of `text` without the blanks around it.
fn trimmed(text: &[char]) -> Range<usize> {
    let Some(start) = text.iter().position(|c| !c.is_whitespace()) else {
        return 0..0;
    };
    let last = text.iter().rposition(|c| !c.is_whitespace());
    start..last.map_or(start, |last| last + 1)
}

/// Finds a copied line in the rows. The program joins the rows of a paragraph
/// that it wrapped, and each of them was laid out on its own.
fn read_from_screen(line: &Cells, rows: &[Vec<char>]) -> Option<String> {
    let body = trimmed(&line.bases);
    let indent = line.text[..body.start].concat();
    let bases = &line.bases[body.clone()];
    let text = &line.text[body];
    for (idx, row) in rows.iter().enumerate() {
        if let Some(at) = row.windows(bases.len()).position(|part| part == bases) {
            let read = read_cells(row, at..at + bases.len(), text);
            return Some(format!("{indent}{read}"));
        }
        if let Some(read) = read_wrapped(bases, text, row, &rows[idx + 1..]) {
            return Some(format!("{indent}{read}"));
        }
    }
    None
}

fn read_wrapped(
    bases: &[char],
    text: &[String],
    first: &[char],
    following: &[Vec<char>],
) -> Option<String> {
    let end = trimmed(first).end;
    let at = (0..end).find(|&at| bases.starts_with(&first[at..end]))?;
    let mut pos = end - at;
    let mut read = read_cells(first, at..end, &text[..pos]).trim().to_string();
    let mut was_rtl = bases[..pos].iter().any(|&c| is_rtl(c));

    for row in following {
        let gap = trimmed(&bases[pos..]).start;
        let rest = &bases[pos + gap..];
        let shown = trimmed(row);
        let len = shown.len().min(rest.len());
        if len == 0 || rest[..len] != row[shown.start..shown.start + len] {
            return None;
        }
        let rtl = rest[..len].iter().any(|&c| is_rtl(c));
        if gap > 0 {
            read.push_str(&text[pos..pos + gap].concat());
        } else if was_rtl || rtl {
            // The space at the break is at the other end of a right-to-left row.
            read.push(' ');
        }
        pos += gap;
        let part = shown.start..shown.start + len;
        read.push_str(read_cells(row, part, &text[pos..pos + len]).trim());
        pos += len;
        was_rtl = rtl;
        if pos == bases.len() {
            return Some(read);
        }
    }
    None
}

/// Whether the text of `row` really goes on in the next one. ConPTY marks every
/// row that was once filled to the last column, also when it is a background or
/// a frame, and keeps the mark after the end of the row is erased.
pub(super) fn continues_on_next_row(row: &Line, cols: usize) -> bool {
    if !row.last_cell_was_wrapped() || row.len() < cols {
        return false;
    }
    let bases = Cells::new(row).bases;
    let blanks = bases.iter().rev().take_while(|c| c.is_whitespace()).count();
    blanks <= 1 && bases.last().is_some_and(|&c| !is_bar(c))
}

/// How well punctuation sits: it follows a word, and a quote bar comes first.
fn punctuation_fit(text: &[char]) -> i32 {
    let blank = |c: Option<&char>| c.is_none_or(|c| c.is_whitespace());
    let mut fit = 0;
    for (i, c) in text.iter().enumerate() {
        if matches!(c, '.' | ',' | '!' | '?' | ':' | ';') {
            let before = blank(i.checked_sub(1).and_then(|i| text.get(i)));
            let after = blank(text.get(i + 1));
            fit += i32::from(after && !before) - i32::from(before && !after);
        }
    }
    let bar = |c: Option<&char>| i32::from(c.is_some_and(|&c| is_bar(c)));
    fit + bar(text.first()) - bar(text.last())
}

/// Box drawing and block elements.
fn is_bar(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259f}')
}

/// Narrows the line to the text the program laid out as one piece, leaving out
/// the indentation, the message marker and the box around it.
fn text_bounds(line: &[char]) -> (usize, usize) {
    let (mut start, mut end) = trim(line, 0, line.len());
    let marker = line[start];
    let framed = is_bar(marker);
    if (framed || matches!(marker, '●' | '⏺' | '❯' | '>' | '⎿'))
        && line.get(start + 1).is_some_and(|c| c.is_whitespace())
    {
        start += 1;
        if framed && is_bar(line[end - 1]) {
            end -= 1;
        }
        (start, end) = trim(line, start, end);
    }
    (start, end)
}

/// The range always holds a right-to-left letter, so it is never blank.
fn trim(line: &[char], mut start: usize, mut end: usize) -> (usize, usize) {
    while line[start].is_whitespace() {
        start += 1;
    }
    while line[end - 1].is_whitespace() {
        end -= 1;
    }
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(visual: &str) -> String {
        let chars: Vec<char> = visual.chars().collect();
        reading_order(&chars).iter().map(|&i| chars[i]).collect()
    }

    /// Lays `text` out the way the program does, then reads it back.
    fn assert_survives(text: &str) {
        let chars: Vec<char> = text.chars().collect();
        let visual: String = reorder(&chars, ParagraphDirectionHint::AutoLeftToRight)
            .unwrap()
            .iter()
            .map(|&i| chars[i])
            .collect();
        assert_ne!(visual, text);
        assert_eq!(read(&visual), text, "on screen: {visual:?}");
    }

    #[test]
    fn lines_survive_layout_and_copy() {
        for text in [
            "▎ שלום, חבר!",
            "▎ עבדו את ה׳ בשמחה, באו לפניו ברננה.",
            "▎ אני אוהב Rust",
            "אני אוהב Rust.",
            "1. שלום, Claude!",
            "שנת 2027, חודש 1",
            "(שלום) עולם",
            "קובץ src/main.rs נשמר.",
            "Слово שלום, חבר! вот",
            "Shalom: שלום עליכם",
            "Из 12 книг: אבג 12 דה.",
        ] {
            assert_survives(text);
        }
    }

    #[test]
    fn text_without_rtl_is_untouched() {
        for text in ["", "   ", "Привет, 12 (abc)!  ", "│ a │"] {
            assert_eq!(read(text), text);
        }
    }

    #[test]
    fn indentation_marker_and_box_stay_in_place() {
        assert_eq!(read("  !םולש  "), "  שלום!  ");
        assert_eq!(read("● !םולש"), "● שלום!");
        assert_eq!(read("  ⎿  !םולש"), "  ⎿  שלום!");
        assert_eq!(read("│ !םולש  │"), "│ שלום!  │");
    }

    #[test]
    fn a_number_with_an_ending_returns_behind_the_hebrew_word() {
        for text in [
            "Юпитер — №30 אום — 1-я",
            "№57 имя: נממ — 1-я буква, ещё אבג — 2-я",
        ] {
            assert_survives(text);
        }
    }

    #[test]
    fn a_plain_number_stays_where_it_is_shown() {
        // "Глава אבג 5 вот" looks the same.
        assert_eq!(read("Глава 5 גבא вот"), "Глава 5 אבג вот");
        assert_eq!(read("Ещё 5 גבא-слово"), "Ещё 5 אבג-слово");
    }

    fn screen(rows: &[&str]) -> Vec<Line> {
        rows.iter()
            .map(|text| Line::from_text(text, &CellAttributes::default(), 1, None))
            .collect()
    }

    #[test]
    fn program_copy_is_put_into_reading_order() {
        let rows = screen(&[
            "● 1. Привет, друг!",
            "  !רבח ,םולש ▎",
            "  Слово םולש, затем רבח и конец.",
        ]);
        assert_eq!(
            copied_in_reading_order(
                "1. Привет, друг!\n!רבח ,םולש ▎\nСлово םולש, затем רבח",
                &rows
            )
            .as_deref(),
            Some("1. Привет, друг!\n▎ שלום, חבר!\nСлово שלום, затем חבר")
        );
        assert_eq!(
            copied_in_reading_order("רבח ,םולש", &rows).as_deref(),
            Some("שלום, חבר")
        );
    }

    #[test]
    fn text_in_reading_order_or_from_elsewhere_is_left_alone() {
        let rows = screen(&["  !רבח ,םולש ▎", "  Привет"]);
        for text in ["שלום, חבר!", "Привет", "הבא", ""] {
            assert_eq!(copied_in_reading_order(text, &rows), None, "{text:?}");
        }
    }

    #[test]
    fn rows_of_a_wrapped_paragraph_are_read_one_by_one() {
        let rows = screen(&["  Слово םולש и ещё", "  раз רבח конец"]);
        assert_eq!(
            copied_in_reading_order("Слово םולש и ещё раз רבח конец", &rows).as_deref(),
            Some("Слово שלום и ещё раз חבר конец")
        );
        let rows = screen(&["  רבח ,םולש", "  !בוט םוי"]);
        assert_eq!(
            copied_in_reading_order("רבח ,םולש!בוט םוי", &rows).as_deref(),
            Some("שלום, חבר יום טוב!")
        );
    }

    #[test]
    fn a_line_that_has_scrolled_away_follows_the_rest() {
        let rows = screen(&["  רבח"]);
        assert_eq!(
            copied_in_reading_order("םולש\nרבח", &rows).as_deref(),
            Some("שלום\nחבר")
        );
    }

    /// As reported: the clipboard has vowel points, the screen does not.
    #[test]
    fn vowel_points_that_are_not_displayed_do_not_matter() {
        let rows = screen(&["  .הננרב וינפל ואב ,החמשב ׳ה תא ודבע ▎"]);
        let text = "עִבְדוּ אֶת ה׳ בְּשִׂמְחָה, בֹּאוּ לְפָנָיו בִּרְנָנָה";
        let cells = Cells::new(&screen(&[text])[0]);
        let copied: String = cells.text.iter().rev().map(String::as_str).collect();
        assert_eq!(
            copied_in_reading_order(&copied, &rows).as_deref(),
            Some(text)
        );
        assert_eq!(
            copied_in_reading_order(&format!(".{copied} ▎"), &rows),
            Some(format!("▎ {text}."))
        );
    }

    #[test]
    fn wrap_marks_count_only_on_rows_full_of_text() {
        let row = |text: &str| {
            let mut line = screen(&[text]).remove(0);
            line.set_last_cell_was_wrapped(true, 2);
            line
        };
        assert!(continues_on_next_row(&row("abcdef"), 6));
        assert!(continues_on_next_row(&row("abcde "), 6));
        assert!(!continues_on_next_row(&row("abc"), 6));
        assert!(!continues_on_next_row(&row("abc   "), 6));
        assert!(!continues_on_next_row(&row("──────"), 6));
        assert!(!continues_on_next_row(&screen(&["abcdef"])[0], 6));
    }
}
