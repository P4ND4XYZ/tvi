use unicode_script::{Script, UnicodeScript};

use super::CursorCell;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Keyword,
    Han,
    Hiragana,
    Katakana,
    Symbol,
}

fn classify(grapheme: &str, previous: Option<Class>) -> Option<Class> {
    let ch = grapheme.chars().next()?;
    if ch.is_whitespace() {
        return None;
    }
    Some(match ch {
        'ー' | 'ｰ' => match previous {
            Some(Class::Hiragana) => Class::Hiragana,
            _ => Class::Katakana,
        },
        c if c.is_ascii() => {
            if c == '_' || c.is_ascii_alphanumeric() {
                Class::Keyword
            } else {
                Class::Symbol
            }
        }
        c => match c.script() {
            Script::Han => Class::Han,
            Script::Hiragana => Class::Hiragana,
            Script::Katakana => Class::Katakana,
            _ if c.is_alphanumeric() => Class::Keyword,
            _ => Class::Symbol,
        },
    })
}

/// Index into selectable cells in logical text order, not screen-row order:
/// a wrapped table can show parts of two different words on the same row.
#[derive(Default)]
pub(super) struct WordStarts(Vec<usize>);

impl WordStarts {
    pub(super) fn new(cells: &[CursorCell], text: &str) -> Self {
        let mut indices: Vec<_> = (0..cells.len()).collect();
        indices.sort_unstable_by_key(|&i| cells[i].search_start);
        let mut previous = None;
        let mut end = 0;
        indices.retain(|&i| {
            let cell = &cells[i];
            // A gap in the rendered text (e.g. a line break or a table
            // separator) ends the run; a soft wrap creates no byte gap.
            if end != cell.search_start {
                previous = None;
            }
            let class = classify(&text[cell.search_start..cell.search_end], previous);
            let start = class.is_some() && previous != class;
            previous = class;
            end = cell.search_end;
            start
        });
        indices.shrink_to_fit();
        Self(indices)
    }

    pub(super) fn target(
        &self,
        cells: &[CursorCell],
        byte: usize,
        forward: bool,
    ) -> Option<CursorCell> {
        let index = if forward {
            self.0.partition_point(|&i| cells[i].search_start <= byte)
        } else {
            self.0
                .partition_point(|&i| cells[i].search_start < byte)
                .checked_sub(1)?
        };
        self.0.get(index).map(|&i| cells[i])
    }
}
