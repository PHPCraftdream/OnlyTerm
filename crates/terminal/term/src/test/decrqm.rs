//! What the terminal answers to a request for the state of a mode (DECRQM),
//! checked against the exact bytes that a program reads back.
use super::mouse::SyncWriter;
use super::*;
use k9::assert_equal as assert_eq;

/// Feeds `input` to a fresh terminal and checks the bytes it writes back.
fn answer(input: &str, expected: &str) {
    let writer = SyncWriter::new();
    let mut term = TestTerm::new_with_writer(24, 80, 0, Box::new(writer.clone()));
    term.print(input);
    let got = writer.wait_for_len(expected.len());
    assert_eq!(
        String::from_utf8_lossy(&got).to_string(),
        expected.to_string(),
        "for {input:?}"
    );
}

#[test]
fn reverse_video_is_reported_as_it_is() {
    answer("\x1b[?5$p", "\x1b[?5;2$y");
    answer("\x1b[?5h\x1b[?5$p", "\x1b[?5;1$y");
    answer("\x1b[?5h\x1b[?5l\x1b[?5$p", "\x1b[?5;2$y");
}

#[test]
fn the_alternate_screen_modes_report_which_screen_is_up() {
    for mode in [47, 1047, 1049] {
        answer(&format!("\x1b[?{mode}$p"), &format!("\x1b[?{mode};2$y"));
        answer(
            &format!("\x1b[?{mode}h\x1b[?{mode}$p"),
            &format!("\x1b[?{mode};1$y"),
        );
        answer(
            &format!("\x1b[?{mode}h\x1b[?{mode}l\x1b[?{mode}$p"),
            &format!("\x1b[?{mode};2$y"),
        );
    }
}

#[test]
fn modes_that_are_never_set_are_known_and_reset() {
    // Save cursor is an action; smooth scroll is always "fast".
    answer("\x1b[?1048$p", "\x1b[?1048;2$y");
    answer("\x1b[?4$p", "\x1b[?4;2$y");
}

#[test]
fn auto_repeat_is_permanently_set() {
    answer("\x1b[?8$p", "\x1b[?8;3$y");
}

#[test]
fn an_ansi_mode_is_asked_about_without_the_question_mark() {
    // 4 is insert mode here, and smooth scroll as a DEC private mode.
    answer("\x1b[4$p", "\x1b[4;2$y");
    answer("\x1b[4h\x1b[4$p", "\x1b[4;1$y");
    answer("\x1b[?4$p", "\x1b[?4;2$y");
    answer("\x1b[20$p", "\x1b[20;2$y");
    answer("\x1b[20h\x1b[20$p", "\x1b[20;1$y");
}

#[test]
fn the_ansi_show_cursor_mode_is_reported_as_it_is() {
    answer("\x1b[25$p", "\x1b[25;1$y");
    answer("\x1b[25l\x1b[25$p", "\x1b[25;2$y");
}

#[test]
fn a_mode_that_is_not_known_is_reported_as_unknown() {
    answer("\x1b[?9999$p", "\x1b[?9999;0$y");
    answer("\x1b[9999$p", "\x1b[9999;0$y");
}
