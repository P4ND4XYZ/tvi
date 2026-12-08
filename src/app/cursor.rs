mod word;

use crate::markdown::SourceSpan;

use super::{App, Direction, Mode, Motion, ViewRows};

#[derive(Clone, Copy)]
pub(crate) struct CursorCell {
    pub row: usize,
    pub left: usize,
    pub right: usize,
    pub source: SourceSpan,
    pub search_start: usize,
    pub search_end: usize,
    pub whitespace: bool,
    pub contiguous: bool,
    pub editable: bool,
    pub table_cell: Option<(usize, usize)>,
}

#[derive(Clone, Copy)]
struct CursorPoint {
    source: SourceSpan,
    // Row-edge, word and find motions can target an exact display cell even
    // when several cells map to one source span (e.g. an expanded tab).
    search_start: Option<usize>,
}

impl CursorCell {
    pub(crate) fn is_line_anchor(&self) -> bool {
        self.source.start == self.source.end
    }

    fn point(&self) -> CursorPoint {
        CursorPoint {
            source: self.source,
            search_start: None,
        }
    }
}

/// Selectable graphemes and empty-line anchors in visual order, with a separate
/// source-order index because wrapped table columns can interleave.
#[derive(Default)]
pub struct CursorGrid {
    cells: Vec<CursorCell>,
    by_source: Vec<usize>,
    words: word::Words,
}

impl CursorGrid {
    pub(crate) fn new(cells: Vec<CursorCell>, text: &str) -> Self {
        let mut by_source = (0..cells.len()).collect::<Vec<_>>();
        by_source.sort_unstable_by_key(|&i| (cells[i].source, i));
        let words = word::Words::new(&cells, text);
        Self {
            cells,
            by_source,
            words,
        }
    }

    fn index(&self, point: CursorPoint) -> Option<usize> {
        let first = self
            .by_source
            .partition_point(|&i| self.cells[i].source < point.source);
        let mut candidates = self.by_source[first..]
            .iter()
            .copied()
            .take_while(|&i| self.cells[i].source == point.source);
        let first = candidates.next()?;
        let Some(search_start) = point.search_start else {
            return Some(first);
        };
        if self.cells[first].search_start == search_start {
            Some(first)
        } else {
            candidates
                .find(|&i| self.cells[i].search_start == search_start)
                .or(Some(first))
        }
    }

    pub(super) fn word_at(&self, byte: usize) -> Option<std::ops::Range<usize>> {
        self.words.at(&self.cells, byte)
    }

    pub(super) fn word_matches(&self, text: &str, query: &str) -> Vec<super::TextHit> {
        self.words
            .ranges(&self.cells)
            .filter(|r| text.get(r.clone()) == Some(query))
            .map(super::TextHit::plain)
            .collect()
    }

    fn source_index(&self, start: usize) -> usize {
        self.by_source
            .partition_point(|&i| self.cells[i].source.start < start)
    }

    fn source_cell(&self, index: usize) -> Option<CursorCell> {
        self.by_source.get(index).map(|&i| self.cells[i])
    }

    pub(super) fn nearest_source(&self, at: usize) -> Option<CursorCell> {
        let next = self.source_index(at);
        let after = self.source_cell(next);
        let before = next.checked_sub(1).and_then(|i| self.source_cell(i));
        match (before, after) {
            (_, Some(cell)) if cell.source.start == at => Some(cell),
            (Some(left), Some(right))
                if at.saturating_sub(left.source.end) <= right.source.start - at =>
            {
                Some(left)
            }
            (left, right) => right.or(left),
        }
    }

    pub(super) fn selected_edit_ranges(
        &self,
        selection: SourceSpan,
    ) -> Option<Vec<std::ops::Range<usize>>> {
        let mut ranges = Vec::new();
        let mut group = None;
        for cell in self
            .cells
            .iter()
            .filter(|cell| !cell.is_line_anchor() && cell.source.intersects(selection))
        {
            if !cell.editable
                || cell.source.start < selection.start
                || cell.source.end > selection.end
                || *group.get_or_insert(cell.table_cell) != cell.table_cell
            {
                return None;
            }
            ranges.push(cell.source.start..cell.source.end);
        }
        (!ranges.is_empty()).then_some(ranges)
    }

    pub(crate) fn on_source_line(&self, start: usize, end: usize) -> Option<CursorCell> {
        let cell = self.source_cell(self.source_index(start))?;
        (cell.source.start < end).then_some(cell)
    }

    fn row_start(&self, row: usize) -> usize {
        self.cells.partition_point(|cell| cell.row < row)
    }

    pub(crate) fn in_rows(&self, start: usize, end: usize) -> &[CursorCell] {
        &self.cells[self.row_start(start)..self.row_start(end)]
    }

    fn find_on_row(
        &self,
        index: usize,
        direction: Direction,
        target: char,
        text: &str,
    ) -> Option<CursorCell> {
        let row = self.cells[index].row;
        let mut encoded = [0; 4];
        let target: &str = target.encode_utf8(&mut encoded);
        let matches =
            |cell: &&CursorCell| text.get(cell.search_start..cell.search_end) == Some(target);
        match direction {
            Direction::Forward => self.cells[index + 1..self.row_start(row + 1)]
                .iter()
                .find(matches),
            Direction::Backward => self.cells[self.row_start(row)..index]
                .iter()
                .rev()
                .find(matches),
        }
        .copied()
    }

    fn step(&self, index: usize, motion: Motion, column: &mut Option<usize>) -> Option<CursorCell> {
        let point = self.cells[index];
        match motion {
            Motion::WordForward
            | Motion::WordBackward
            | Motion::ChunkForward
            | Motion::ChunkBackward => {
                let target = self.words.target(
                    &self.cells,
                    point.search_start,
                    matches!(motion, Motion::WordForward | Motion::ChunkForward),
                    matches!(motion, Motion::ChunkForward | Motion::ChunkBackward),
                )?;
                *column = None;
                Some(target)
            }
            Motion::CharacterLeft | Motion::CharacterRight => {
                *column = None;
                if motion == Motion::CharacterLeft {
                    self.cells[..index]
                        .iter()
                        .rev()
                        .find(|cell| !cell.is_line_anchor() && cell.source != point.source)
                        .copied()
                } else {
                    self.cells[index + 1..]
                        .iter()
                        .find(|cell| !cell.is_line_anchor() && cell.source != point.source)
                        .copied()
                }
            }
            Motion::RowStart | Motion::RowEnd => {
                let cells = self.in_rows(point.row, point.row + 1);
                let target = if motion == Motion::RowStart {
                    cells.iter().find(|cell| !cell.whitespace)
                } else {
                    cells.last().filter(|cell| !cell.is_line_anchor())
                };
                if target.is_some() {
                    *column = None;
                }
                target.copied()
            }
            Motion::LineUp | Motion::LineDown => {
                let column = *column.get_or_insert(point.left);
                let mut row = point.row;
                loop {
                    row = if motion == Motion::LineUp {
                        self.cells.get(self.row_start(row).checked_sub(1)?)?.row
                    } else {
                        self.cells.get(self.row_start(row + 1))?.row
                    };
                    if let Some(cell) = self
                        .in_rows(row, row + 1)
                        .iter()
                        .filter(|cell| cell.source != point.source)
                        .min_by_key(|cell| {
                            cell.left
                                .saturating_sub(column)
                                .max(column.saturating_sub(cell.right - 1))
                        })
                    {
                        return Some(*cell);
                    }
                }
            }
            _ => None,
        }
    }
}

enum Selection {
    Character(SourceSpan),
    Line(SourceSpan),
}

#[derive(Default)]
pub(super) struct Cursor {
    point: Option<CursorPoint>,
    selection: Option<Selection>,
    column: Option<usize>,
    follow: bool,
}

impl App {
    pub(crate) fn cursor_source(&self) -> Option<SourceSpan> {
        Some(self.cursor.point?.source)
    }

    pub(crate) fn cursor_cell(&self, grid: &CursorGrid) -> Option<CursorCell> {
        grid.index(self.cursor.point?).map(|i| grid.cells[i])
    }

    pub(super) fn project_cursor(&mut self, cell: Option<CursorCell>) {
        self.cursor.point = cell.as_ref().map(CursorCell::point);
        self.cursor.column = None;
    }

    pub(crate) fn visual_line(&self) -> bool {
        matches!(self.cursor.selection, Some(Selection::Line(_)))
    }

    pub(crate) fn visual_source(&self) -> Option<SourceSpan> {
        if self.mode != Mode::Visual {
            return None;
        }
        let point = self.cursor_source()?;
        Some(match *self.cursor.selection.as_ref()? {
            Selection::Character(anchor) => anchor.cover(point),
            Selection::Line(anchor) => {
                anchor.cover(self.document.markdown()?.source_line(point.start))
            }
        })
    }

    pub(super) fn begin_visual(&mut self, rows: &impl ViewRows, line: bool) {
        if self.diff_cursor_detached() {
            return;
        }
        self.sync_cursor(rows);
        if let Some(cell) = rows.cursor_grid().and_then(|grid| self.cursor_cell(grid))
            && let Some(markdown) = self.document.markdown()
            && (line || !cell.is_line_anchor())
            && (self.viewport.top..self.viewport.top + self.viewport.height).contains(&cell.row)
        {
            self.cursor.selection = Some(if line {
                Selection::Line(markdown.source_line(cell.source.start))
            } else {
                Selection::Character(cell.source)
            });
            self.cursor.follow = true;
            self.mode = Mode::Visual;
        }
    }

    pub(crate) fn leave_visual(&mut self) -> bool {
        if self.mode != Mode::Visual {
            return false;
        }
        self.cursor.selection = None;
        self.mode = Mode::Normal;
        true
    }

    pub(super) fn sync_cursor(&mut self, rows: &impl ViewRows) {
        let Some(grid) = rows.cursor_grid() else {
            return;
        };
        if !matches!(self.mode, Mode::Normal | Mode::Visual)
            || self.help
            || self.viewport.height == 0
        {
            return;
        }
        if let Some(cell) = self.cursor_cell(grid) {
            if self.cursor.follow {
                self.reveal_cursor(cell.row, rows);
            }
        } else if self.mode == Mode::Normal {
            self.place_visible_cursor(grid, false);
        }
    }

    pub(super) fn move_cursor(&mut self, motion: Motion, rows: &impl ViewRows) -> bool {
        let Some(grid) = rows.cursor_grid() else {
            return false;
        };
        if self.viewport.height == 0 {
            return true;
        }
        if grid.cells.is_empty() {
            // Documents consisting only of images can still scroll by line.
            return false;
        }
        let row_edge = matches!(motion, Motion::RowStart | Motion::RowEnd);
        let word = matches!(
            motion,
            Motion::WordForward
                | Motion::WordBackward
                | Motion::ChunkForward
                | Motion::ChunkBackward
        );
        let source_vertical =
            self.visual_line() && matches!(motion, Motion::LineUp | Motion::LineDown);
        let next = if source_vertical {
            // The source endpoint survives display changes, including when
            // a Mermaid image replaces the code containing the cursor.
            self.cursor_source()
                .and_then(|point| self.move_source_line(grid, point.start, motion))
        } else if let Some(index) = self.cursor.point.and_then(|point| grid.index(point)) {
            if row_edge
                && !(self.viewport.top..self.viewport.top + self.viewport.height)
                    .contains(&grid.cells[index].row)
            {
                None
            } else {
                grid.step(index, motion, &mut self.cursor.column)
            }
        } else if row_edge || word {
            None
        } else {
            let row = self.viewport.top;
            if motion == Motion::CharacterLeft {
                let end = grid.row_start(row + 1).max(1);
                grid.cells[..end]
                    .iter()
                    .rfind(|cell| !cell.is_line_anchor())
                    .copied()
            } else if motion == Motion::CharacterRight {
                let (before, after) = grid.cells.split_at(grid.row_start(row));
                after
                    .iter()
                    .find(|cell| !cell.is_line_anchor())
                    .or_else(|| before.iter().rfind(|cell| !cell.is_line_anchor()))
                    .copied()
            } else if motion == Motion::LineUp {
                grid.cells
                    .get(grid.row_start(row + 1).saturating_sub(1))
                    .copied()
            } else {
                grid.cells
                    .get(grid.row_start(row))
                    .or_else(|| grid.cells.last())
                    .copied()
            }
        };
        if let Some(cell) = next {
            self.cursor.point = Some(CursorPoint {
                source: cell.source,
                search_start: (row_edge || word).then_some(cell.search_start),
            });
            self.cursor.follow = true;
            self.reveal_cursor(cell.row, rows);
        }
        true
    }

    pub(super) fn find_row_character(
        &mut self,
        direction: Direction,
        target: char,
        rows: &impl ViewRows,
    ) {
        if self.viewport.height != 0
            && let Some(grid) = rows.cursor_grid()
            && let Some(index) = self.cursor.point.and_then(|point| grid.index(point))
            && let Some(cell) = grid.find_on_row(index, direction, target, rows.body_search_text())
        {
            self.cursor.point = Some(CursorPoint {
                source: cell.source,
                search_start: Some(cell.search_start),
            });
            self.cursor.column = None;
            self.cursor.follow = true;
            self.viewport.line_target = None;
            self.reveal_cursor(cell.row, rows);
        }
    }

    fn move_source_line(
        &mut self,
        grid: &CursorGrid,
        byte: usize,
        motion: Motion,
    ) -> Option<CursorCell> {
        let markdown = self.document.markdown()?;
        let line = markdown.source_line(byte);
        let target = if motion == Motion::LineUp {
            let before = grid.source_cell(grid.source_index(line.start).checked_sub(1)?)?;
            let previous = markdown.source_line(before.source.start);
            grid.on_source_line(previous.start, previous.end)?
        } else {
            grid.source_cell(grid.source_index(line.end))?
        };
        self.cursor.column = None;
        Some(target)
    }

    fn reveal_cursor(&mut self, row: usize, rows: &impl ViewRows) {
        let top = self.viewport.top;
        let height = self.viewport.height;
        if row < top {
            self.viewport.show(row, rows);
        } else if row >= top + height {
            self.viewport.show(row + 1 - height, rows);
        }
    }

    pub(super) fn place_edited_cursor(&mut self, rows: &impl ViewRows, cell: CursorCell) {
        self.cursor.point = Some(cell.point());
        self.cursor.follow = true;
        self.reveal_cursor(cell.row, rows);
    }

    pub(super) fn place_visible_cursor(&mut self, grid: &CursorGrid, last: bool) {
        let cells = grid.in_rows(self.viewport.top, self.viewport.top + self.viewport.height);
        self.cursor.point = if last { cells.last() } else { cells.first() }.map(CursorCell::point);
        self.cursor.column = None;
        self.cursor.follow = true;
    }

    pub(super) fn place_search_cursor(&mut self, grid: &CursorGrid) {
        let offset = self.viewport.anchor.byte;
        let cells = grid.in_rows(self.viewport.top, self.viewport.top + self.viewport.height);
        let hit = cells
            .iter()
            .find(|cell| (cell.search_start..cell.search_end).contains(&offset));
        self.cursor.point = hit
            .map(|cell| CursorPoint {
                source: cell.source,
                search_start: Some(cell.search_start),
            })
            .or_else(|| cells.first().map(CursorCell::point));
        self.cursor.column = None;
        // On reflow the existing search anchor controls the viewport, including for
        // matches on synthetic text with no corresponding cursor position.
        self.cursor.follow = hit.is_some();
    }

    pub(crate) fn place_line_cursor(&mut self, cell: Option<CursorCell>) {
        if self.mode != Mode::Visual || cell.is_some() {
            self.cursor.point = cell.as_ref().map(CursorCell::point);
        }
        self.cursor.column = None;
        // Do not overwrite the explicitly centered viewport (e.g. an image row).
        self.cursor.follow = cell.is_some_and(|cell| {
            (self.viewport.top..self.viewport.top + self.viewport.height).contains(&cell.row)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::Action,
        markdown::{MarkdownRenderer, tui_markdown::TuiMarkdown},
        terminal::ImageMode,
        ui::layout::Layout,
    };

    fn viewer(source: &str, layout: &Layout<'_>) -> App {
        let mut app = App::from_test_markdown("test.md".into(), source.into());
        app.reflow(layout, layout.len());
        app
    }

    #[test]
    fn character_find_chooses_nearest_exact_match_without_leaving_the_wrapped_row() {
        use Direction::{Backward, Forward};
        use std::sync::Arc;

        let source = "xAa太aaxAa";
        let document = TuiMarkdown.render(source, 7);
        let formatted = Layout::new(&document);
        let raw = Layout::from_source(Arc::new(source.to_owned()), 9); // 7 text columns
        for layout in [&formatted, &raw] {
            let mut app = viewer(source, layout);
            let grid = layout.cursor_grid().unwrap();
            for (direction, target, start, left) in [
                (Forward, 'a', 2, 2),
                (Forward, 'a', 6, 5),
                (Forward, 'a', 7, 6),
                (Forward, 'a', 7, 6),
                (Backward, 'a', 6, 5),
                (Backward, '太', 3, 3),
                (Backward, 'A', 1, 1),
                (Backward, 'A', 1, 1),
            ] {
                app.apply(Action::FindCharacter { direction, target }, layout, "");
                let cell = app.cursor_cell(grid).unwrap();
                assert_eq!(
                    (cell.row, cell.source.start, cell.left),
                    (0, start, left),
                    "{direction:?} {target}"
                );
            }
            app.apply(Action::StartVisual, layout, "");
            app.apply(
                Action::FindCharacter {
                    direction: Forward,
                    target: 'a',
                },
                layout,
                "",
            );
            assert_eq!(app.cursor_source().unwrap().start, 1);
        }
    }

    #[test]
    fn character_find_can_land_on_each_space_from_an_expanded_tab() {
        let source = "`a\tz`";
        let document = TuiMarkdown.render(source, 20);
        let layout = Layout::new(&document);
        let grid = layout.cursor_grid().unwrap();
        let mut app = viewer(source, &layout);
        for (direction, left) in [
            (Direction::Forward, 1),
            (Direction::Forward, 2),
            (Direction::Forward, 3),
            (Direction::Forward, 4),
            (Direction::Backward, 3),
        ] {
            app.apply(
                Action::FindCharacter {
                    direction,
                    target: ' ',
                },
                &layout,
                "",
            );
            let cell = app.cursor_cell(grid).unwrap();
            assert_eq!(
                (cell.left, cell.source.start, cell.source.end),
                (left, 2, 3)
            );
        }
    }

    #[test]
    fn character_find_preserves_the_document_search() {
        let source = "xa ax";
        let document = TuiMarkdown.render(source, 20);
        let layout = Layout::new(&document);
        let mut app = viewer(source, &layout);
        let text = layout.body_search_text();
        app.apply(Action::StartSearch(Direction::Forward), &layout, text);
        app.apply(Action::Insert('x'), &layout, text);
        app.apply(Action::Submit, &layout, text);
        assert_eq!(app.search_query(), "x");
        assert!(app.search_highlights_enabled());
        let selection = app.search_selection();
        let (hits, current) = app.highlights();
        let (hits, current) = (hits.to_vec(), current.cloned());
        app.apply(Action::Move(Motion::RowStart), &layout, text);
        app.apply(
            Action::FindCharacter {
                direction: Direction::Forward,
                target: ' ',
            },
            &layout,
            text,
        );
        assert_eq!(app.cursor_source().unwrap().start, 2);
        assert_eq!(app.search_query(), "x");
        assert!(app.search_highlights_enabled());
        assert_eq!(app.search_selection(), selection);
        assert_eq!(app.highlights(), (hits.as_slice(), current.as_ref()));
    }

    #[test]
    fn word_motions_visit_run_starts_in_both_directions() {
        for runs in [
            &["foo_bar2", "::", "baz"][..],
            &["東京", "に", "行", "く"],
            &["これは", "カタカナ", "です", "。"],
            &["メール", "と", "本", "か\u{3099}な", "文"],
        ] {
            let source = runs.concat();
            let document = TuiMarkdown.render(&source, 3);
            let layout = Layout::new(&document);
            let mut app = viewer(&source, &layout);
            let mut start = 0;
            let starts: Vec<_> = runs
                .iter()
                .map(|run| {
                    let offset = start;
                    start += run.len();
                    offset
                })
                .collect();
            for (&byte, motion) in starts
                .iter()
                .skip(1)
                .map(|n| (n, Motion::WordForward))
                .chain(
                    starts
                        .iter()
                        .rev()
                        .skip(1)
                        .map(|n| (n, Motion::WordBackward)),
                )
            {
                app.apply(Action::Move(motion), &layout, "");
                assert_eq!(
                    app.cursor_source().unwrap().start,
                    byte,
                    "{source}: {motion:?}"
                );
            }
        }
    }

    #[test]
    fn word_motion_from_inside_whitespace_and_at_document_edges() {
        let source = "`one   two`";
        let document = TuiMarkdown.render(source, 30);
        let layout = Layout::new(&document);
        for (offset, motion, target) in [
            (1, Motion::WordBackward, 1),
            (2, Motion::WordForward, 7),
            (2, Motion::WordBackward, 1),
            (5, Motion::WordForward, 7),
            (5, Motion::WordBackward, 1),
            (7, Motion::WordBackward, 1),
            (8, Motion::WordForward, 8),
            (9, Motion::WordBackward, 7),
        ] {
            let mut app = viewer(source, &layout);
            for _ in 1..offset {
                app.apply(Action::Move(Motion::CharacterRight), &layout, "");
            }
            assert_eq!(app.cursor_source().unwrap().start, offset);
            app.apply(Action::Move(motion), &layout, "");
            assert_eq!(app.cursor_source().unwrap().start, target);
        }
    }

    #[test]
    fn word_motion_reveals_same_selection_regardless_of_markup_and_wrapping() {
        use crate::ui::input::Input;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let source = "**hello** world";
        for width in [3, 40] {
            let document = TuiMarkdown.render(source, width);
            let layout = Layout::new(&document);
            let mut app = viewer(source, &layout);
            app.reflow(&layout, 1);
            let mut input = Input::default();
            for (key, head, selection) in [('v', 2, "h"), ('w', 10, "hello w"), ('b', 2, "h")] {
                let event = KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE);
                let action = input.action(event, app.mode(), false).unwrap();
                app.apply(action, &layout, "");
                let cell = app.cursor_cell(layout.cursor_grid().unwrap()).unwrap();
                assert_eq!(cell.source.start, head);
                assert_eq!(app.viewport.top, cell.row);
                assert_eq!(
                    ViewRows::selection_query(&layout, app.visual_source().unwrap(), false)
                        .unwrap()
                        .0,
                    selection
                );
            }
        }
    }

    #[test]
    fn word_motion_reads_wrapped_table_cells_in_logical_order() {
        let source = "| abcdef ghi | xyz |\n| --- | --- |";
        for width in [13, 40] {
            let document = TuiMarkdown.render(source, width);
            let layout = Layout::new(&document);
            let mut app = viewer(source, &layout);
            for (motion, glyph) in [
                (Motion::WordForward, "g"),
                (Motion::WordForward, "x"),
                (Motion::WordBackward, "g"),
                (Motion::WordBackward, "a"),
            ] {
                app.apply(Action::Move(motion), &layout, "");
                let span = app.cursor_source().unwrap();
                assert_eq!(&source[span.start..span.end], glyph);
            }
        }
    }

    #[test]
    fn word_motion_extends_line_selection_only_across_source_lines() {
        let source = "one two\n\nthree";
        let document = TuiMarkdown.render(source, 3);
        let layout = Layout::new(&document);
        let mut app = viewer(source, &layout);
        app.apply(Action::StartVisualLine, &layout, "");
        for (motion, head, end) in [
            (Motion::WordForward, 4, 8),
            (Motion::WordForward, 9, source.len()),
            (Motion::WordBackward, 4, 8),
        ] {
            app.apply(Action::Move(motion), &layout, "");
            assert_eq!(app.cursor_source().unwrap().start, head);
            assert_eq!(app.visual_source(), Some(SourceSpan { start: 0, end }));
        }
    }

    #[test]
    fn row_edges_stay_on_the_current_wrapped_row_and_move_only_the_visual_head() {
        let source = "`abcdef  太z`";
        let document = TuiMarkdown.render(source, 6);
        let layout = Layout::new(&document);
        let mut app = viewer(source, &layout);
        let span = |start, end| Some(SourceSpan { start, end });
        for (action, cursor, selection) in [
            (Action::Move(Motion::LineDown), span(7, 8), None),
            (Action::Move(Motion::RowStart), span(9, 12), None),
            (Action::Move(Motion::RowEnd), span(12, 13), None),
            (Action::StartVisual, span(12, 13), span(12, 13)),
            (Action::Move(Motion::RowStart), span(9, 12), span(9, 13)),
            (Action::Move(Motion::RowEnd), span(12, 13), span(12, 13)),
        ] {
            app.apply(action, &layout, "");
            assert_eq!(app.cursor_source(), cursor, "{action:?}");
            assert_eq!(app.visual_source(), selection, "{action:?}");
        }
    }

    #[test]
    fn row_edges_skip_generated_table_borders() {
        let source = "| 太 | xy |\n| --- | --- |";
        let document = TuiMarkdown.render(source, 30);
        let layout = Layout::new(&document);
        let mut app = viewer(source, &layout);
        for (motion, expected) in [(Motion::RowEnd, "y"), (Motion::RowStart, "太")] {
            app.apply(Action::Move(motion), &layout, "");
            let cell = app.cursor_source().unwrap();
            assert_eq!(&source[cell.start..cell.end], expected);
        }
    }

    #[test]
    fn whitespace_only_row_has_an_end_but_no_nonblank_start() {
        let source = "`\tz`";
        let document = TuiMarkdown.render(source, 2);
        let layout = Layout::new(&document);
        let grid = layout.cursor_grid().unwrap();
        let mut app = viewer(source, &layout);
        for motion in [Motion::RowEnd, Motion::RowStart] {
            app.apply(Action::Move(motion), &layout, "");
            let cell = app.cursor_cell(grid).unwrap();
            assert_eq!((cell.row, cell.left), (0, 1), "{motion:?}");
            assert_eq!(&source[cell.source.start..cell.source.end], "\t");
        }
    }

    #[test]
    fn row_end_stays_on_the_wrapped_row_even_when_the_tab_started_earlier() {
        let source = "| abc | `a\tz` |\n| --- | --- |";
        let document = TuiMarkdown.render(source, 11);
        let layout = Layout::new(&document);
        let grid = layout.cursor_grid().unwrap();
        let mut app = viewer(source, &layout);
        for (motion, column, expected) in [
            (Motion::LineDown, 2, "c"),
            (Motion::RowEnd, 8, "\t"),
            (Motion::RowStart, 2, "c"),
        ] {
            app.apply(Action::Move(motion), &layout, "");
            let cell = app.cursor_cell(grid).unwrap();
            assert_eq!((cell.row, cell.left), (2, column), "{motion:?}");
            assert_eq!(&source[cell.source.start..cell.source.end], expected);
        }
    }

    #[test]
    fn line_selection_walks_source_lines_even_on_the_same_display_row() {
        let source = "before\n\nabcdefgh\nnext\n\nlast";
        let document = TuiMarkdown.render(source, 6);
        let layout = Layout::new(&document);
        let grid = layout.cursor_grid().unwrap();
        let mut app = viewer(source, &layout);
        let coordinates = |app: &App| {
            app.document()
                .markdown()
                .unwrap()
                .source_coordinates(app.visual_source().unwrap())
        };

        app.apply(Action::Move(Motion::LineDown), &layout, "");
        app.apply(Action::Move(Motion::LineDown), &layout, "");
        app.apply(Action::StartVisualLine, &layout, "");
        assert!(app.visual_line());
        assert_eq!(coordinates(&app), [(3, 1), (4, 1)]);
        let folded = app.cursor_cell(grid).unwrap();
        assert_eq!(&source[folded.source.start..folded.source.end], "g");
        app.apply(Action::Move(Motion::LineDown), &layout, "");
        let next = app.cursor_cell(grid).unwrap();
        assert_eq!(&source[next.source.start..next.source.end], "n");
        assert_eq!(next.row, folded.row);
        assert_eq!(coordinates(&app), [(3, 1), (5, 1)]);
        for (motion, expected) in [
            (Motion::LineDown, [(3, 1), (6, 5)]),
            (Motion::LineUp, [(3, 1), (5, 1)]),
            (Motion::LineUp, [(3, 1), (4, 1)]),
            (Motion::LineUp, [(1, 1), (4, 1)]),
        ] {
            app.apply(Action::Move(motion), &layout, "");
            assert_eq!(coordinates(&app), expected);
        }
    }

    #[test]
    fn line_selection_moves_in_source_order_after_mermaid_becomes_an_image() {
        let source = "Before\n\n```mermaid\nflowchart TD\n A --> B\n```\n\nAfter\n";
        let resources = TuiMarkdown.resources(source);
        let code = TuiMarkdown.render_with_diagrams(source, 40, &resources, &[(0, None)]);
        let code = Layout::new(&code);
        let diagram = TuiMarkdown.render_with_diagrams(source, 40, &resources, &[(0, Some(0))]);
        let images = [Some(image::DynamicImage::new_rgb8(10, 40))];
        let image = Layout::with_images(
            &diagram,
            40,
            &images,
            ImageMode::Kitty {
                cell_width: 10,
                cell_height: 20,
            },
        );
        let coordinates = |app: &App| {
            app.document()
                .markdown()
                .unwrap()
                .source_coordinates(app.visual_source().unwrap())
        };

        for (motion, character, expected) in [
            (Motion::LineUp, "B", [(1, 1), (5, 1)]),
            (Motion::LineDown, "A", [(4, 1), (9, 1)]),
        ] {
            let mut app = viewer(source, &code);
            app.place_line_cursor(code.cursor_for_source_line(3));
            app.apply(Action::StartVisualLine, &code, "");
            let selected_point = app.cursor_source().unwrap();
            assert_eq!(coordinates(&app), [(4, 1), (5, 1)]);
            app.reflow(&image, image.len());
            assert!(app.cursor_cell(image.cursor_grid().unwrap()).is_none());
            assert_eq!(app.cursor_source(), Some(selected_point));
            assert_eq!(coordinates(&app), [(4, 1), (5, 1)]);

            app.apply(Action::Move(motion), &image, "");
            let point = app.cursor_source().unwrap();
            assert_eq!(&source[point.start..point.end], character);
            assert_eq!(coordinates(&app), expected);
            app.apply(Action::Move(motion), &image, "");
            assert_eq!(app.cursor_source(), Some(point));
            assert_eq!(coordinates(&app), expected);
        }
    }

    #[test]
    fn a_document_without_a_selectable_character_stays_normal() {
        let source = "";
        let document = TuiMarkdown.render(source, 20);
        let layout = Layout::new(&document);
        let mut app = viewer(source, &layout);
        for action in [
            Action::StartVisualLine,
            Action::Move(Motion::WordForward),
            Action::Move(Motion::WordBackward),
            Action::Move(Motion::RowStart),
            Action::Move(Motion::RowEnd),
        ] {
            app.apply(action, &layout, "");
            assert_eq!(app.mode(), Mode::Normal);
            assert!(app.cursor_source().is_none());
            assert!(app.visual_source().is_none());
        }
    }
}
