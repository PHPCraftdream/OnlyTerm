//! A line that is already in visual order must not be reordered again.
use onlyterm_bidi::{BidiContext, ParagraphDirectionHint};

fn visual(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut context = BidiContext::new();
    context.resolve_paragraph(&chars, ParagraphDirectionHint::AutoLeftToRight);
    context
        .reordered_runs(0..chars.len())
        .iter()
        .flat_map(|run| run.indices.iter().map(|&i| chars[i]))
        .collect()
}

#[test]
fn second_pass_turns_hebrew_words_back_around() {
    let logical = "Юпитер — №30 \u{5d0}\u{5d5}\u{5dd} — 1-я";
    let once = visual(logical);
    assert_eq!(once, "Юпитер — №30 1 — \u{5dd}\u{5d5}\u{5d0}-я");
    // What the screen showed: the number has moved, the letters are backwards.
    assert_eq!(visual(&once), "Юпитер — №30 1 — \u{5d0}\u{5d5}\u{5dd}-я");
}
