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
pub(super) struct Words {
    words: Vec<Run>,
    chunks: Vec<usize>,
}

struct Run {
    first: usize,
    end: usize,
}

impl Words {
    pub(super) fn new(cells: &[CursorCell], text: &str) -> Self {
        let mut indices: Vec<_> = (0..cells.len()).collect();
        indices.sort_unstable_by_key(|&i| cells[i].search_start);
        let mut previous = None;
        let mut end = 0;
        let mut words: Vec<Run> = Vec::new();
        let mut chunks = Vec::new();
        for i in indices {
            let cell = &cells[i];
            // A gap in the rendered text (e.g. a line break or a table
            // separator) ends the run; a soft wrap creates no byte gap.
            // Generated punctuation (e.g. a link's closing parenthesis)
            // isn't whitespace. Padded cell borders and hard breaks are.
            let chunk_start = previous.is_none()
                || (end < cell.search_start
                    && text[end..cell.search_start].contains(char::is_whitespace));
            if end != cell.search_start {
                previous = None;
            }
            let class = classify(&text[cell.search_start..cell.search_end], previous);
            if class.is_some() {
                if chunk_start {
                    chunks.push(i);
                }
                if previous != class {
                    words.push(Run {
                        first: i,
                        end: cell.search_end,
                    });
                } else if let Some(run) = words.last_mut() {
                    run.end = cell.search_end;
                }
            }
            previous = class;
            end = cell.search_end;
        }
        Self { words, chunks }
    }

    pub(super) fn at(&self, cells: &[CursorCell], byte: usize) -> Option<std::ops::Range<usize>> {
        let run = self
            .words
            .get(self.words.partition_point(|run| run.end <= byte))?;
        let start = cells[run.first].search_start;
        (start <= byte).then_some(start..run.end)
    }

    pub(super) fn ranges<'a>(
        &'a self,
        cells: &'a [CursorCell],
    ) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
        self.words
            .iter()
            .map(|run| cells[run.first].search_start..run.end)
    }

    pub(super) fn target(
        &self,
        cells: &[CursorCell],
        byte: usize,
        forward: bool,
        chunk: bool,
    ) -> Option<CursorCell> {
        let before = |i: usize| {
            let start = cells[i].search_start;
            start < byte || (forward && start == byte)
        };
        let index = if chunk {
            self.chunks.partition_point(|&i| before(i))
        } else {
            self.words.partition_point(|run| before(run.first))
        };
        let index = if forward {
            index
        } else {
            index.checked_sub(1)?
        };
        let first = if chunk {
            *self.chunks.get(index)?
        } else {
            self.words.get(index)?.first
        };
        Some(cells[first])
    }
}
