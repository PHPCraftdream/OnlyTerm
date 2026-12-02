//! What a program can make the terminal spend with graphics escape sequences.

use super::*;
use std::assert_eq;
use std::time::{Duration, Instant};

/// How long a sixel that only says a lot may take. It is a few milliseconds
/// when the part beyond the edge of the image is skipped; stepping through it
/// pixel by pixel takes tens of seconds.
const SIXEL_BUDGET: Duration = Duration::from_secs(5);

#[test]
fn a_huge_sixel_repeat_beyond_the_image_is_skipped_not_stepped_through() {
    let mut term = TestTerm::new(3, 20, 0);
    let start = Instant::now();

    // A 100x12 pixel image, and a run of 4294967295 pixels in it.
    term.print(b"\x1bPq\"1;1;100;12!4294967295~\x1b\\");

    assert!(start.elapsed() < SIXEL_BUDGET, "took {:?}", start.elapsed());
    term.print(b"ok");
    assert!(term
        .screen()
        .visible_lines()
        .iter()
        .any(|line| line.visible_cells().any(|cell| cell.str() == "o")));
}

#[test]
fn a_sixel_repeat_without_a_count_draws_one_pixel_column() {
    let mut term = TestTerm::new(3, 20, 0);
    let start = Instant::now();

    term.print(b"\x1bPq\"1;1;100;12!~\x1b\\");

    assert!(start.elapsed() < SIXEL_BUDGET, "took {:?}", start.elapsed());
}

#[test]
fn many_sixel_lines_do_not_overflow_the_row_counter() {
    let mut term = TestTerm::new(3, 20, 0);
    let mut data = b"\x1bPq\"1;1;10;12".to_vec();
    data.resize(data.len() + 100_000, b'-');
    data.extend(b"~\x1b\\");

    term.print(&data);
    term.print(b"ok");
}

// ---- Kitty graphics ----

/// A tiny but valid 11x11 PNG (484 bytes of RGBA once decoded).
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAsAAAALCAYAAACprHcmAAAACXBIWXMAAAGKAAABigEzlzBYAAAAOUlEQVQYlZXOwQ0AMAzCQEdi7yaT0xWAN7JuDCac2PQKYxflycOoICOKtPIuqFCg4/LzKxiz6xjyAYh9DR1sLUN1AAAAAElFTkSuQmCC";
const PNG_BYTES: usize = 11 * 11 * 4;

fn b64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn kitty(term: &mut TestTerm, keys: &str, payload: &str) {
    term.print(format!("\x1b_G{keys};{payload}\x1b\\"));
}

/// An image that is placed on the screen at `col`, `row`.
fn place(term: &mut TestTerm, keys: &str, col: isize, row: isize) {
    term.cup(col, row);
    kitty(term, &format!("a=T,t=d,f=100,{keys}"), PNG);
}

#[test]
fn an_image_that_replaces_the_one_without_an_id_is_counted_once() {
    let mut term = TestTerm::new(5, 40, 0);

    kitty(&mut term, "a=t,t=d,f=100", PNG);
    let once = term.kitty_used_memory();
    kitty(&mut term, "a=t,t=d,f=100", PNG);
    kitty(&mut term, "a=t,t=d,f=100", PNG);

    assert_eq!(once, PNG_BYTES);
    assert_eq!(term.kitty_used_memory(), once);
}

#[test]
fn deleting_an_animation_takes_off_what_it_added_and_nothing_else() {
    let mut term = TestTerm::new(5, 40, 0);
    kitty(&mut term, "a=t,t=d,f=100,i=2", PNG);
    let other = term.kitty_used_memory();
    kitty(&mut term, "a=t,t=d,f=100,i=1", PNG);
    // Two more frames: the image is three times as large as it was.
    kitty(&mut term, "a=f,t=d,f=100,i=1", PNG);
    kitty(&mut term, "a=f,t=d,f=100,i=1", PNG);
    assert_eq!(term.kitty_used_memory(), other + 3 * PNG_BYTES);

    kitty(&mut term, "a=d,d=I,i=1", "");

    assert_eq!(term.kitty_image_ids(), [2]);
    assert_eq!(term.kitty_used_memory(), other);
}

#[test]
fn frames_are_not_added_past_the_budget() {
    let mut term = TestTerm::new(5, 40, 0);
    term.kitty_set_limits_for_test(3 * PNG_BYTES + 100, usize::MAX, usize::MAX);
    kitty(&mut term, "a=t,t=d,f=100,i=1", PNG);
    kitty(&mut term, "a=f,t=d,f=100,i=1", PNG);
    kitty(&mut term, "a=f,t=d,f=100,i=1", PNG);
    assert_eq!(term.kitty_used_memory(), 3 * PNG_BYTES);

    // A fourth frame does not fit.
    kitty(&mut term, "a=f,t=d,f=100,i=1", PNG);

    assert_eq!(term.kitty_used_memory(), 3 * PNG_BYTES);
}

#[test]
fn deleting_the_frames_gives_their_memory_back() {
    let mut term = TestTerm::new(5, 40, 0);
    kitty(&mut term, "a=t,t=d,f=100,i=1", PNG);
    kitty(&mut term, "a=f,t=d,f=100,i=1", PNG);
    kitty(&mut term, "a=f,t=d,f=100,i=1", PNG);
    assert_eq!(term.kitty_used_memory(), 3 * PNG_BYTES);

    kitty(&mut term, "a=d,d=f", "");

    assert_eq!(term.kitty_used_memory(), PNG_BYTES);
    assert_eq!(term.kitty_image_ids(), [1]);
}

#[test]
fn a_transmission_that_fails_leaves_no_number_behind() {
    let mut term = TestTerm::new(5, 40, 0);

    // Not a PNG.
    kitty(&mut term, "a=t,t=d,f=100,I=5", "AAAAAAAA");
    assert_eq!(term.kitty_id_for_number(5), None);
    assert_eq!(term.kitty_image_ids(), Vec::<u32>::new());

    kitty(&mut term, "a=t,t=d,f=100,I=5", PNG);
    let id = term
        .kitty_id_for_number(5)
        .expect("the image has its number now");
    assert_eq!(term.kitty_image_ids(), [id]);
}

#[test]
fn chunks_that_do_not_stop_are_let_go_of_at_the_limit() {
    let mut term = TestTerm::new(5, 40, 0);
    term.kitty_set_limits_for_test(usize::MAX, 64 * 1024, usize::MAX);
    let chunk = "A".repeat(8192);

    for _ in 0..8 {
        kitty(&mut term, "a=t,t=d,f=32,s=1,v=1,m=1", &chunk);
    }
    assert_eq!(term.kitty_accumulated_bytes(), 8 * 8192);
    kitty(&mut term, "a=t,t=d,f=32,s=1,v=1,m=1", &chunk);

    assert_eq!(term.kitty_accumulated_bytes(), 0);
    assert_eq!(term.kitty_accumulated_chunks(), 0);
}

#[test]
fn too_many_chunks_are_let_go_of() {
    let mut term = TestTerm::new(5, 40, 0);
    term.kitty_set_limits_for_test(usize::MAX, usize::MAX, 100);

    for _ in 0..101 {
        kitty(&mut term, "a=t,t=d,f=32,s=1,v=1,m=1", "");
    }

    assert_eq!(term.kitty_accumulated_chunks(), 0);
}

#[test]
fn a_transmission_in_chunks_that_ends_in_time_is_made() {
    let mut term = TestTerm::new(5, 40, 0);
    term.kitty_set_limits_for_test(usize::MAX, 64 * 1024, usize::MAX);
    let half = PNG.len() / 8 * 4;

    kitty(&mut term, "a=t,t=d,f=100,i=1,m=1", &PNG[..half]);
    assert_eq!(term.kitty_accumulated_chunks(), 1);
    kitty(&mut term, "m=0", &PNG[half..]);

    assert_eq!(term.kitty_accumulated_bytes(), 0);
    assert_eq!(term.kitty_image_ids(), [1]);
}

#[test]
fn compressed_data_is_not_inflated_beyond_what_the_image_says() {
    let mut term = TestTerm::new(5, 40, 0);
    // 2x2 RGBA is 16 bytes; this inflates to 20 MB.
    let bomb = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; 20_000_000], 6);
    assert!(bomb.len() < 100_000);

    kitty(&mut term, "a=t,t=d,f=32,s=2,v=2,o=z,i=1", &b64(&bomb));

    assert_eq!(term.kitty_image_ids(), Vec::<u32>::new());

    // What fits is made.
    let fine = miniz_oxide::deflate::compress_to_vec_zlib(&[255u8; 16], 6);
    kitty(&mut term, "a=t,t=d,f=32,s=2,v=2,o=z,i=1", &b64(&fine));
    assert_eq!(term.kitty_image_ids(), [1]);
    assert_eq!(term.kitty_used_memory(), 16);
}

/// Places of two images: 1 at column 0, row 0 and 2 at column 20, row 3, on a
/// layer of its own, each with a placement id.
fn two_placed_images() -> TestTerm {
    let mut term = TestTerm::new(8, 40, 0);
    place(&mut term, "i=1,p=1", 0, 0);
    place(&mut term, "i=2,p=1,z=-5", 20, 3);
    assert_eq!(term.kitty_placement_count(), 2);
    term
}

#[test]
fn delete_at_a_cell_takes_off_the_placement_that_covers_it() {
    let mut term = two_placed_images();

    // The cells are 1-based.
    kitty(&mut term, "a=d,d=p,x=21,y=4", "");

    assert_eq!(term.kitty_placement_count(), 1);
    assert_eq!(term.kitty_image_ids(), [1, 2], "the data stays");
}

#[test]
fn delete_at_a_cell_in_upper_case_takes_the_data_too() {
    let mut term = two_placed_images();

    kitty(&mut term, "a=d,d=P,x=21,y=4", "");

    assert_eq!(term.kitty_placement_count(), 1);
    assert_eq!(term.kitty_image_ids(), [1]);
    assert_eq!(term.kitty_used_memory(), PNG_BYTES);
}

#[test]
fn delete_at_a_cell_of_a_layer_needs_the_layer_to_match() {
    let mut term = two_placed_images();

    kitty(&mut term, "a=d,d=q,x=21,y=4,z=0", "");
    assert_eq!(term.kitty_placement_count(), 2, "another layer");
    kitty(&mut term, "a=d,d=q,x=21,y=4,z=-5", "");
    assert_eq!(term.kitty_placement_count(), 1);
}

#[test]
fn delete_by_column_and_by_row() {
    let mut term = two_placed_images();
    kitty(&mut term, "a=d,d=x,x=21", "");
    assert_eq!(term.kitty_placement_count(), 1);

    let mut term = two_placed_images();
    kitty(&mut term, "a=d,d=y,y=4", "");
    assert_eq!(term.kitty_placement_count(), 1);
    // The one that is left is the first: nothing covers row 4 of it.
    kitty(&mut term, "a=d,d=y,y=1", "");
    assert_eq!(term.kitty_placement_count(), 0);
}

#[test]
fn delete_by_layer() {
    let mut term = two_placed_images();

    kitty(&mut term, "a=d,d=z,z=-5", "");

    assert_eq!(term.kitty_placement_count(), 1);
}

#[test]
fn delete_at_the_cursor() {
    let mut term = two_placed_images();
    term.cup(20, 3);

    kitty(&mut term, "a=d,d=c", "");

    assert_eq!(term.kitty_placement_count(), 1);
}

#[test]
fn delete_by_image_number_takes_the_image_that_has_it() {
    let mut term = TestTerm::new(5, 40, 0);
    term.cup(0, 0);
    kitty(&mut term, "a=T,t=d,f=100,I=7", PNG);
    assert_eq!(term.kitty_placement_count(), 1);

    kitty(&mut term, "a=d,d=N,I=7", "");

    assert_eq!(term.kitty_placement_count(), 0);
    assert_eq!(term.kitty_image_ids(), Vec::<u32>::new());
}

/// How long a placement that asks for a huge size may take. Only the cells on
/// the screen are filled in, so it is a few milliseconds.
const PLACEMENT_BUDGET: Duration = Duration::from_secs(10);

#[test]
fn an_image_that_asks_for_a_million_columns_and_rows_is_clipped_to_the_screen() {
    let work = std::thread::spawn(|| {
        let mut term = TestTerm::new(5, 20, 0);
        kitty(&mut term, "a=T,t=d,f=100,c=1000000,r=1000000", PNG);
        term.print(b"ok");
        (term.screen().scrollback_rows(), term.cursor_pos().y)
    });
    let deadline = Instant::now() + PLACEMENT_BUDGET;
    while !work.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        work.is_finished(),
        "the placement stepped through the cells it asked for"
    );

    let (scrollback, _) = work.join().unwrap();
    // The screen scrolls by at most its own height, not a million rows.
    assert!(scrollback <= 5, "{scrollback} rows scrolled");
}

#[test]
fn an_image_that_asks_for_a_size_beyond_u32_does_not_overflow() {
    let work = std::thread::spawn(|| {
        let mut term = TestTerm::new(5, 20, 0);
        kitty(&mut term, "a=T,t=d,f=100,c=4000000000,r=4000000000", PNG);
        term.print(b"ok");
    });
    let deadline = Instant::now() + PLACEMENT_BUDGET;
    while !work.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(work.is_finished());
    work.join().unwrap();
}
