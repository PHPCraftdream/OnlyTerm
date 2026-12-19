//! Synthetic paste texts and what the receiver must end up with.
//!
//! The expected drafts are literals, not computed by the code under test.
//! None of these texts is a command for a shell.

pub struct Fixture {
    pub id: &'static str,
    /// What is handed to the terminal model's paste (after the clipboard's
    /// own CRLF -> LF step, which the GUI does before the model sees it).
    pub text: &'static str,
    /// What the receiver's editor must hold afterwards.
    pub draft: &'static str,
}

pub const FIXTURES: &[Fixture] = &[
    Fixture {
        id: "abc",
        text: "abc",
        draft: "abc",
    },
    Fixture {
        id: "three-lines",
        text: "ABC\nDEF\nGHI",
        draft: "ABC\nDEF\nGHI",
    },
    Fixture {
        id: "ragged-lines",
        text: "AAA\nBBBBBBBBBB\nCCCCCCCCCCCCCCCCCCCC",
        draft: "AAA\nBBBBBBBBBB\nCCCCCCCCCCCCCCCCCCCC",
    },
    Fixture {
        id: "tab-and-blank-line",
        text: "a\tb\n\nc",
        draft: "a\tb\n\nc",
    },
    Fixture {
        id: "cyrillic",
        text: "Привет\nмир",
        draft: "Привет\nмир",
    },
    Fixture {
        id: "cjk-and-emoji",
        text: "界 🦀\nz",
        draft: "界 🦀\nz",
    },
];

pub fn find(id: &str) -> Option<&'static Fixture> {
    FIXTURES.iter().find(|f| f.id == id)
}
