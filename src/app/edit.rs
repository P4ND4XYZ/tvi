use std::{ops::Range, sync::Arc};

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use super::register::Register;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InsertKind {
    Before,
    After,
    FirstNonblank,
    LineEnd,
    OpenBelow,
    OpenAbove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaretMotion {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineDelete {
    Whole,
    ToEnd,
}

#[derive(Clone)]
struct State {
    text: Arc<String>,
    caret: usize,
}

/// Owns source bytes only. Rendered selections and ownership of Markdown syntax
/// are resolved by the caller; all carets are byte offsets at grapheme boundaries.
pub(crate) struct EditBuffer {
    current: State,
    saved: Arc<String>,
    undo: Vec<State>,
    insert_start: Option<State>,
    // A typed scalar can join the existing suffix into one grapheme. Keep
    // typing before that suffix while the visible caret stays at a boundary.
    insert_at: Option<usize>,
    preferred_newline: &'static str,
    vertical_column: Option<usize>,
}

impl EditBuffer {
    pub(crate) fn new(text: Arc<String>) -> Self {
        let preferred_newline = if text.find('\n').is_some_and(|i| text[..i].ends_with('\r')) {
            "\r\n"
        } else {
            "\n"
        };
        Self {
            current: State {
                text: text.clone(),
                caret: 0,
            },
            saved: text,
            undo: Vec::new(),
            insert_start: None,
            insert_at: None,
            preferred_newline,
            vertical_column: None,
        }
    }

    pub(crate) fn shared_text(&self) -> &Arc<String> {
        &self.current.text
    }

    pub(crate) fn caret(&self) -> usize {
        self.current.caret
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.current.text != self.saved
    }

    pub(crate) fn saved_text(&self) -> &str {
        &self.saved
    }

    /// Call only after the current bytes have been successfully saved.
    pub(crate) fn mark_saved(&mut self) {
        self.saved = self.current.text.clone();
    }

    /// Call only with bytes from a successful reload.
    pub(crate) fn reset_after_reload(&mut self, text: Arc<String>) {
        *self = Self::new(text);
    }

    /// Start one insert transaction at a source grapheme start (or EOF).
    /// Returns false for invalid offsets or if an insert is already active.
    pub(crate) fn begin_insert(&mut self, at: usize, kind: InsertKind) -> bool {
        if self.insert_start.is_some() || !is_boundary(self.shared_text(), at) {
            return false;
        }
        self.current.caret = at;
        self.insert_start = Some(self.current.clone());
        self.vertical_column = None;

        let line = Line::at(self.shared_text(), at);
        let newline = self.newline(&line);
        self.current.caret = match kind {
            InsertKind::Before => at,
            InsertKind::After if at < line.end => next_boundary(self.shared_text(), at),
            InsertKind::After => at,
            InsertKind::FirstNonblank => {
                let body = &self.shared_text()[line.start..line.end];
                line.start
                    + body
                        .grapheme_indices(true)
                        .find(|(_, g)| !g.chars().next().is_some_and(char::is_whitespace))
                        .map_or(body.len(), |(i, _)| i)
            }
            InsertKind::LineEnd => line.end,
            InsertKind::OpenAbove => {
                self.replace(line.start..line.start, newline, line.start);
                self.caret()
            }
            InsertKind::OpenBelow if line.end < line.next => {
                self.replace(line.next..line.next, newline, line.next);
                self.caret()
            }
            InsertKind::OpenBelow => {
                self.replace(line.end..line.end, newline, line.end + newline.len());
                self.caret()
            }
        };
        true
    }

    /// End the transaction. A net no-op does not create an undo entry.
    pub(crate) fn finish_insert(&mut self) -> bool {
        let Some(before) = self.insert_start.take() else {
            return false;
        };
        self.insert_at = None;
        if before.text == self.current.text {
            return false;
        }
        self.undo.push(before);
        true
    }

    pub(crate) fn insert_char(&mut self, ch: char) -> bool {
        if self.insert_start.is_none() || (ch.is_control() && ch != '\t') {
            return false;
        }
        self.insert(ch.encode_utf8(&mut [0; 4]));
        true
    }

    pub(crate) fn enter(&mut self) -> bool {
        if self.insert_start.is_none() {
            return false;
        }
        self.insert(self.newline(&Line::at(self.shared_text(), self.caret())));
        true
    }

    pub(crate) fn backspace(&mut self) -> bool {
        let at = self.caret();
        if self.insert_start.is_none() || at == 0 {
            return false;
        }
        let start = prev_boundary(self.shared_text(), at);
        self.replace(start..at, "", start);
        true
    }

    /// Move the insertion caret by source graphemes or source lines.
    /// Consecutive vertical moves retain their preferred grapheme column.
    pub(crate) fn move_caret(&mut self, motion: CaretMotion) -> bool {
        if self.insert_start.is_none() {
            return false;
        }
        self.insert_at = None;
        let at = self.caret();
        let text = &*self.current.text;
        let to = match motion {
            CaretMotion::Left => prev_boundary(text, at),
            CaretMotion::Right => next_boundary(text, at),
            CaretMotion::LineStart => Line::at(text, at).start,
            CaretMotion::LineEnd => Line::at(text, at).end,
            CaretMotion::Up | CaretMotion::Down => {
                let line = Line::at(text, at);
                let column = *self
                    .vertical_column
                    .get_or_insert_with(|| text[line.start..at].graphemes(true).count());
                let target = match motion {
                    CaretMotion::Up if line.start > 0 => Line::at(text, line.start - 1),
                    CaretMotion::Down if line.end < line.next => Line::at(text, line.next),
                    _ => return false,
                };
                self.current.caret = text[target.start..target.end]
                    .grapheme_indices(true)
                    .nth(column)
                    .map_or(target.end, |(i, _)| target.start + i);
                return self.caret() != at;
            }
        };
        self.vertical_column = None;
        self.current.caret = to;
        to != at
    }

    /// Normal-mode x for one source grapheme. Does not delete a line break.
    /// For a rendered cell without a one-to-one mapping, use resolved ranges.
    pub(crate) fn delete_grapheme(&mut self, at: usize) -> Option<String> {
        let text = self.shared_text();
        if at >= text.len() || !is_boundary(text, at) {
            return None;
        }
        let end = next_boundary(text, at);
        if matches!(&text[at..end], "\n" | "\r\n") {
            return None;
        }
        self.delete_ranges(at, std::slice::from_ref(&(at..end)))
    }

    /// Borrow the original bytes of the physical line targeted by dd.
    pub(super) fn line_text(&self, target: Range<usize>) -> Option<&str> {
        let text = self.shared_text();
        let line = Line::for_target(text, &target, true)?;
        text.get(line.start..line.next)
            .filter(|text| !text.is_empty())
    }

    /// Delete a source line or its suffix, using the source span of the cursor.
    pub(crate) fn delete_line(&mut self, target: Range<usize>, kind: LineDelete) -> Option<String> {
        let text = self.shared_text();
        let at = target.start;
        let line = Line::for_target(text, &target, kind == LineDelete::Whole)?;
        let (at, range) = match kind {
            LineDelete::Whole => {
                // Like a VISUAL line deletion, the line itself is still a
                // valid target when the cursor does not start at a grapheme.
                let at = if is_boundary(text, at) {
                    at
                } else {
                    line.start
                };
                (at, line.start..line.next)
            }
            LineDelete::ToEnd if target.end <= line.end => (at, at..line.end),
            LineDelete::ToEnd => return None,
        };
        self.delete_ranges(at, std::slice::from_ref(&range))
    }

    /// Delete exactly the union of the given source ranges in one undo step.
    /// Reject the entire edit if any endpoint is invalid. Sort and merge
    /// overlaps without filling gaps between ranges (e.g. Markdown delimiters).
    /// On success, return the removed bytes in source order. Undo restores the caret to at.
    pub(crate) fn delete_ranges(&mut self, at: usize, ranges: &[Range<usize>]) -> Option<String> {
        let text = self.shared_text();
        if self.insert_start.is_some()
            || !is_boundary(text, at)
            || ranges.iter().any(|r| {
                r.start > r.end || !is_boundary(text, r.start) || !is_boundary(text, r.end)
            })
        {
            return None;
        }

        let mut ranges: Vec<_> = ranges.iter().filter(|r| !r.is_empty()).cloned().collect();
        ranges.sort_unstable_by_key(|r| r.start);
        let mut merged: Vec<Range<usize>> = Vec::new();
        for r in ranges {
            if let Some(last) = merged.last_mut()
                && r.start <= last.end
            {
                last.end = last.end.max(r.end);
            } else {
                merged.push(r);
            }
        }
        let start = merged.first()?.start;
        let removed = merged.iter().map(|range| &text[range.clone()]).collect();
        self.current.caret = at;
        self.undo.push(self.current.clone());
        let text = Arc::make_mut(&mut self.current.text);
        for r in merged.into_iter().rev() {
            text.replace_range(r, "");
        }
        self.current.caret = boundary_at_or_before(text, start);
        self.vertical_column = None;
        Some(removed)
    }

    /// Insert at a resolved source target, in one normal-mode undo transaction.
    pub(super) fn put(&mut self, target: Option<Range<usize>>, register: &Register) -> bool {
        let text = self.shared_text();
        let payload = register.text();
        if self.insert_start.is_some() || payload.is_empty() {
            return false;
        }
        let (undo_at, at, prefix, suffix) = if text.is_empty() {
            (0, 0, "", "")
        } else {
            let Some(target) = target else {
                return false;
            };
            let Some(line) = Line::for_target(text, &target, true) else {
                return false;
            };
            let undo_at = boundary_at_or_before(text, target.start);
            match register {
                Register::Character(_)
                    if target.end <= line.end
                        && is_boundary(text, target.start)
                        && is_boundary(text, target.end) =>
                {
                    (undo_at, target.end, "", "")
                }
                Register::Character(_) => return false,
                Register::Line(_) => {
                    let newline = self.newline(&line);
                    let prefix = if line.end == line.next { newline } else { "" };
                    let suffix = if line.next < text.len() && !payload.ends_with('\n') {
                        newline
                    } else {
                        ""
                    };
                    (undo_at, line.next, prefix, suffix)
                }
            }
        };

        let mut inserted = String::with_capacity(prefix.len() + payload.len() + suffix.len());
        inserted.push_str(prefix);
        inserted.push_str(payload);
        inserted.push_str(suffix);
        self.current.caret = undo_at;
        self.undo.push(self.current.clone());
        let text = Arc::make_mut(&mut self.current.text);
        text.insert_str(at, &inserted);
        self.current.caret = boundary_at_or_before(text, at + prefix.len() + put_cursor(register));
        self.vertical_column = None;
        true
    }

    pub(crate) fn undo(&mut self) -> bool {
        if self.insert_start.is_some() {
            return false;
        }
        let Some(before) = self.undo.pop() else {
            return false;
        };
        self.current = before;
        self.vertical_column = None;
        true
    }

    fn insert(&mut self, text: &str) {
        let at = self.insert_at.unwrap_or_else(|| self.caret());
        let end = at + text.len();
        self.replace(at..at, text, end);
        self.insert_at = (self.caret() != end).then_some(end);
    }

    fn replace(&mut self, range: Range<usize>, replacement: &str, at: usize) {
        let text = Arc::make_mut(&mut self.current.text);
        text.replace_range(range, replacement);
        // The replacement may join adjacent clusters across the edit seam.
        self.current.caret = if replacement.is_empty() {
            boundary_at_or_before(text, at)
        } else if is_boundary(text, at) {
            at
        } else {
            next_boundary(text, at)
        };
        self.insert_at = None;
        self.vertical_column = None;
    }

    fn newline(&self, line: &Line) -> &'static str {
        match &self.shared_text()[line.end..line.next] {
            "\r\n" => "\r\n",
            "\n" => "\n",
            _ => self.preferred_newline,
        }
    }
}

struct Line {
    start: usize,
    end: usize,
    next: usize,
}

impl Line {
    fn for_target(text: &str, target: &Range<usize>, allow_empty: bool) -> Option<Self> {
        let at = target.start;
        if at > target.end || !text.is_char_boundary(at) || !text.is_char_boundary(target.end) {
            return None;
        }
        let line = Self::at(text, at);
        if target.is_empty()
            && !(allow_empty && at == line.start && at == line.end && at < line.next)
        {
            return None;
        }
        Some(line)
    }

    fn at(text: &str, at: usize) -> Self {
        let bytes = text.as_bytes();
        let start = bytes[..at]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let Some(lf) = bytes[at..].iter().position(|&b| b == b'\n') else {
            return Self {
                start,
                end: bytes.len(),
                next: bytes.len(),
            };
        };
        let lf = at + lf;
        let end = lf - usize::from(lf > start && bytes[lf - 1] == b'\r');
        Self {
            start,
            end,
            next: lf + 1,
        }
    }
}

fn put_cursor(register: &Register) -> usize {
    let text = register.text();
    match register {
        Register::Line(_) => text[..Line::at(text, 0).end]
            .grapheme_indices(true)
            .find(|(_, g)| !g.starts_with(char::is_whitespace))
            .map_or(0, |(offset, _)| offset),
        Register::Character(_) if !text.contains('\n') => text
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(offset, _)| offset),
        Register::Character(_) => 0,
    }
}

fn is_boundary(text: &str, at: usize) -> bool {
    text.is_char_boundary(at)
        && GraphemeCursor::new(at, text.len(), true).is_boundary(text, 0) == Ok(true)
}

fn prev_boundary(text: &str, at: usize) -> usize {
    GraphemeCursor::new(at, text.len(), true)
        .prev_boundary(text, 0)
        .expect("entire source supplied")
        .unwrap_or(0)
}

fn next_boundary(text: &str, at: usize) -> usize {
    GraphemeCursor::new(at, text.len(), true)
        .next_boundary(text, 0)
        .expect("entire source supplied")
        .unwrap_or(text.len())
}

fn boundary_at_or_before(text: &str, at: usize) -> usize {
    if is_boundary(text, at) {
        at
    } else {
        prev_boundary(text, at)
    }
}

#[cfg(test)]
mod tests {
    use super::Register;
    use super::{CaretMotion, EditBuffer, InsertKind, LineDelete};
    use std::sync::Arc;

    fn buffer(text: &str) -> EditBuffer {
        EditBuffer::new(Arc::new(text.to_owned()))
    }

    fn assert_state(edit: &EditBuffer, text: &str, caret: usize) {
        assert_eq!(edit.shared_text().as_str(), text);
        assert_eq!(edit.caret(), caret);
    }

    #[test]
    fn insert_positions_follow_source_graphemes_and_line_edges() {
        let source = "\t か\u{3099}👩‍💻 \r\n次";
        for (at, kind, expected) in [
            (2, InsertKind::Before, 2),
            (2, InsertKind::After, 8),
            (8, InsertKind::After, 19),
            (8, InsertKind::FirstNonblank, 2),
            (2, InsertKind::LineEnd, 20),
            (20, InsertKind::After, 20),
            (25, InsertKind::After, 25),
        ] {
            let mut edit = buffer(source);
            assert!(edit.begin_insert(at, kind));
            assert_state(&edit, source, expected);
            assert!(edit.insert_char('X'));
            let mut expected_text = source.to_owned();
            expected_text.insert(expected, 'X');
            assert_state(&edit, &expected_text, expected + 1);
            assert!(edit.finish_insert());
            assert!(edit.undo());
            assert_state(&edit, source, at);
        }
    }

    #[test]
    fn open_above_and_below_keep_source_line_ending() {
        for (source, at, kind, opened, caret, typed) in [
            (
                "one\ntwo\n",
                5,
                InsertKind::OpenAbove,
                "one\n\ntwo\n",
                4,
                "one\nX\ntwo\n",
            ),
            (
                "one\r\ntwo\r\n",
                1,
                InsertKind::OpenBelow,
                "one\r\n\r\ntwo\r\n",
                5,
                "one\r\nX\r\ntwo\r\n",
            ),
            (
                "one\r\ntwo",
                7,
                InsertKind::OpenBelow,
                "one\r\ntwo\r\n",
                10,
                "one\r\ntwo\r\nX",
            ),
            ("one\n", 0, InsertKind::OpenBelow, "one\n\n", 4, "one\nX\n"),
        ] {
            let mut edit = buffer(source);
            assert!(edit.begin_insert(at, kind));
            assert_state(&edit, opened, caret);
            assert!(edit.insert_char('X'));
            assert_state(&edit, typed, caret + 1);
            assert!(edit.finish_insert());
            assert!(edit.undo());
            assert_state(&edit, source, at);
            assert!(!edit.undo());
        }
    }

    #[test]
    fn an_opened_empty_line_alone_is_an_edit() {
        let mut edit = buffer("a");
        assert!(edit.begin_insert(0, InsertKind::OpenBelow));
        assert!(edit.finish_insert());
        assert_state(&edit, "a\n", 2);
        assert!(edit.undo());
        assert_state(&edit, "a", 0);
    }

    #[test]
    fn empty_source_accepts_plain_insert_and_rejects_empty_deletes() {
        let mut edit = buffer("");
        assert!(edit.delete_grapheme(0).is_none());
        assert!(edit.delete_ranges(0, &[]).is_none());
        assert!(edit.begin_insert(0, InsertKind::Before));
        assert!(!edit.backspace());
        assert!(!edit.insert_char('\n'));
        assert!(edit.insert_char('猫'));
        assert_state(&edit, "猫", 3);
        assert!(edit.finish_insert());
        assert!(edit.undo());
        assert_state(&edit, "", 0);
    }

    #[test]
    fn enter_and_backspace_treat_crlf_as_one_separator() {
        let mut edit = buffer("a\r\nb\r\n");
        assert!(edit.begin_insert(1, InsertKind::LineEnd));
        assert!(edit.enter());
        assert_state(&edit, "a\r\n\r\nb\r\n", 3);
        assert!(edit.backspace());
        assert_state(&edit, "a\r\nb\r\n", 1);
        assert!(!edit.finish_insert());
        assert!(!edit.undo());
    }

    #[test]
    fn an_unterminated_line_keeps_the_original_style_after_delete_all() {
        let mut edit = buffer("a\r\n");
        assert!(
            edit.delete_ranges(0, std::slice::from_ref(&(0..3)))
                .is_some()
        );
        assert!(edit.begin_insert(0, InsertKind::Before));
        assert!(edit.enter());
        assert_state(&edit, "\r\n", 2);
    }

    #[test]
    fn insertion_and_backspace_snap_at_joined_unicode_clusters() {
        let mut edit = buffer("👩💻");
        assert!(edit.begin_insert(4, InsertKind::Before));
        assert!(edit.insert_char('\u{200d}'));
        assert_state(&edit, "👩‍💻", 11);
        assert!(edit.backspace());
        assert_state(&edit, "", 0);
        assert!(edit.finish_insert());
        assert!(edit.undo());
        assert_state(&edit, "👩💻", 4);

        let mut edit = buffer("か");
        assert!(edit.begin_insert(3, InsertKind::Before));
        assert!(edit.insert_char('\u{3099}'));
        assert_state(&edit, "か\u{3099}", 6);
        assert!(edit.backspace());
        assert_state(&edit, "", 0);
    }

    #[test]
    fn sequential_zwj_input_stays_before_the_existing_emoji() {
        let mut edit = buffer("💻");
        assert!(edit.begin_insert(0, InsertKind::Before));
        assert!(edit.insert_char('👩'));
        assert!(edit.insert_char('\u{200d}'));
        assert_state(&edit, "👩‍💻", 11);
        assert!(edit.insert_char('🔬'));
        assert_state(&edit, "👩‍🔬💻", 11);
        assert!(edit.finish_insert());
        assert!(edit.undo());
        assert_state(&edit, "💻", 0);
        assert!(!edit.undo());
    }

    #[test]
    fn sequential_regional_indicators_stay_before_the_existing_flag() {
        let mut edit = buffer("🇯🇵");
        assert!(edit.begin_insert(0, InsertKind::Before));
        assert!(edit.insert_char('🇺'));
        assert_state(&edit, "🇺🇯🇵", 8);
        assert!(edit.insert_char('🇸'));
        assert_state(&edit, "🇺🇸🇯🇵", 8);
        assert!(edit.finish_insert());
        assert!(edit.undo());
        assert_state(&edit, "🇯🇵", 0);
    }

    #[test]
    fn moving_after_a_join_carries_input_to_the_new_grapheme_boundary() {
        let mut edit = buffer("💻");
        assert!(edit.begin_insert(0, InsertKind::Before));
        assert!(edit.insert_char('👩'));
        assert!(edit.insert_char('\u{200d}'));
        assert!(edit.move_caret(CaretMotion::Left));
        assert_state(&edit, "👩‍💻", 0);
        assert!(edit.insert_char('X'));
        assert_state(&edit, "X👩‍💻", 1);
    }

    #[test]
    fn moving_the_caret_uses_grapheme_columns_with_short_lines_and_eof() {
        let mut edit = buffer("か\u{3099}👩‍💻x\r\n短\n123\n");
        assert!(edit.begin_insert(17, InsertKind::Before));
        for (motion, to) in [
            (CaretMotion::Down, 23),
            (CaretMotion::Down, 26),
            (CaretMotion::Down, 28),
            (CaretMotion::Up, 26),
            (CaretMotion::Left, 25),
            (CaretMotion::Up, 23),
            (CaretMotion::LineStart, 20),
            (CaretMotion::Left, 18),
            (CaretMotion::LineEnd, 18),
            (CaretMotion::Right, 20),
        ] {
            assert_eq!(edit.move_caret(motion), motion != CaretMotion::LineEnd);
            assert_eq!(edit.caret(), to, "{motion:?}");
        }
        assert!(!edit.finish_insert());
        assert!(!edit.undo());
    }

    #[test]
    fn delete_grapheme_skips_line_break_and_eof_and_undo_restores_caret() {
        let mut edit = buffer("か\u{3099}👩‍💻\r\n");
        assert!(edit.delete_grapheme(17).is_none());
        assert!(edit.delete_grapheme(19).is_none());
        assert!(edit.delete_grapheme(6).is_some());
        assert_state(&edit, "か\u{3099}\r\n", 6);
        assert!(edit.delete_grapheme(0).is_some());
        assert_state(&edit, "\r\n", 0);
        assert!(edit.undo());
        assert_state(&edit, "か\u{3099}\r\n", 0);
        assert!(edit.undo());
        assert_state(&edit, "か\u{3099}👩‍💻\r\n", 6);
        assert!(!edit.undo());
    }

    #[test]
    fn line_deletes_preserve_or_remove_the_existing_line_ending() {
        for ending in ["\n", "\r\n"] {
            let source = format!("h{ending}aか\u{3099}👩‍💻{ending}tail");
            let start = 1 + ending.len();
            let at = start + 1;
            for (kind, expected, caret) in [
                (LineDelete::Whole, format!("h{ending}tail"), start),
                (LineDelete::ToEnd, format!("h{ending}a{ending}tail"), at),
            ] {
                let mut edit = buffer(&source);
                assert!(
                    edit.delete_line(at..at + "か\u{3099}".len(), kind)
                        .is_some()
                );
                assert_state(&edit, &expected, caret);
                assert!(edit.undo());
                assert_state(&edit, &source, at);
                assert!(!edit.undo());
            }
        }
    }

    #[test]
    fn whole_line_delete_accepts_a_zero_length_target_only_on_real_empty_lines() {
        for ending in ["\n", "\r\n"] {
            let source = format!("あ{ending}{ending}B{ending}");
            let at = "あ".len() + ending.len();
            let mut edit = buffer(&source);
            for invalid in [
                0,
                1,
                "あ".len(),
                at + ending.len(),
                source.len(),
                source.len() + 1,
            ] {
                assert!(
                    edit.delete_line(invalid..invalid, LineDelete::Whole)
                        .is_none()
                );
            }
            if ending == "\r\n" {
                assert!(
                    edit.delete_line(at + 1..at + 1, LineDelete::Whole)
                        .is_none()
                );
            }
            assert!(edit.delete_line(at + 1..at, LineDelete::Whole).is_none());
            assert!(edit.delete_line(at..at, LineDelete::ToEnd).is_none());
            assert_state(&edit, &source, 0);
            assert!(!edit.undo());
            assert!(edit.delete_line(at..at, LineDelete::Whole).is_some());
            assert_state(&edit, &format!("あ{ending}B{ending}"), at);
            assert!(edit.undo());
            assert_state(&edit, &source, at);
            assert!(!edit.undo());
        }
        assert!(buffer("").delete_line(0..0, LineDelete::Whole).is_none());
    }

    #[test]
    fn line_deletes_do_not_consume_the_preceding_line_ending_at_eof() {
        for (kind, expected) in [(LineDelete::Whole, "h\r\n"), (LineDelete::ToEnd, "h\r\na")] {
            let mut edit = buffer("h\r\nab");
            assert!(edit.delete_line(4..5, kind).is_some());
            assert_eq!(edit.shared_text().as_str(), expected);
        }
    }

    #[test]
    fn delete_to_line_end_refuses_to_start_inside_a_grapheme_or_at_a_line_break() {
        let source = "か\u{3099}\r\nlast";
        let mut edit = buffer(source);
        for target in [3..6, 6..8, 6..6] {
            assert!(edit.delete_line(target, LineDelete::ToEnd).is_none());
            assert_state(&edit, source, 0);
        }
        assert!(!edit.undo());
    }

    #[test]
    fn disjoint_and_overlapping_ranges_delete_only_owned_source_bytes() {
        let source = "**猫a**と[犬](link)\r\n";
        let mut edit = buffer(source);
        assert_eq!(
            edit.delete_ranges(12, &[12..15, 5..6, 2..6, 12..15])
                .as_deref(),
            Some("猫a犬")
        );
        assert_state(&edit, "****と[](link)\r\n", 2);
        assert!(edit.undo());
        assert_state(&edit, source, 12);
        assert!(!edit.undo());
    }

    #[test]
    fn invalid_offsets_reject_whole_edits_instead_of_expanding_ranges() {
        let source = "か\u{3099}\r\na";
        let mut edit = buffer(source);
        for invalid in [1, 3, 7, 10] {
            assert!(!edit.begin_insert(invalid, InsertKind::Before));
            assert!(edit.delete_grapheme(invalid).is_none());
            assert!(edit.delete_ranges(0, &[8..9, 0..invalid]).is_none());
            assert_state(&edit, source, 0);
        }
        assert!(!edit.undo());
        assert!(
            edit.delete_ranges(8, std::slice::from_ref(&(6..8)))
                .is_some()
        );
        assert_state(&edit, "か\u{3099}a", 6);
    }

    #[test]
    fn deleting_across_a_new_grapheme_seam_moves_caret_to_its_start() {
        let mut edit = buffer("か\n\u{3099}");
        assert!(
            edit.delete_ranges(3, std::slice::from_ref(&(3..4)))
                .is_some()
        );
        assert_state(&edit, "か\u{3099}", 0);
        assert!(edit.undo());
        assert_state(&edit, "か\n\u{3099}", 3);
    }

    #[test]
    fn linewise_put_only_synthesizes_necessary_destination_separators() {
        for (source, target, payload, expected, caret) in [
            (
                "a\r\nb\nc",
                0..1,
                "  x\ny\r\nz",
                "a\r\n  x\ny\r\nz\r\nb\nc",
                5,
            ),
            ("a\r\nb\nc", 3..4, "x\r\ny", "a\r\nb\nx\r\ny\nc", 5),
            ("a\r\nb\nc", 5..6, "z\n", "a\r\nb\nc\r\nz\n", 8),
            ("", 0..0, "\r\nx", "\r\nx", 0),
            ("\r\n", 0..0, " \t", "\r\n \t", 2),
        ] {
            let mut edit = buffer(source);
            let before = target.start;
            assert!(edit.put(Some(target), &Register::Line(payload.into())));
            assert_state(&edit, expected, caret);
            assert!(edit.undo());
            assert_state(&edit, source, before);
            assert!(!edit.undo());
        }
    }

    #[test]
    fn characterwise_put_preserves_multiline_bytes_and_normalizes_a_joined_grapheme() {
        for (source, target, payload, expected, caret) in [
            ("ab", Some(0..1), "字\r\ne\u{301}", "a字\r\ne\u{301}b", 1),
            ("\r\nb", Some(0..0), "界", "界\r\nb", 0),
            ("", None, "e\u{301}界", "e\u{301}界", 3),
            ("ab", Some(0..1), "\u{301}", "a\u{301}b", 0),
        ] {
            let mut edit = buffer(source);
            let before = target.as_ref().map_or(0, |target| target.start);
            assert!(edit.put(target, &Register::Character(payload.into())));
            assert_state(&edit, expected, caret);
            assert!(edit.undo());
            assert_state(&edit, source, before);
            assert!(!edit.undo());
        }
    }

    #[test]
    fn dirty_state_compares_contents_and_save_preserves_undo() {
        let original = Arc::new("a".to_owned());
        let mut edit = EditBuffer::new(original.clone());
        assert!(Arc::ptr_eq(edit.shared_text(), &original));
        assert!(!edit.is_dirty());

        assert!(edit.begin_insert(0, InsertKind::After));
        assert!(edit.insert_char('b'));
        assert!(edit.is_dirty());
        assert!(edit.finish_insert());
        edit.mark_saved();
        assert!(!edit.is_dirty());
        assert!(edit.delete_grapheme(1).is_some());
        assert!(edit.is_dirty());
        assert!(edit.undo());
        assert!(!edit.is_dirty());
        assert!(edit.undo());
        assert!(edit.is_dirty());

        assert!(edit.begin_insert(0, InsertKind::After));
        assert!(edit.insert_char('b'));
        assert!(edit.finish_insert());
        assert!(!edit.is_dirty());
        assert_eq!(original.as_str(), "a");
    }

    #[test]
    fn reload_replaces_saved_contents_and_clears_history_and_insert_session() {
        let mut edit = buffer("ab");
        assert!(edit.delete_grapheme(0).is_some());
        assert!(edit.begin_insert(0, InsertKind::Before));
        assert!(edit.insert_char('c'));
        let reloaded = Arc::new("external\r\n".to_owned());
        edit.reset_after_reload(reloaded.clone());
        assert_state(&edit, "external\r\n", 0);
        assert!(Arc::ptr_eq(edit.shared_text(), &reloaded));
        assert!(!edit.is_dirty());
        assert!(!edit.finish_insert());
        assert!(!edit.undo());
    }
}
