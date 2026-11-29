use crate::markdown::SourceSpan;

use super::{App, Mode, Motion, ViewRows};

#[derive(Clone, Copy)]
pub(crate) struct CursorCell {
    pub row: usize,
    pub left: usize,
    pub right: usize,
    pub source: SourceSpan,
    pub search_start: usize,
    pub search_end: usize,
}

/// Selectable graphemes in visual order, with a separate source-order index
/// because column continuations in wrapped tables can interleave.
#[derive(Default)]
pub struct CursorGrid {
    cells: Vec<CursorCell>,
    by_source: Vec<usize>,
}

impl CursorGrid {
    pub(crate) fn new(cells: Vec<CursorCell>) -> Self {
        let mut by_source = (0..cells.len()).collect::<Vec<_>>();
        by_source.sort_unstable_by_key(|&i| (cells[i].source, i));
        Self { cells, by_source }
    }

    fn index(&self, source: SourceSpan) -> Option<usize> {
        let index = self
            .by_source
            .partition_point(|&i| self.cells[i].source < source);
        self.by_source
            .get(index)
            .copied()
            .filter(|&i| self.cells[i].source == source)
    }

    pub(crate) fn at_source(&self, source: SourceSpan) -> Option<CursorCell> {
        self.index(source).map(|i| self.cells[i])
    }

    pub(crate) fn on_source_line(&self, start: usize, end: usize) -> Option<CursorCell> {
        let index = self
            .by_source
            .partition_point(|&i| self.cells[i].source.start < start);
        let cell = self.cells[*self.by_source.get(index)?];
        (cell.source.start < end).then_some(cell)
    }

    fn row_start(&self, row: usize) -> usize {
        self.cells.partition_point(|cell| cell.row < row)
    }

    pub(crate) fn in_rows(&self, start: usize, end: usize) -> &[CursorCell] {
        &self.cells[self.row_start(start)..self.row_start(end)]
    }

    fn step(&self, index: usize, motion: Motion, column: &mut Option<usize>) -> Option<CursorCell> {
        let point = self.cells[index];
        match motion {
            Motion::CharacterLeft | Motion::CharacterRight => {
                *column = None;
                if motion == Motion::CharacterLeft {
                    self.cells[..index]
                        .iter()
                        .rev()
                        .find(|cell| cell.source != point.source)
                        .copied()
                } else {
                    self.cells[index + 1..]
                        .iter()
                        .find(|cell| cell.source != point.source)
                        .copied()
                }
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

#[derive(Default)]
pub(super) struct Cursor {
    point: Option<SourceSpan>,
    anchor: Option<SourceSpan>,
    column: Option<usize>,
    follow: bool,
}

impl App {
    pub(crate) fn cursor_source(&self) -> Option<SourceSpan> {
        self.cursor.point
    }

    pub(crate) fn visual_source(&self) -> Option<SourceSpan> {
        if self.mode != Mode::Visual {
            return None;
        }
        Some(self.cursor.anchor?.cover(self.cursor.point?))
    }

    pub(super) fn begin_visual(&mut self, rows: &impl ViewRows) {
        self.sync_cursor(rows);
        if let Some(point) = self.cursor.point
            && let Some(cell) = rows.cursor_grid().and_then(|grid| grid.at_source(point))
            && (self.viewport.top..self.viewport.top + self.viewport.height).contains(&cell.row)
        {
            self.cursor.anchor = Some(point);
            self.cursor.follow = true;
            self.mode = Mode::Visual;
        }
    }

    pub(super) fn end_visual(&mut self) {
        self.cursor.anchor = None;
        self.mode = Mode::Normal;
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
        if let Some(cell) = self.cursor.point.and_then(|point| grid.at_source(point)) {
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
        let next = if let Some(index) = self.cursor.point.and_then(|point| grid.index(point)) {
            grid.step(index, motion, &mut self.cursor.column)
        } else {
            let row = self.viewport.top;
            if motion == Motion::LineUp || motion == Motion::CharacterLeft {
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
            self.cursor.point = Some(cell.source);
            self.cursor.follow = true;
            self.reveal_cursor(cell.row, rows);
        }
        true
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

    pub(super) fn place_visible_cursor(&mut self, grid: &CursorGrid, last: bool) {
        let cells = grid.in_rows(self.viewport.top, self.viewport.top + self.viewport.height);
        self.cursor.point = if last { cells.last() } else { cells.first() }.map(|cell| cell.source);
        self.cursor.column = None;
        self.cursor.follow = true;
    }

    pub(super) fn place_search_cursor(&mut self, grid: &CursorGrid) {
        let offset = self.viewport.anchor.byte;
        let cells = grid.in_rows(self.viewport.top, self.viewport.top + self.viewport.height);
        let hit = cells
            .iter()
            .find(|cell| (cell.search_start..cell.search_end).contains(&offset));
        self.cursor.point = hit.or_else(|| cells.first()).map(|cell| cell.source);
        self.cursor.column = None;
        // On reflow the existing search anchor controls the viewport, including for
        // matches on synthetic text with no corresponding cursor position.
        self.cursor.follow = hit.is_some();
    }

    pub(crate) fn place_line_cursor(&mut self, cell: Option<CursorCell>) {
        if self.mode != Mode::Visual || cell.is_some() {
            self.cursor.point = cell.map(|cell| cell.source);
        }
        self.cursor.column = None;
        // Do not overwrite the explicitly centered viewport (e.g. an image row).
        self.cursor.follow = cell.is_some_and(|cell| {
            (self.viewport.top..self.viewport.top + self.viewport.height).contains(&cell.row)
        });
    }
}
