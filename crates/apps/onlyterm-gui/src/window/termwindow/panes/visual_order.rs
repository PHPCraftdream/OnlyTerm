//! Recovers reading order from text that a program (Claude Code) has already
//! laid out in visual order, so that copied right-to-left text reads correctly.
//!
//! The layout loses information: several source lines can look the same. Each
//! paragraph direction is tried, and a result counts only if laying it out again
//! gives what is on screen; punctuation decides between the remaining two.
use onlyterm_bidi::{bidi_class_for_char, BidiClass, BidiContext, ParagraphDirectionHint};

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
    for (slot, idx) in order[start..end].iter_mut().zip(best.order) {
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
        let order = reorder(visual, direction)?;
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
    fn a_number_next_to_hebrew_is_ambiguous_but_words_are_readable() {
        // "№30 אום — 1-я" and "№30 1 — אום-я" look the same on screen.
        assert_eq!(read("№30 1 — םוא-я"), "№30 1 — אום-я");
    }
}
