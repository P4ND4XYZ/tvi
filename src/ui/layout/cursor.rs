use crate::{
    app::{CursorCell, CursorGrid},
    markdown::{RenderedMarkdown, TableLine},
};

use super::Layout;

pub(super) fn build(layout: &Layout<'_>, document: &RenderedMarkdown) -> CursorGrid {
    let mut cells = Vec::new();
    let mut tables = document.tables.iter().peekable();
    for (line, rows) in layout.logical_rows.windows(2).enumerate() {
        let start = document.line_ranges()[line].start;
        while tables
            .peek()
            .is_some_and(|table| line >= table.start + table.lines.len())
        {
            tables.next();
        }
        let shape = tables
            .peek()
            .and_then(|table| table.lines.get(line.checked_sub(table.start)?));
        let columns = match shape {
            Some(TableLine::Cells(borders)) => {
                let mut offset = 0;
                let mut offsets = vec![0];
                for span in &document.text().lines[line].spans {
                    offset += span.content.len();
                    offsets.push(offset);
                }
                borders
                    .windows(2)
                    .map(|pair| offsets[pair[0] + 1]..offsets[pair[1]])
                    .collect()
            }
            _ => Vec::new(),
        };
        for row in rows[0]..rows[1] {
            for cell in &layout.rows[row].cells {
                let bytes = cell.bytes.start - start..cell.bytes.end - start;
                if let Some(source) = document.source_map.span(line, bytes.clone()) {
                    let table_cell = columns
                        .iter()
                        .position(|col| col.start <= bytes.start && bytes.end <= col.end)
                        .map(|col| (line, col));
                    let image_path =
                        document
                            .source_map
                            .image_paths
                            .get(&line)
                            .is_some_and(|paths| {
                                paths
                                    .iter()
                                    .any(|r| r.start < bytes.end && bytes.start < r.end)
                            });
                    let contiguous =
                        document.source_map.contiguous_span(line, bytes.clone()) == Some(source);
                    cells.push(CursorCell {
                        row,
                        left: cell.columns.start,
                        right: cell.columns.end,
                        source,
                        search_start: cell.bytes.start,
                        search_end: cell.bytes.end,
                        whitespace: document.search_text()[cell.bytes.clone()]
                            .chars()
                            .all(char::is_whitespace),
                        contiguous,
                        editable: contiguous
                            && !image_path
                            && (shape.is_none() || table_cell.is_some())
                            && !document.source_map.protected(line, &bytes),
                        table_cell,
                    });
                }
            }
        }
    }
    CursorGrid::new(cells, document.search_text())
}
