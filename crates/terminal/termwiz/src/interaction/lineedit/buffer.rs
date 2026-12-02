use unicode_segmentation::GraphemeCursor;

use super::actions::Movement;

#[derive(Default)]
pub struct LineEditBuffer {
    line: String,
    /// byte index into the UTF-8 string data of the insertion
    /// point.  This is NOT the number of graphemes!
    cursor: usize,
}

impl LineEditBuffer {
    pub fn new(line: &str, cursor: usize) -> Self {
        let mut buffer = Self::default();
        buffer.set_line_and_cursor(line, cursor);
        buffer
    }

    pub fn get_line(&self) -> &str {
        &self.line
    }

    pub fn get_cursor(&self) -> usize {
        self.cursor
    }

    pub fn insert_char(&mut self, c: char) {
        self.line.insert(self.cursor, c);
        let mut cursor = GraphemeCursor::new(self.cursor, self.line.len(), false);
        if let Ok(Some(pos)) = cursor.next_boundary(&self.line, 0) {
            self.cursor = pos;
        }
    }

    pub fn insert_text(&mut self, text: &str) {
        self.line.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// The cursor position is the byte index into the line UTF-8 bytes.
    /// Panics: the cursor must be the first byte in a UTF-8 code point
    /// sequence or the end of the provided line.
    pub fn set_line_and_cursor(&mut self, line: &str, cursor: usize) {
        assert!(
            line.is_char_boundary(cursor),
            "cursor {} is not a char boundary of the new line {}",
            cursor,
            line
        );
        self.line = line.to_string();
        self.cursor = cursor;
    }

    pub fn kill_text(&mut self, kill_movement: Movement, move_movement: Movement) {
        let kill_pos = self.eval_movement(kill_movement);
        let new_cursor = self.eval_movement(move_movement);

        let (lower, upper) = if kill_pos < self.cursor {
            (kill_pos, self.cursor)
        } else {
            (self.cursor, kill_pos)
        };

        self.line.replace_range(lower..upper, "");

        // Clamp to the line length, otherwise a kill to end of line
        // command will leave the cursor way off beyond the end of
        // the line.
        self.cursor = new_cursor.min(self.line.len());
    }

    pub fn clear(&mut self) {
        self.line.clear();
        self.cursor = 0;
    }

    pub fn exec_movement(&mut self, movement: Movement) {
        self.cursor = self.eval_movement(movement);
    }

    /// Compute the cursor position after applying movement
    fn eval_movement(&self, movement: Movement) -> usize {
        match movement {
            Movement::BackwardChar(rep) => {
                let mut position = self.cursor;
                for _ in 0..rep {
                    let mut cursor = GraphemeCursor::new(position, self.line.len(), false);
                    if let Ok(Some(pos)) = cursor.prev_boundary(&self.line, 0) {
                        position = pos;
                    } else {
                        break;
                    }
                }
                position
            }
            Movement::BackwardWord(rep) => {
                let char_indices: Vec<(usize, char)> = self.line.char_indices().collect();
                // The character at the cursor; one past the last at the end of the line.
                let mut char_position = char_indices
                    .iter()
                    .position(|(idx, _)| *idx == self.cursor)
                    .unwrap_or(char_indices.len());

                for _ in 0..rep {
                    // Back over the whitespace before the cursor, then over the
                    // word before that.
                    while char_position > 0 && char_indices[char_position - 1].1.is_whitespace() {
                        char_position -= 1;
                    }
                    while char_position > 0 && !char_indices[char_position - 1].1.is_whitespace() {
                        char_position -= 1;
                    }
                }
                char_indices
                    .get(char_position)
                    .map(|(idx, _)| *idx)
                    .unwrap_or_else(|| self.line.len())
            }
            Movement::ForwardWord(rep) => {
                let char_indices: Vec<(usize, char)> = self.line.char_indices().collect();
                if char_indices.is_empty() {
                    return self.cursor;
                }
                let mut char_position = char_indices
                    .iter()
                    .position(|(idx, _)| *idx == self.cursor)
                    .unwrap_or(char_indices.len());

                for _ in 0..rep {
                    // Skip any non-whitespace characters
                    while char_position < char_indices.len()
                        && !char_indices[char_position].1.is_whitespace()
                    {
                        char_position += 1;
                    }

                    // Skip any whitespace characters
                    while char_position < char_indices.len()
                        && char_indices[char_position].1.is_whitespace()
                    {
                        char_position += 1;
                    }

                    // We are now on the start of the next word
                }
                char_indices
                    .get(char_position)
                    .map(|(i, _)| *i)
                    .unwrap_or_else(|| self.line.len())
            }
            Movement::ForwardChar(rep) => {
                let mut position = self.cursor;
                for _ in 0..rep {
                    let mut cursor = GraphemeCursor::new(position, self.line.len(), false);
                    if let Ok(Some(pos)) = cursor.next_boundary(&self.line, 0) {
                        position = pos;
                    } else {
                        break;
                    }
                }
                position
            }
            Movement::StartOfLine => 0,
            // The end of the line is always a boundary: there is nothing to scan. (A
            // grapheme cursor started at `len - 1` panics inside a multibyte character.)
            Movement::EndOfLine => self.line.len(),
            Movement::None => self.cursor,
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn at_end(line: &str) -> LineEditBuffer {
        LineEditBuffer::new(line, line.len())
    }

    fn after_ctrl_w(line: &str, cursor: usize) -> (String, usize) {
        let mut buffer = LineEditBuffer::new(line, cursor);
        buffer.kill_text(Movement::BackwardWord(1), Movement::BackwardWord(1));
        (buffer.get_line().to_string(), buffer.get_cursor())
    }

    #[test]
    fn end_of_line_goes_to_the_end_of_any_text() {
        for line in ["", "abc", "привет", "a\u{1F600}", "e\u{301}", "日本語"] {
            let mut buffer = LineEditBuffer::new(line, 0);
            buffer.exec_movement(Movement::EndOfLine);
            assert_eq!(buffer.get_cursor(), line.len(), "{line:?}");
        }
    }

    #[test]
    fn end_of_line_from_the_middle_goes_to_the_end() {
        let mut buffer = LineEditBuffer::new("привет мир", "привет".len());
        buffer.exec_movement(Movement::EndOfLine);
        assert_eq!(buffer.get_cursor(), "привет мир".len());
    }

    #[test]
    fn kill_to_the_end_of_a_multibyte_line() {
        let mut buffer = LineEditBuffer::new("привет мир", "привет".len());
        buffer.kill_text(Movement::EndOfLine, Movement::None);
        assert_eq!(buffer.get_line(), "привет");
    }

    #[test]
    fn ctrl_w_removes_only_the_last_word() {
        assert_eq!(after_ctrl_w("foo x", 5), ("foo ".to_string(), 4));
        assert_eq!(after_ctrl_w("a b c", 5), ("a b ".to_string(), 4));
        assert_eq!(after_ctrl_w("foo bar", 7), ("foo ".to_string(), 4));
        assert_eq!(after_ctrl_w("word", 4), (String::new(), 0));
    }

    #[test]
    fn ctrl_w_skips_trailing_whitespace_first() {
        assert_eq!(after_ctrl_w("foo bar  ", 9), ("foo ".to_string(), 4));
    }

    #[test]
    fn ctrl_w_from_the_middle_of_a_word_stops_at_its_start() {
        assert_eq!(after_ctrl_w("foo bar", 6), ("foo r".to_string(), 4));
        assert_eq!(after_ctrl_w("foo bar", 4), ("bar".to_string(), 0));
    }

    #[test]
    fn ctrl_w_works_on_text_that_is_not_ascii() {
        let line = "привет мир";
        assert_eq!(
            after_ctrl_w(line, line.len()),
            ("привет ".to_string(), "привет ".len())
        );
    }

    #[test]
    fn ctrl_w_on_an_empty_line_or_at_the_start_does_nothing() {
        assert_eq!(after_ctrl_w("", 0), (String::new(), 0));
        assert_eq!(after_ctrl_w("foo", 0), ("foo".to_string(), 0));
    }

    #[test]
    fn backward_word_repeats() {
        let mut buffer = at_end("one two three");
        buffer.exec_movement(Movement::BackwardWord(2));
        assert_eq!(buffer.get_cursor(), 4);
        buffer.exec_movement(Movement::BackwardWord(5));
        assert_eq!(buffer.get_cursor(), 0);
    }
}
