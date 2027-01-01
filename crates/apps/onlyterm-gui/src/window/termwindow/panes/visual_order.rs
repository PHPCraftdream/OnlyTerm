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
    let rows: Vec<Row> = rows.iter().map(Row::new).collect();
    let mut on_screen = false;
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            if !line.chars().any(is_rtl) {
                return line.to_string();
            }
            if let Some(read) = read_from_screen(line, &rows) {
                on_screen |= read != line;
                return read;
            }
            // Scrolled away. Right only if the rest is found on screen.
            let row = Row::new(&Line::from_text(line, &CellAttributes::default(), 0, None));
            row.read(0..row.text.len())
        })
        .collect();
    on_screen.then(|| lines.join("\n"))
}

/// Finds `line` in the rows. The program joins the rows of a paragraph that it
/// wrapped, and each of them was laid out on its own.
fn read_from_screen(line: &str, rows: &[Row]) -> Option<String> {
    let body = line.trim();
    let indent = &line[..line.len() - line.trim_start().len()];
    for (idx, row) in rows.iter().enumerate() {
        if let Some(at) = row.text.find(body) {
            return Some(format!("{indent}{}", row.read(at..at + body.len())));
        }
        if let Some(read) = read_wrapped(body, row, &rows[idx + 1..]) {
            return Some(format!("{indent}{read}"));
        }
    }
    None
}

fn read_wrapped(body: &str, first: &Row, following: &[Row]) -> Option<String> {
    let shown = first.text.trim_end();
    let at = shown
        .char_indices()
        .map(|(at, _)| at)
        .find(|&at| body.starts_with(&shown[at..]))?;
    let mut read = first.read(at..shown.len()).trim().to_string();
    let mut was_rtl = shown[at..].chars().any(is_rtl);
    let mut rest = &body[shown.len() - at..];

    for row in following {
        let next = rest.trim_start();
        let gap = &rest[..rest.len() - next.len()];
        let shown = row.text.trim();
        if shown.is_empty() {
            return None;
        }
        let start = row.text.len() - row.text.trim_start().len();
        let len = if next.starts_with(shown) {
            shown.len()
        } else if shown.starts_with(next) {
            next.len()
        } else {
            return None;
        };
        let is_rtl = next[..len].chars().any(is_rtl);
        // The space at the break is at the other end of a right-to-left row.
        read.push_str(if gap.is_empty() && (was_rtl || is_rtl) {
            " "
        } else {
            gap
        });
        read.push_str(row.read(start..start + len).trim());
        was_rtl = is_rtl;
        rest = &next[len..];
        if rest.is_empty() {
            return Some(read);
        }
    }
    None
}

/// A row of the screen: its text and where each cell starts in it.
struct Row {
    text: String,
    starts: Vec<usize>,
}

impl Row {
    fn new(line: &Line) -> Self {
        let mut text = String::new();
        let mut starts = vec![];
        for cell in line.visible_cells() {
            starts.push(text.len());
            text.push_str(cell.str());
        }
        Self { text, starts }
    }

    /// The cells of `part` in the reading order of the whole row.
    fn read(&self, part: Range<usize>) -> String {
        let cell = |i: usize| {
            let end = self.starts.get(i + 1).copied().unwrap_or(self.text.len());
            &self.text[self.starts[i]..end]
        };
        let first_chars: Vec<char> = (0..self.starts.len())
            .map(|i| cell(i).chars().next().unwrap_or(' '))
            .collect();
        reading_order(&first_chars)
            .into_iter()
            .filter(|&i| part.contains(&self.starts[i]))
            .map(cell)
            .collect()
    }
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
}
