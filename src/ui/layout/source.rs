use std::{mem, ops::Range, sync::Arc};

use ratatui::{buffer::CellWidth, text::Line};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    app::{CursorCell, CursorGrid, ViewAnchor, ViewRows},
    markdown::SourceSpan,
};

use super::{Cell, Layout, Row};

pub(super) struct Raw {
    pub(super) text: Arc<String>,
    pub(super) starts: Vec<usize>,
    gutter: u16,
}

impl Raw {
    pub(super) fn line_index(&self, line: usize) -> Option<usize> {
        let last = numbered_line_count(&self.starts, self.text.len()).checked_sub(1)?;
        Some(line.min(last))
    }

    pub(super) fn line(&self, line: usize) -> Option<Range<usize>> {
        let line = self.line_index(line)?;
        Some(
            self.starts[line]
                ..self
                    .starts
                    .get(line + 1)
                    .copied()
                    .unwrap_or(self.text.len()),
        )
    }

    pub(super) fn selection(&self, span: SourceSpan) -> Range<usize> {
        let start = self
            .text
            .floor_char_boundary(span.start.min(self.text.len()));
        if span.start >= span.end {
            return start..start;
        }
        let end = self.text.ceil_char_boundary(span.end.min(self.text.len()));
        start..end.max(start)
    }
}

fn numbered_line_count(starts: &[usize], source_len: usize) -> usize {
    // A start at EOF is a display placeholder, not a numbered line.
    starts.len() - usize::from(starts.last() == Some(&source_len))
}

fn row_at_byte(byte: usize) -> Row {
    Row {
        anchor: ViewAnchor::text(byte),
        cells: Vec::new(),
    }
}

impl Layout<'static> {
    pub(crate) fn from_source(source: Arc<String>, width: u16) -> Self {
        let starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(byte, _)| byte + 1))
            .collect::<Vec<_>>();
        let mut layout = Self::empty();
        let mut cursor = Vec::new();
        #[cfg(test)]
        {
            layout.search_len = source.len();
        }
        let count = numbered_line_count(&starts, source.len());
        let gutter = count.checked_ilog10().map_or(0, |log| log as u16 + 2);
        let gutter = if gutter < width { gutter } else { 0 };
        let width = usize::from(width - gutter);
        for (i, &start) in starts.iter().enumerate() {
            layout.logical_rows.push(layout.rows.len());
            if width == 0 {
                continue;
            }
            let end = starts.get(i + 1).copied().unwrap_or(source.len());
            let original = &source[start..end];
            let content = original
                .strip_suffix("\r\n")
                .or_else(|| original.strip_suffix('\n'))
                .unwrap_or(original);
            if content.is_empty() && start < end {
                cursor.push(CursorCell {
                    row: layout.rows.len(),
                    left: 0,
                    right: 1,
                    source: SourceSpan { start, end: start },
                    search_start: start,
                    search_end: start,
                    whitespace: true,
                    contiguous: true,
                    editable: false,
                    table_cell: None,
                });
            }
            let mut row = row_at_byte(start);
            let mut line = String::new();
            let mut column = 0;
            for (offset, grapheme) in content.grapheme_indices(true) {
                let byte = start + offset;
                let end = byte + grapheme.len();
                let tab = grapheme == "\t";
                let (symbol, cells) = if tab {
                    (" ", 1)
                } else if grapheme.chars().any(char::is_control) {
                    ("�", 1)
                } else {
                    let measured = usize::from(grapheme.cell_width());
                    if measured == 0 || measured > width {
                        ("�", 1)
                    } else {
                        (grapheme, measured)
                    }
                };
                for fragment in 0..if tab { 4 } else { 1 } {
                    if column + cells > width {
                        let mut next = row_at_byte(byte);
                        if fragment > 0 {
                            // Keep physical continuation rows addressable without adding
                            // another cursor stop or another byte to the search text.
                            next.anchor.image_row = fragment;
                        }
                        layout.rows.push(mem::replace(&mut row, next));
                        layout.text.lines.push(Line::raw(mem::take(&mut line)));
                        column = 0;
                    }
                    line.push_str(symbol);
                    let right = if tab {
                        (column + 4).min(width)
                    } else {
                        column + cells
                    };
                    if fragment == 0 {
                        cursor.push(CursorCell {
                            row: layout.rows.len(),
                            left: column,
                            right,
                            source: SourceSpan { start: byte, end },
                            search_start: byte,
                            search_end: end,
                            whitespace: grapheme.chars().all(char::is_whitespace),
                            contiguous: true,
                            editable: true,
                            table_cell: None,
                        });
                    }
                    if fragment > 0
                        && row
                            .cells
                            .last()
                            .is_some_and(|cell| cell.bytes.start == byte)
                    {
                        row.cells.last_mut().unwrap().columns.end += cells;
                    } else {
                        row.cells.push(Cell {
                            bytes: byte..end,
                            columns: column..column + cells,
                        });
                    }
                    column += cells;
                }
            }
            layout.rows.push(row);
            layout.text.lines.push(Line::raw(line));
        }
        layout.logical_rows.push(layout.rows.len());
        layout.cursor = Some(CursorGrid::new(cursor, &source));
        layout.raw = Some(Raw {
            text: source,
            starts,
            gutter,
        });
        layout
    }
}

impl Layout<'_> {
    pub(in crate::ui) fn source_gutter_width(&self) -> u16 {
        self.raw.as_ref().map_or(0, |raw| raw.gutter)
    }

    pub(in crate::ui) fn source_line_number(&self, row: usize) -> Option<usize> {
        let raw = self.raw.as_ref()?;
        let line = self.logical_rows.binary_search(&row).ok()?;
        (*raw.starts.get(line)? < raw.text.len()).then_some(line + 1)
    }

    pub(super) fn raw_row_at(&self, anchor: ViewAnchor) -> usize {
        let first = self
            .rows
            .partition_point(|row| row.anchor.byte < anchor.byte);
        let previous = first.saturating_sub(1);
        if self
            .rows
            .get(first)
            .is_none_or(|row| row.anchor.byte != anchor.byte)
        {
            return previous;
        }
        if anchor.image_row != u16::MAX {
            return self.rows[first..]
                .iter()
                .take_while(|row| row.anchor.byte == anchor.byte)
                .position(|row| row.anchor == anchor)
                .map_or(first, |index| first + index);
        }
        if first > 0
            && self.rows[previous]
                .cells
                .last()
                .is_some_and(|cell| cell.bytes.contains(&anchor.byte))
        {
            previous
        } else {
            first
        }
    }

    /// Resolve a reading or search anchor in the work pane to an original byte.
    pub(crate) fn source_at_anchor(&self, anchor: ViewAnchor) -> Option<usize> {
        if let Some(raw) = &self.raw {
            return Some(
                raw.text
                    .floor_char_boundary(anchor.byte.min(raw.text.len())),
            );
        }
        let doc = self.document.as_deref()?;
        let row = self.row_at(anchor);
        self.rows.get(row)?;
        let logical = self.logical_at(row);
        if let Some(image) = self.images.iter().find(|image| image.rows.contains(&row)) {
            if let Some(diagram) = doc
                .diagram_sources
                .iter()
                .find(|d| d.logical_line == logical)
            {
                let lines = &diagram.source_lines;
                let span = *lines.end() - *lines.start();
                let relative = row - image.rows.start;
                let line = *lines.start()
                    + relative
                        .saturating_mul(span)
                        .div_ceil((image.rows.len() - 1).max(1));
                return doc.source_map.line(line).map(|bytes| bytes.start);
            }
            return doc.source_map.logical_source_start(logical);
        }
        if let Some(cell) = self
            .cursor
            .as_ref()?
            .in_rows(row, row + 1)
            .iter()
            .min_by_key(|c| distance(anchor.byte, c.search_start..c.search_end))
        {
            return Some(
                if cell.contiguous
                    && cell.source.end - cell.source.start == cell.search_end - cell.search_start
                {
                    let byte = anchor.byte.clamp(cell.search_start, cell.search_end - 1);
                    cell.source.start + doc.search_text().floor_char_boundary(byte)
                        - cell.search_start
                } else {
                    cell.source.start
                },
            );
        }
        doc.source_map.logical_source_start(logical).or_else(|| {
            // Paragraph spacers need a nearby source line even though the
            // renderer gives them no selectable cells or source mark.
            (0..doc.line_ranges().len())
                .filter_map(|line| {
                    Some((
                        line.abs_diff(logical),
                        doc.source_map.logical_source_start(line)?,
                    ))
                })
                .min_by_key(|&(distance, _)| distance)
                .map(|(_, source)| source)
        })
    }

    /// Project an original byte into this layout's work-pane search coordinates.
    pub(crate) fn anchor_for_source(&self, source: usize) -> Option<ViewAnchor> {
        if let Some(raw) = &self.raw {
            return Some(ViewAnchor::text(
                raw.text.floor_char_boundary(source.min(raw.text.len())),
            ));
        }
        let doc = self.document.as_deref()?;
        // Locate an original line even when all of it was replaced by a diagram.
        let mut low = 0;
        let mut high = doc.source_positions.len();
        while low < high {
            let mid = usize::midpoint(low, high);
            if doc.source_map.line(mid)?.start <= source {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if let Some(row) = low
            .checked_sub(1)
            .and_then(|line| self.row_in_diagram(line))
        {
            return self.anchor_at(row);
        }
        let grid = self.cursor.as_ref()?;
        let nearest = grid.in_rows(0, self.rows.len()).iter().min_by_key(|c| {
            (
                distance(source, c.source.start..c.source.end),
                c.source.start.abs_diff(source),
            )
        });
        let image = self
            .images
            .iter()
            .filter_map(|image| {
                let logical = self.logical_at(image.rows.start);
                let mark = doc.source_map.logical_source_start(logical)?;
                let end = self.logical_row_end(logical);
                grid.in_rows(image.rows.start, end)
                    .is_empty()
                    .then_some((source.abs_diff(mark), self.rows[image.rows.start].anchor))
            })
            .min_by_key(|&(distance, _)| distance);
        if let Some((gap, anchor)) = image
            && nearest.is_none_or(|c| gap < distance(source, c.source.start..c.source.end))
        {
            return Some(anchor);
        }
        if let Some(cell) = nearest {
            let byte = if cell.contiguous
                && cell.source.end - cell.source.start == cell.search_end - cell.search_start
                && (cell.source.start..cell.source.end).contains(&source)
            {
                doc.search_text()
                    .floor_char_boundary(cell.search_start + source - cell.source.start)
            } else {
                cell.search_start
            };
            return Some(ViewAnchor::text(byte));
        }
        self.anchor_at(0)
    }

    fn logical_at(&self, row: usize) -> usize {
        self.logical_rows
            .partition_point(|&start| start <= row)
            .saturating_sub(1)
    }
}

fn distance(byte: usize, range: Range<usize>) -> usize {
    byte.abs_diff(byte.clamp(range.start, range.end - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        markdown::{MarkdownRenderer, tui_markdown::TuiMarkdown},
        terminal::ImageMode,
    };

    #[test]
    fn raw_draws_literal_markdown_without_styles_tables_or_images() {
        let raw = "# **Heading**\n![cap](x.png)\n| A | B |\n|---|---|\n| 1 | 2 |";
        let layout = Layout::from_source(Arc::new(raw.to_owned()), 40);
        let lines: Vec<_> = layout.text().lines.iter().map(Line::to_string).collect();
        assert_eq!(lines, raw.lines().collect::<Vec<_>>());
        assert_eq!(layout.body_search_text(), raw);
        assert!(layout.images.is_empty());
        assert!(
            layout
                .text()
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.style == ratatui::style::Style::default())
        );
    }

    #[test]
    fn raw_tabs_wrap_without_duplicate_stops_and_wide_glyphs_fit_narrow_rows() {
        let raw = "A\t界e\u{301}\x1b\r\n\r\nZ\n";
        let layout = Layout::from_source(Arc::new(raw.to_owned()), 1);
        let lines: Vec<_> = layout.text().lines.iter().map(Line::to_string).collect();
        assert_eq!(
            lines,
            ["A", " ", " ", " ", " ", "�", "e\u{301}", "�", "", "Z", ""]
        );
        let grid = layout.cursor_grid().unwrap();
        let stops: Vec<_> = grid
            .in_rows(0, layout.len())
            .iter()
            .map(|c| (c.row, &raw[c.source.start..c.source.end]))
            .collect();
        assert_eq!(
            stops,
            [
                (0, "A"),
                (1, "\t"),
                (5, "界"),
                (6, "e\u{301}"),
                (7, "\x1b"),
                (8, ""),
                (9, "Z")
            ]
        );
        for row in 0..layout.len() {
            assert_eq!(layout.row_at(layout.anchor_at(row).unwrap()), row);
        }
        assert_eq!(layout.row_for_source_line(1), Some(8));
        let anchor = layout.cursor_for_source_line(1).unwrap();
        let start = raw.find("\r\n\r\n").unwrap() + 2;
        assert_eq!((anchor.row, anchor.left, anchor.right), (8, 0, 1));
        assert_eq!(anchor.source, SourceSpan { start, end: start });
        assert_eq!((anchor.search_start, anchor.search_end), (start, start));
        assert!(!anchor.editable);
        assert!(layout.rows()[8].cells.is_empty());
        assert_eq!(layout.row_for_source_line(2), Some(9));
        assert_eq!(layout.source_line_anchor_at(4), Some(0));
        assert_eq!(layout.source_line_anchor_at(9), raw.find('Z'));
        assert_eq!(layout.row_at(ViewAnchor::text(1)), 1);
    }

    #[test]
    fn raw_source_line_targets_clamp_to_the_start_of_the_last_real_line() {
        for (raw, start, trailing_newline) in [
            ("abcd\nwxyz", 5, false),
            ("abcd\nwxyz\n", 5, true),
            ("abcd\r\nwxyz\r\n", 6, true),
        ] {
            for (width, row, eof_row) in [(4, 2, 4), (40, 1, 2)] {
                let layout = Layout::from_source(Arc::new(raw.to_owned()), width);
                assert_eq!(layout.source_line_number(0), Some(1));
                assert_eq!(layout.source_line_number(row), Some(2));
                if width == 4 {
                    assert_eq!(layout.source_line_number(row + 1), None);
                }
                for line in [1, 2, usize::MAX] {
                    assert_eq!(layout.row_for_source_line(line), Some(row));
                    let cursor = layout.cursor_for_source_line(line).unwrap();
                    assert_eq!((cursor.row, cursor.left), (row, 0));
                    assert_eq!(
                        cursor.source,
                        SourceSpan {
                            start,
                            end: start + 1,
                        }
                    );
                }
                assert_eq!(layout.len(), eof_row + usize::from(trailing_newline));
                if trailing_newline {
                    assert_eq!(layout.source_line_number(eof_row), None);
                    assert_eq!(layout.anchor_at(eof_row), Some(ViewAnchor::text(raw.len())));
                    assert_eq!(layout.text().lines[eof_row].to_string(), "");
                }
            }
        }
    }

    #[test]
    fn raw_source_line_targets_can_reach_a_final_real_empty_line() {
        for (raw, start, line) in [("\n", 0, 0), ("A\n\n", 2, 1), ("A\r\n\r\n", 3, 1)] {
            let layout = Layout::from_source(Arc::new(raw.to_owned()), 40);
            assert_eq!(layout.source_line_number(line), Some(line + 1));
            assert_eq!(layout.source_line_number(line + 1), None);
            for target in [line, line + 1, usize::MAX] {
                assert_eq!(layout.row_for_source_line(target), Some(line));
                let cursor = layout.cursor_for_source_line(target).unwrap();
                assert_eq!(cursor.row, line);
                assert_eq!(cursor.source, SourceSpan { start, end: start });
                assert!(cursor.is_line_anchor());
            }
        }
    }

    #[test]
    fn raw_empty_source_renders_a_placeholder_without_a_number_or_target() {
        let layout = Layout::from_source(Arc::new(String::new()), 40);
        assert_eq!(layout.len(), 1);
        assert_eq!(layout.text().lines[0].to_string(), "");
        assert_eq!(layout.source_line_number(0), None);
        assert_eq!(layout.source_gutter_width(), 0);
        for line in [0, usize::MAX] {
            assert_eq!(layout.row_for_source_line(line), None);
            assert!(layout.cursor_for_source_line(line).is_none());
        }
    }

    #[test]
    fn raw_anchors_require_a_real_empty_line_and_nonzero_width() {
        for (raw, expected_rows) in [
            ("", &[][..]),
            ("A\n", &[][..]),
            ("A\n\n", &[1][..]),
            ("\n\r\n\t\n  \n", &[0, 1][..]),
        ] {
            for width in [0, 40] {
                let layout = Layout::from_source(Arc::new(raw.to_owned()), width);
                let rows = layout
                    .cursor_grid()
                    .unwrap()
                    .in_rows(0, layout.len())
                    .iter()
                    .filter(|cell| cell.is_line_anchor())
                    .map(|cell| cell.row)
                    .collect::<Vec<_>>();
                assert_eq!(rows, if width == 0 { &[] } else { expected_rows });
                assert_eq!(layout.body_search_text(), raw);
            }
        }
    }

    #[test]
    fn raw_selection_search_keeps_tabs_crlf_and_markdown() {
        let raw = "**e\u{301}**\t\r\n\r\n[Z](here)\r\n";
        for width in [0, 1, 40] {
            let layout = Layout::from_source(Arc::new(raw.to_owned()), width);
            assert_eq!(layout.body_search_text(), raw);
            let middle = SourceSpan {
                start: 2,
                end: raw.find(']').unwrap(),
            };
            assert_eq!(
                layout.selection_query(middle, false),
                Some(("e\u{301}**\t\r\n\r\n[Z".into(), middle.start..middle.end))
            );
            let query = "\t\r\n\r\n[";
            let hits = layout.selection_matches(query);
            let start = raw.find(query).unwrap();
            assert_eq!(
                hits,
                [crate::app::TextHit::plain(start..start + query.len())]
            );
        }
    }

    #[test]
    fn raw_anchors_are_byte_precise_across_wraps_empty_lines_and_width_zero() {
        let raw = "abc界e\u{301}\r\n\r\nlast";
        for width in [0, 1, 3, 40] {
            let layout = Layout::from_source(Arc::new(raw.to_owned()), width);
            for byte in raw.char_indices().map(|(byte, _)| byte).chain([raw.len()]) {
                let anchor = layout.anchor_for_source(byte).unwrap();
                assert_eq!(anchor, ViewAnchor::text(byte));
                assert_eq!(layout.source_at_anchor(anchor), Some(byte));
            }
            assert_eq!(layout.anchor_for_source(4), Some(ViewAnchor::text(3)));
            assert_eq!(
                layout.source_at_anchor(ViewAnchor::text(usize::MAX)),
                Some(raw.len())
            );
        }
        let empty = Layout::from_source(Arc::new(String::new()), 1);
        assert_eq!(empty.anchor_at(0), Some(ViewAnchor::text(0)));
        assert_eq!(empty.cursor_grid().unwrap().in_rows(0, 1).len(), 0);
    }

    #[test]
    fn formatted_anchors_round_trip_text_and_snap_removed_markup_locally() {
        let source = "intro **e\u{301}mpha** end\n\nsecond";
        let document = TuiMarkdown.render(source, 7);
        for width in [7, 40] {
            let layout = Layout::at_width(&document, width);
            for (original, rendered) in [("mpha", "mpha"), ("\u{301}", "\u{301}"), ("cond", "cond")]
            {
                let original = source.find(original).unwrap();
                let rendered = document.search_text().find(rendered).unwrap();
                let anchor = ViewAnchor::text(rendered);
                assert_eq!(layout.anchor_for_source(original), Some(anchor));
                assert_eq!(layout.source_at_anchor(anchor), Some(original));
            }
            let closing = source.find("** end").unwrap();
            let near = layout.anchor_for_source(closing).unwrap();
            assert_eq!(layout.source_at_anchor(near), Some(closing - 1));
        }
    }

    #[test]
    fn formatted_table_anchors_follow_the_mapped_column_not_visual_row_order() {
        let source = "| Left column that wraps | Right |\n| --- | --- |\n| aaaaa | bbbbb |";
        let document = TuiMarkdown.render(source, 15);
        let layout = Layout::new(&document);
        for part in ["that", "ght", "bbb"] {
            let byte = source.find(part).unwrap();
            let anchor = layout.anchor_for_source(byte).unwrap();
            assert_eq!(layout.source_at_anchor(anchor), Some(byte));
            assert!(
                layout.rows()[layout.row_at(anchor)]
                    .cells_for(anchor.byte..anchor.byte + 1)
                    .next()
                    .is_some()
            );
        }
    }

    #[test]
    fn formatted_diagram_image_anchor_falls_back_to_original_line() {
        let source = "Before\n\n```mermaid\r\nflowchart TD\r\n A --> B\r\n```\n\nAfter\n";
        let resources = TuiMarkdown.resources(source);
        let doc = TuiMarkdown.render_with_diagrams(source, 40, &resources, &[(0, Some(0))]);
        let layout = Layout::with_images(
            &doc,
            40,
            &[Some(image::DynamicImage::new_rgb8(10, 100))],
            ImageMode::Kitty {
                cell_width: 10,
                cell_height: 20,
            },
        );
        let line_start = source.find(" A --> B").unwrap();
        let anchor = layout.anchor_for_source(line_start + 1).unwrap();
        assert_eq!(
            layout.row_at(anchor),
            layout.row_for_source_line(4).unwrap()
        );
        assert_eq!(layout.source_at_anchor(anchor), Some(line_start));
    }
}
