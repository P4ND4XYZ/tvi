use std::{ops::Range, sync::Arc};

use super::Layout;
use crate::markdown::{RenderedMarkdown, SourceSpan, TableLine};

/// Copy text together with the display byte runs that contributed to it.
#[derive(Default)]
struct BodyText {
    text: String,
    // Logical text range and its corresponding first display byte. Inserted
    // separators have no display bytes and must never paint a table border.
    runs: Vec<(Range<usize>, usize)>,
}

impl BodyText {
    fn map(&mut self, local: Range<usize>, display: usize) {
        if let Some((last, start)) = self.runs.last_mut()
            && last.end == local.start
            && *start + last.len() == display
        {
            last.end = local.end;
        } else {
            self.runs.push((local, display));
        }
    }

    fn push(&mut self, s: &str, display: usize) {
        let start = self.text.len();
        self.text.push_str(s);
        self.map(start..self.text.len(), display);
    }

    fn append(&mut self, other: Self) {
        let start = self.text.len();
        self.text.push_str(&other.text);
        for (r, display) in other.runs {
            self.map(start + r.start..start + r.end, display);
        }
    }

    fn bounds(&self) -> Option<Range<usize>> {
        let (_, first) = self.runs.first()?;
        let (last, end) = self.runs.last()?;
        Some(*first..end + last.len())
    }

    /// Intersect a match with the first and last mapped runs. Separators
    /// between them are logical text only.
    fn hit_bounds(&self, query: Range<usize>) -> Option<(Range<usize>, bool)> {
        let first = self.runs.partition_point(|(r, _)| r.end <= query.start);
        let end = self.runs.partition_point(|(r, _)| r.start < query.end);
        let parts = self.runs.get(first..end)?;
        let (a, start) = parts.first()?;
        let (b, last) = parts.last()?;
        Some((
            start + query.start.saturating_sub(a.start)..last + (query.end.min(b.end) - b.start),
            parts.len() > 1,
        ))
    }
}

// Linear-time overlapping literal matches. A selected occurrence of "aa"
// inside "aaa" must be findable even when it starts at the second character.
fn overlapping_starts<'a>(text: &'a str, query: &'a str) -> impl Iterator<Item = usize> + 'a {
    let needle = query.as_bytes();
    debug_assert!(!needle.is_empty());
    let mut prefix = vec![0; needle.len()];
    let mut matched = 0;
    for i in 1..needle.len() {
        while matched > 0 && needle[i] != needle[matched] {
            matched = prefix[matched - 1];
        }
        if needle[i] == needle[matched] {
            matched += 1;
        }
        prefix[i] = matched;
    }
    matched = 0;
    text.bytes().enumerate().filter_map(move |(i, b)| {
        while matched > 0 && b != needle[matched] {
            matched = prefix[matched - 1];
        }
        if b == needle[matched] {
            matched += 1;
        }
        if matched != needle.len() {
            return None;
        }
        matched = prefix[matched - 1];
        Some(i + 1 - needle.len())
    })
}

impl Layout<'_> {
    /// 選択された書記素は実際のレイアウトから、順序と区切りは折り返し前の本文から得る。
    pub(crate) fn visual_copy_text(
        &self,
        selection: SourceSpan,
        linewise: bool,
        trailing_newline: bool,
    ) -> String {
        if let Some(raw) = &self.raw {
            let bytes = raw.selection(selection);
            let text = &raw.text[bytes];
            return if linewise && !trailing_newline {
                text.strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix('\n'))
                    .unwrap_or(text)
                    .to_owned()
            } else {
                text.to_owned()
            };
        }
        let mut body = self.selected_body(selection, linewise).text;
        if !body.is_empty() && linewise && trailing_newline {
            body.push('\n');
        }
        body
    }

    pub(super) fn selection_query(
        &self,
        span: SourceSpan,
        linewise: bool,
    ) -> Option<(String, Range<usize>)> {
        if let Some(raw) = &self.raw {
            let bytes = raw.selection(span);
            return (!bytes.is_empty()).then(|| (raw.text[bytes.clone()].to_owned(), bytes));
        }
        let body = self.selected_body(span, linewise);
        let bounds = body.bounds()?;
        Some((body.text, bounds))
    }

    pub(super) fn selection_matches(&self, query: &str) -> Vec<crate::app::TextHit> {
        if query.is_empty() {
            return Vec::new();
        }
        if let Some(raw) = &self.raw {
            return overlapping_starts(&raw.text, query)
                .map(|start| crate::app::TextHit::plain(start..start + query.len()))
                .collect();
        }
        let Some(grid) = self.cursor.as_ref() else {
            return Vec::new();
        };
        let body = self.selected_body(
            SourceSpan {
                start: 0,
                end: usize::MAX,
            },
            true,
        );
        let mut cells: Vec<_> = grid.in_rows(0, usize::MAX).iter().collect();
        cells.sort_unstable_by_key(|cell| cell.search_start);
        let display: Arc<[Range<usize>]> = body.runs.iter().map(|(r, d)| *d..d + r.len()).collect();
        // Exclude decoration, including a selectable fallback image path removed by copy.
        let mut run = 0;
        cells.retain(|cell| {
            while run < display.len() && display[run].end <= cell.search_start {
                run += 1;
            }
            display.get(run).is_some_and(|r| r.start < cell.search_end)
        });
        overlapping_starts(&body.text, query)
            .filter_map(|start| {
                let (bounds, several_runs) = body.hit_bounds(start..start + query.len())?;
                let i = cells.partition_point(|c| c.search_end <= bounds.start);
                let first = cells.get(i).filter(|c| c.search_start < bounds.end)?;
                Some(crate::app::TextHit::mapped(
                    bounds,
                    first.search_start,
                    several_runs.then(|| display.clone()),
                ))
            })
            .collect()
    }

    fn selected_body(&self, selection: SourceSpan, linewise: bool) -> BodyText {
        let (Some(doc), Some(grid)) = (self.document.as_deref(), &self.cursor) else {
            return BodyText::default();
        };
        let mut result = BodyText::default();
        let mut has_body = false;
        let mut blank_lines = 0;
        let mut tables = doc.tables.iter().peekable();
        for (row, physical) in self.logical_rows.windows(2).enumerate() {
            while tables
                .peek()
                .is_some_and(|t| row >= t.start + t.lines.len())
            {
                tables.next();
            }
            let shape = tables
                .peek()
                .and_then(|t| t.lines.get(row.checked_sub(t.start)?));
            if matches!(shape, Some(TableLine::Rule(_))) {
                continue;
            }
            let bytes = &doc.line_ranges()[row];
            let text = &doc.search_text()[bytes.clone()];
            let cells = grid.in_rows(physical[0], physical[1]);
            if text.is_empty()
                || (cells.is_empty() && doc.source_map.quote_spacers.binary_search(&row).is_ok())
            {
                // 画像の占有行と、段落やコードの空行は別物。
                if doc
                    .images
                    .binary_search_by_key(&row, |image| image.line)
                    .is_err()
                {
                    blank_lines += 1;
                }
                continue;
            }
            let image_paths = doc.source_map.image_paths.get(&row);
            let mut ranges: Vec<_> = cells
                .iter()
                .filter(|cell| cell.source.intersects(selection))
                .map(|cell| cell.search_start - bytes.start..cell.search_end - bytes.start)
                .filter(|r| {
                    !image_paths
                        .is_some_and(|paths| paths.iter().any(|path| path.contains(&r.start)))
                })
                .collect();
            link_delimiters(doc, row, selection, &mut ranges);
            has_body |= !ranges.is_empty();
            ranges.sort_unstable_by_key(|r| r.start);
            let content = if let Some(TableLine::Cells(borders)) = shape {
                let Some(content) =
                    table_row(doc, row, borders, text, &ranges, selection, linewise)
                else {
                    continue;
                };
                if content.text.is_empty() {
                    // A selected one-column table row with an empty cell is
                    // an empty TSV record, not an unselected or decoration row.
                    blank_lines += 1;
                    continue;
                }
                content
            } else {
                join_text(text, &ranges, bytes.start)
            };
            if !content.text.is_empty() {
                if !result.text.is_empty() {
                    result
                        .text
                        .extend(std::iter::repeat_n('\n', blank_lines + 1));
                }
                blank_lines = 0;
                result.append(content);
            }
        }
        if !has_body {
            return BodyText::default();
        }
        result
    }
}

// Delimiters aren't selectable on their own. Include the opening delimiter
// when crossing from label to URL, and close a complete suffix. Selecting
// just the URL (including its last character) still yields the bare URL.
fn link_delimiters(
    doc: &RenderedMarkdown,
    row: usize,
    selection: SourceSpan,
    ranges: &mut Vec<Range<usize>>,
) {
    for (suffix, source) in doc.source_map.link_suffixes(row) {
        if !selection.intersects(source) {
            continue;
        }
        let dest = suffix.start + 2..suffix.end - 1;
        let start = doc.source_map.span(row, dest.start..dest.start + 1);
        if selection.end >= source.end && start.is_none_or(|first| selection.start < first.start) {
            ranges.push(suffix.clone());
            continue;
        }
        if let Some(first) = start {
            let crosses_start = selection.start < first.start && selection.end > first.start;
            if crosses_start {
                ranges.push(suffix.start..dest.start);
            }
            if (crosses_start || selection.end >= source.end)
                && ranges.iter().any(|r| r.end == dest.end)
            {
                ranges.push(dest.end..suffix.end);
            }
        }
    }
}

fn table_row(
    doc: &RenderedMarkdown,
    row: usize,
    borders: &[usize],
    text: &str,
    selected: &[Range<usize>],
    selection: SourceSpan,
    linewise: bool,
) -> Option<BodyText> {
    let source = doc
        .source_map
        .table_source_lines
        .get(&row)
        .and_then(|&line| doc.source_map.line(line))?;
    if selection.end <= source.start || selection.start >= source.end {
        return None;
    }
    let spans = &doc.text().lines[row].spans;
    let mut offset = 0;
    let mut offsets = spans
        .iter()
        .map(|s| {
            let start = offset;
            offset += s.content.len();
            start
        })
        .collect::<Vec<_>>();
    offsets.push(offset);
    let cells: Vec<_> = borders
        .windows(2)
        .map(|pair| {
            let start = offsets[pair[0] + 1];
            let end = offsets[pair[1]];
            let first = selected.partition_point(|r| r.end <= start);
            let last = selected.partition_point(|r| r.start < end);
            join_text(text, &selected[first..last], doc.line_ranges()[row].start)
        })
        .collect();
    let left = if linewise || selection.start <= source.start {
        Some(0)
    } else {
        cells.iter().position(|cell| !cell.text.is_empty())
    };
    let right = if linewise || selection.end >= source.end {
        cells.len().checked_sub(1)
    } else {
        cells.iter().rposition(|cell| !cell.text.is_empty())
    };
    match (left, right) {
        (Some(first), Some(last)) if first <= last => {
            let mut row = BodyText::default();
            for (i, cell) in cells
                .into_iter()
                .skip(first)
                .take(last - first + 1)
                .enumerate()
            {
                if i > 0 {
                    row.text.push('\t');
                }
                row.append(cell);
            }
            Some(row)
        }
        _ => None,
    }
}

// Join only genuine display spaces between selected graphemes (soft breaks
// and normalized multiline code); prefixes, markup and ANSI styles aren't text.
fn join_text(text: &str, selected: &[Range<usize>], base: usize) -> BodyText {
    let mut out = BodyText::default();
    let mut end = None;
    for range in selected {
        let start = if let Some(previous) = end {
            if range.start > previous && text[previous..range.start].bytes().all(|b| b == b' ') {
                out.push(&text[previous..range.start], base + previous);
            }
            range.start.max(previous)
        } else {
            range.start
        };
        if start < range.end {
            out.push(&text[start..range.end], base + start);
            end = Some(range.end);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        markdown::{MarkdownRenderer, tui_markdown::TuiMarkdown},
        terminal::ImageMode,
    };

    fn span(source: &str, part: &str) -> SourceSpan {
        let start = source.find(part).unwrap();
        SourceSpan {
            start,
            end: start + part.len(),
        }
    }

    #[test]
    fn visible_links_include_delimiters_only_when_the_selection_crosses_them() {
        let source = "[使い方](guide.md) [同名](guide.md)";
        let document = TuiMarkdown.render(source, 7);
        let layout = Layout::new(&document);
        for (part, expected) in [
            ("使い方", "使い方"),
            ("guide.md", "guide.md"),
            ("使い方](guide.md", "使い方 (guide.md)"),
            ("方](gui", "方 (gui"),
            ("de.md) [同", "de.md) 同"),
            (source, "使い方 (guide.md) 同名 (guide.md)"),
        ] {
            assert_eq!(
                layout.visual_copy_text(span(source, part), false, false),
                expected,
                "{part}"
            );
        }
    }

    #[test]
    fn tables_copy_in_logical_cell_order_with_empty_fields_and_partial_endpoints() {
        let source =
            "| A | B | C |\r\n|---|---|---|\r\n| | ten│letters | |\r\n| last | | fin |\r\n";
        let document = TuiMarkdown.render(source, 15);
        for width in [15, 80] {
            let layout = Layout::at_width(&document, width);
            for (part, linewise, expected) in [
                (source, true, "A\tB\tC\n\tten│letters\t\nlast\t\tfin\n"),
                ("B | C |\r\n|---|---|---|\r\n| | ten", false, "B\tC\n\tten"),
                (
                    "n│letters | |\r\n| last | | fi",
                    false,
                    "n│letters\t\nlast\t\tfi",
                ),
                ("│let", false, "│let"),
                ("| | ten│letters | |\r\n", true, "\tten│letters\t\n"),
            ] {
                assert_eq!(
                    layout.visual_copy_text(span(source, part), linewise, linewise),
                    expected,
                    "width {width}, {part}"
                );
            }
        }
    }

    #[test]
    fn single_column_table_keeps_an_empty_record_between_selected_rows() {
        let source = "| title |\n| --- |\n| |\n| last |\n";
        let document = TuiMarkdown.render(source, 16);
        let layout = Layout::new(&document);
        assert_eq!(
            layout.visual_copy_text(span(source, source), true, true),
            "title\n\nlast\n"
        );
    }

    #[test]
    fn paragraph_breaks_entities_and_graphemes_are_not_screen_rows_or_markdown_source() {
        let source = "日本 **e**\u{301} &amp;\n続き  \n別行\n\n最終";
        let document = TuiMarkdown.render(source, 5);
        for width in [5, 80] {
            let layout = Layout::at_width(&document, width);
            assert_eq!(
                layout.visual_copy_text(span(source, source), false, false),
                "日本 e\u{301} & 続き\n別行\n\n最終"
            );
            assert_eq!(
                layout.visual_copy_text(span(source, "e**\u{301}"), false, false),
                "e\u{301}"
            );
            assert_eq!(
                layout.visual_copy_text(span(source, "最終"), true, false),
                "最終"
            );
        }
    }

    #[test]
    fn quoted_fenced_code_keeps_empty_lines() {
        let source = "> ```\n> A\n>\n> B\n> ```";
        let document = TuiMarkdown.render(source, 12);
        let layout = Layout::new(&document);
        assert_eq!(
            layout.visual_copy_text(span(source, "A\n>\n> B"), false, false),
            "A\n\nB"
        );
    }

    #[test]
    fn blank_quoted_paragraphs_are_separators_not_copyable_prefixes() {
        let source = "> first\n>\n> second\n";
        let document = TuiMarkdown.render(source, 20);
        let layout = Layout::new(&document);
        assert_eq!(
            layout.visual_copy_text(span(source, source), true, true),
            "first\n\nsecond\n"
        );
    }

    #[test]
    fn fenced_code_keeps_literal_indent_blank_lines_and_whitespace_only_selections() {
        let source = "```text\r\n\tfirst\r\n\r\n  last\r\n```";
        let document = TuiMarkdown.render(source, 5);
        let layout = Layout::new(&document);
        assert_eq!(
            layout.visual_copy_text(span(source, source), false, false),
            "    first\n\n  last"
        );
        assert_eq!(
            layout.visual_copy_text(span(source, "  "), false, false),
            "  "
        );
        assert_eq!(
            layout.visual_copy_text(span(source, "\tfirst\r\n"), true, true),
            "    first\n"
        );
    }

    #[test]
    fn images_copy_only_the_visible_caption_or_rendered_code() {
        let source = "![Caption](one.png)\n\n![](two.png)\n\n```mermaid\nflowchart TD\n```";
        let resources = TuiMarkdown.resources(source);
        for (mode, diagram, images, expected_code) in [
            (ImageMode::Text, None, vec![None, None], "flowchart TD"),
            (
                ImageMode::Kitty {
                    cell_width: 10,
                    cell_height: 20,
                },
                Some(2),
                vec![Some(image::DynamicImage::new_rgb8(10, 40)); 3],
                "",
            ),
        ] {
            let doc = TuiMarkdown.render_with_diagrams(source, 20, &resources, &[(0, diagram)]);
            let layout = Layout::with_images(&doc, 20, &images, mode);
            for (part, expected) in [
                ("![Caption](one.png)", "Caption"),
                ("![](two.png)", ""),
                ("flowchart TD", expected_code),
            ] {
                assert_eq!(
                    layout.visual_copy_text(span(source, part), false, false),
                    expected
                );
            }
        }
    }
}
