use crate::{
    app::{CursorCell, CursorGrid},
    markdown::RenderedMarkdown,
};

use super::Layout;

pub(super) fn build(layout: &Layout<'_>, document: &RenderedMarkdown) -> CursorGrid {
    let mut cells = Vec::new();
    for (line, rows) in layout.logical_rows.windows(2).enumerate() {
        let start = document.line_ranges()[line].start;
        for row in rows[0]..rows[1] {
            for cell in &layout.rows[row].cells {
                if let Some(source) = document
                    .source_map
                    .span(line, cell.bytes.start - start..cell.bytes.end - start)
                {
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
                    });
                }
            }
        }
    }
    CursorGrid::new(cells, document.search_text())
}
