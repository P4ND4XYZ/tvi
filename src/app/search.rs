use std::{ops::Range, sync::Arc};

use crate::pdf::text::Hit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}

#[derive(Clone, PartialEq)]
pub(crate) struct PdfSearch {
    pub query: Arc<str>,
    pub direction: Direction,
    pub hits: Arc<[Hit]>,
    pub selected: usize,
    pub highlights: bool,
}

impl PdfSearch {
    pub(crate) fn current(&self) -> Option<Hit> {
        self.hits.get(self.selected).copied()
    }

    pub(crate) fn selection(&self) -> Option<(usize, usize)> {
        self.current().map(|_| (self.selected + 1, self.hits.len()))
    }

    pub(crate) fn step(&mut self, reverse: bool) {
        if !self.hits.is_empty() {
            self.selected = step_index(self.selected, self.hits.len(), self.direction, reverse);
            self.highlights = true;
        }
    }
}

fn step_index(index: usize, len: usize, direction: Direction, reverse: bool) -> usize {
    if (direction == Direction::Backward) ^ reverse {
        index.checked_sub(1).unwrap_or(len - 1)
    } else {
        (index + 1) % len
    }
}

/// A logical match may skip display-only bytes such as table borders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextHit {
    pub bounds: Range<usize>,
    pub anchor: usize,
    // Shared among multi-run matches in the same projection, including overlaps.
    body_runs: Option<Arc<[Range<usize>]>>,
}

impl TextHit {
    pub(crate) fn plain(bounds: Range<usize>) -> Self {
        Self {
            anchor: bounds.start,
            bounds,
            body_runs: None,
        }
    }

    pub(crate) fn mapped(
        bounds: Range<usize>,
        anchor: usize,
        body_runs: Option<Arc<[Range<usize>]>>,
    ) -> Self {
        Self {
            bounds,
            anchor,
            body_runs,
        }
    }

    pub(crate) fn pieces_in(&self, row: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
        let clip = row.start.max(self.bounds.start)..row.end.min(self.bounds.end);
        let runs = self
            .body_runs
            .as_deref()
            .unwrap_or_else(|| std::slice::from_ref(&self.bounds));
        let first = runs.partition_point(|r| r.end <= clip.start);
        runs[first..]
            .iter()
            .take_while(move |r| r.start < clip.end)
            .filter_map(move |r| {
                let part = r.start.max(clip.start)..r.end.min(clip.end);
                (!part.is_empty()).then_some(part)
            })
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum MatchKind {
    #[default]
    Literal,
    Word,
    Selection,
}

#[derive(Default)]
pub(super) struct Search {
    query: Arc<str>,
    direction: Option<Direction>,
    kind: MatchKind,
    matches: Vec<TextHit>,
    pending_target: Option<usize>,
    selected: Option<usize>,
    pub highlights: bool,
}

pub(crate) struct SearchQuery {
    text: Arc<str>,
    kind: MatchKind,
}

pub(crate) struct PreparedSearch {
    query: SearchQuery,
    matches: Vec<TextHit>,
}

impl SearchQuery {
    pub(crate) fn prepare(self, rows: &impl super::ViewRows) -> PreparedSearch {
        let matches = if self.text.is_empty() {
            Vec::new()
        } else {
            find(&self.text, self.kind, rows.body_search_text(), rows)
        };
        PreparedSearch {
            query: self,
            matches,
        }
    }
}

fn literal_matches(query: &str, text: &str) -> Vec<TextHit> {
    text.match_indices(query)
        .map(|(s, q)| TextHit::plain(s..s + q.len()))
        .collect()
}

fn find(query: &str, kind: MatchKind, text: &str, rows: &impl super::ViewRows) -> Vec<TextHit> {
    match kind {
        MatchKind::Literal => literal_matches(query, text),
        MatchKind::Word => rows.cursor_grid().map_or_else(Vec::new, |grid| {
            grid.word_matches(rows.body_search_text(), query)
        }),
        MatchKind::Selection => rows.selection_matches(query),
    }
}

impl Search {
    pub(super) fn target(&self) -> Option<usize> {
        self.pending_target
            .or_else(|| self.current().map(|hit| hit.anchor))
    }

    pub(super) fn change_projection(&mut self, target: Option<usize>) {
        self.pending_target = target.filter(|_| !self.query.is_empty());
        self.matches.clear();
        self.selected = None;
    }

    pub(super) fn invalidate_offsets(&mut self) {
        if !self.query.is_empty() {
            self.pending_target = self
                .pending_target
                .or_else(|| self.current().map(|hit| hit.anchor))
                .or(Some(0));
            self.matches.clear();
            self.selected = None;
        }
    }

    fn find(&self, text: &str, rows: &impl super::ViewRows) -> Vec<TextHit> {
        find(&self.query, self.kind, text, rows)
    }

    pub(super) fn snapshot(&self) -> SearchQuery {
        SearchQuery {
            text: self.query.clone(),
            kind: self.kind,
        }
    }

    pub(super) fn matches_prepared(&self, prepared: &PreparedSearch) -> bool {
        self.kind == prepared.query.kind && Arc::ptr_eq(&self.query, &prepared.query.text)
    }

    pub(super) fn apply_prepared(
        &mut self,
        prepared: PreparedSearch,
        anchor: usize,
        remap: impl FnOnce(usize) -> usize,
    ) {
        debug_assert!(self.matches_prepared(&prepared));
        if self.query.is_empty() {
            return;
        }
        // Keep the selection as it exists at publication, not as it existed
        // when the worker started; n/N during preparation remains effective.
        let target = self
            .pending_target
            .take()
            .or_else(|| self.current().map(|hit| hit.anchor))
            .map_or(anchor, remap);
        self.matches = prepared.matches;
        self.select_nearest(target);
    }

    pub(super) fn submit_body(
        &mut self,
        query: String,
        kind: MatchKind,
        origin: Range<usize>,
        direction: Direction,
        rows: &impl super::ViewRows,
    ) -> Option<usize> {
        self.query = query.into();
        self.kind = kind;
        self.direction = Some(direction);
        self.pending_target = None;
        self.matches = self.find(rows.body_search_text(), rows);
        let left = self
            .matches
            .partition_point(|hit| hit.bounds.end <= origin.start);
        let right = self
            .matches
            .partition_point(|hit| hit.bounds.start < origin.end);
        let next = match direction {
            Direction::Forward if right < self.matches.len() => right,
            Direction::Backward if left > 0 => left - 1,
            Direction::Forward if left > 0 => 0,
            Direction::Backward if right < self.matches.len() => self.matches.len() - 1,
            _ => self
                .matches
                .partition_point(|hit| hit.bounds.start < origin.start)
                .min(self.matches.len().saturating_sub(1)),
        };
        self.selected = (!self.matches.is_empty()).then_some(next);
        self.highlights = self.selected.is_some();
        let hit = self.current()?;
        (hit.bounds.end <= origin.start || hit.bounds.start >= origin.end).then_some(hit.anchor)
    }

    pub fn submit(
        &mut self,
        input: String,
        direction: Direction,
        text: &str,
        offset: usize,
        rows: &impl super::ViewRows,
    ) {
        if !input.is_empty() {
            self.query = input.into();
            self.kind = MatchKind::Literal;
        }
        if self.query.is_empty() {
            return;
        }
        self.direction = Some(direction);
        self.pending_target = None;
        self.matches = self.find(text, rows);
        let next = match direction {
            Direction::Forward => self
                .matches
                .partition_point(|hit| hit.bounds.start < offset),
            Direction::Backward => self
                .matches
                .partition_point(|hit| hit.bounds.start <= offset)
                .checked_sub(1)
                .unwrap_or_else(|| self.matches.len().saturating_sub(1)),
        };
        self.selected = (!self.matches.is_empty()).then(|| next % self.matches.len());
        self.highlights = self.selected.is_some();
    }

    pub(super) fn refresh(
        &mut self,
        text: &str,
        remap: impl FnOnce(usize) -> usize,
        anchor: usize,
    ) {
        if self.query.is_empty() {
            return;
        }
        let target = self
            .pending_target
            .or_else(|| self.current().map(|hit| hit.anchor))
            .map_or(anchor, remap);
        if self.kind == MatchKind::Literal {
            self.matches = literal_matches(&self.query, text);
            self.select_nearest(target);
        } else {
            // Reload/diagram updates precede layout; do not use stale cell offsets.
            self.pending_target = Some(target);
            self.matches.clear();
            self.selected = None;
        }
    }

    pub(super) fn refresh_layout(&mut self, rows: &impl super::ViewRows) {
        if let Some(target) = self.pending_target.take() {
            self.matches = self.find(rows.body_search_text(), rows);
            self.select_nearest(target);
        }
    }

    fn select_nearest(&mut self, target: usize) {
        let next = self.matches.partition_point(|hit| hit.anchor < target);
        self.selected = [next.checked_sub(1), Some(next)]
            .into_iter()
            .flatten()
            .filter(|index| *index < self.matches.len())
            .min_by_key(|&index| self.matches[index].anchor.abs_diff(target));
    }

    pub fn step(&mut self, reverse: bool) {
        if let (Some(index), Some(direction)) = (self.selected, self.direction) {
            self.selected = Some(step_index(index, self.matches.len(), direction, reverse));
            self.highlights = true;
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        Some((self.selected? + 1, self.matches.len()))
    }

    pub fn current(&self) -> Option<&TextHit> {
        self.matches.get(self.selected?)
    }

    pub fn matches(&self) -> &[TextHit] {
        &self.matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_use_starting_offset_and_wrap_at_both_ends() {
        let mut search = Search::default();
        let text = "猫  猫  猫";
        search.submit("猫".into(), Direction::Forward, text, 4, &[]);
        assert_eq!(search.current().map(|h| &h.bounds), Some(&(5..8)));
        search.submit(String::new(), Direction::Backward, text, 4, &[]);
        assert_eq!(search.current().map(|h| &h.bounds), Some(&(0..3)));
        search.step(false);
        assert_eq!(search.current().map(|h| &h.bounds), Some(&(10..13)));
        search.step(true);
        assert_eq!(search.current().map(|h| &h.bounds), Some(&(0..3)));
        search.submit(String::new(), Direction::Forward, text, text.len(), &[]);
        assert_eq!(search.selection(), Some((1, 3)));
    }
}
