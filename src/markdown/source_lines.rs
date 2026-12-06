use std::{borrow::Cow, collections::HashMap, ops::Range};

use pulldown_cmark::{CodeBlockKind, CowStr, Event, LinkType, Tag, TagEnd};
use ratatui::{style::Modifier, text::Text};

use super::{
    DiagramSource, SourceMap,
    source_map::{
        CodeContainers, Position, borrowed_range, escaped_punctuation, map_code, map_destination,
        map_text, normalized_len,
    },
    table::BORDER_MARKER,
    tui_markdown::{CODE_CLOSE, CODE_OPEN, DIAGRAM_FENCE, GENERATED, IMAGE, LINK, QUOTE, parser},
};

// tui-markdown does not expose offsets. Match its intact event spans in order,
// and use the adapter's structural markers for buffered tables and code blocks.
// Coordinates are in the normalized logical text, before width-dependent layout.
pub(super) fn collect(
    source: &str,
    text: &Text<'_>,
) -> (Vec<Option<Position>>, Vec<DiagramSource>, SourceMap) {
    let starts: Vec<_> = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(byte, _)| byte + 1))
        .filter(|&byte| byte < source.len())
        .collect();
    let mut positions = vec![None; starts.len()];
    let mut diagram_sources = Vec::new();
    let mut display = Display::new(text);
    let mut map = SourceMap::new(text.lines.len());
    // Empty paragraphs/code rows inside a quote still carry renderer prefixes.
    map.quote_spacers = text
        .lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| {
            (line.style.add_modifier.contains(QUOTE)
                && line.spans.iter().all(|span| {
                    span.content.is_empty() || matches!(&span.content, Cow::Borrowed(">" | " "))
                }))
            .then_some(row)
        })
        .collect();
    let mut events = parser(source).into_offset_iter();
    let mut links = Vec::new();
    let mut images = Vec::new();
    let mut lists = Vec::<Option<u64>>::new();
    let mut metadata = false;
    let mut table = None;
    let mut code_containers = CodeContainers::default();
    while let Some((event, range)) = events.next() {
        let first = source_line(&starts, range.start);
        let last = source_line(&starts, range.end.saturating_sub(1));
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                diagram_sources.extend(display.code_block(
                    kind,
                    range,
                    &mut events,
                    &starts,
                    &mut positions,
                    source,
                    &mut map,
                ));
            }
            Event::Start(Tag::Table(_)) => {
                let rows = display.table_rows();
                let after = display.cursor;
                table = Some((rows.into_iter(), None::<Range<usize>>, after));
                display.limit = 0;
            }
            Event::Start(Tag::TableHead | Tag::TableRow) => {
                if let Some((rows, cells, _)) = table.as_mut() {
                    if let Some(row) = rows.next() {
                        map.table_source_lines.insert(row, first);
                        anchor(&mut positions, first, Some((row, 0)));
                        map.mark_row(Some((row, 0)), range.start);
                        *cells = Some(display.line_starts[row]..display.line_starts[row + 1]);
                    } else {
                        *cells = None;
                    }
                }
            }
            Event::Start(Tag::TableCell) => {
                if let Some((_, cells, _)) = table.as_mut() {
                    display.limit = 0;
                    if let Some(cells) = cells
                        && let Some((start, end)) = display.next_table_cell(cells)
                    {
                        display.cursor = start;
                        display.limit = end;
                    }
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some((_, _, after)) = table.take() {
                    display.cursor = after;
                    display.limit = display.spans.len();
                }
            }
            event @ (Event::Text(_) | Event::Html(_)) => {
                let (value, html) = match event {
                    Event::Text(value) => (value, false),
                    Event::Html(value) => (value, true),
                    _ => unreachable!(),
                };
                let raw = borrowed_range(source, &value)
                    .filter(|raw| range.start <= raw.start && raw.end <= range.end)
                    .unwrap_or_else(|| range.clone());
                let literal_lines = source[raw.clone()].lines().eq(value.lines());
                let mut parts = source[raw.clone()].split_inclusive('\n');
                let mut start = raw.start;
                for (index, part) in value.lines().enumerate() {
                    let raw_part = parts.next().unwrap_or_default();
                    if !part.is_empty() || source[range.clone()].starts_with('\n') {
                        let position = display.find_content(part, source);
                        anchor(&mut positions, (first + index).min(last), position);
                        map.mark_row(position, start);
                        if let Some((row, byte)) = position {
                            if literal_lines {
                                map.literal(row, byte, part, start);
                                if escaped_punctuation(source, start) {
                                    map.protect(row, byte..byte + 1);
                                }
                            } else if value.as_ref() == part {
                                map_text(&mut map, row, byte, part, source, raw.clone());
                            }
                            if html {
                                map.protect(row, byte..byte + normalized_len(part));
                            }
                        }
                    }
                    start += raw_part.len();
                }
            }
            Event::Code(value) => {
                if let Some((row, byte)) = display.find_content(&value, source) {
                    anchor(&mut positions, first, Some((row, byte)));
                    map.mark_row(Some((row, byte)), range.start);
                    let mapped = map_code(
                        &mut map,
                        (row, byte),
                        &value,
                        source,
                        range.clone(),
                        &code_containers,
                        table.is_some(),
                    );
                    if let Some(pieces) = mapped {
                        for (raw, offset) in pieces {
                            let line = source_line(&starts, raw);
                            if line > first {
                                anchor(&mut positions, line, Some((row, byte + offset)));
                            }
                        }
                    } else if first < last {
                        for (index, offset) in code_continuations(&source[range], &value) {
                            anchor(&mut positions, first + index, Some((row, byte + offset)));
                        }
                    }
                }
            }
            event @ (Event::InlineHtml(_) | Event::InlineMath(_)) => {
                let value = match event {
                    Event::InlineHtml(value) => value.into_string(),
                    Event::InlineMath(value) => format!("${value}$"),
                    _ => unreachable!(),
                };
                if let Some((row, byte)) = display.find_content(&value, source) {
                    anchor(&mut positions, first, Some((row, byte)));
                    map.mark_row(Some((row, byte)), range.start);
                    if source[range.clone()] == value {
                        map.literal(row, byte, &value, range.start);
                        map.protect(row, byte..byte + normalized_len(&value));
                    }
                    for (index, (offset, _)) in value.match_indices('\n').enumerate() {
                        let offset = offset + 1;
                        if offset < value.len() && first + index < last {
                            anchor(
                                &mut positions,
                                first + index + 1,
                                Some((row, byte + normalized_len(&value[..offset]))),
                            );
                        }
                    }
                }
            }
            Event::DisplayMath(value) => {
                let rendered = format!("$${value}$$");
                let raw = &source[range.clone()];
                let mut start = range.start;
                let mut source_parts = raw.split_inclusive('\n');
                let literal = raw.lines().eq(rendered.lines());
                for (index, part) in rendered.lines().enumerate() {
                    let at = display.find_content(part, source);
                    anchor(&mut positions, (first + index).min(last), at);
                    map.mark_row(at, start);
                    if literal && let Some((row, byte)) = at {
                        map.literal(row, byte, part, start);
                        map.protect(row, byte..byte + normalized_len(part));
                    }
                    start += source_parts.next().map_or(0, str::len);
                }
            }
            Event::FootnoteReference(label) => {
                let at = display.find(&format!("[{label}]"));
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
                map_footnote_label(&mut map, at, &label, source, range);
            }
            Event::Start(Tag::FootnoteDefinition(label)) => {
                let at = display.find(&format!("[{label}]: "));
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
                map_footnote_label(&mut map, at, &label, source, range);
            }
            Event::Start(Tag::DefinitionListDefinition) => {
                let at = display.find(": ");
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
            }
            Event::Start(Tag::Link {
                dest_url,
                link_type,
                ..
            }) => links.push((dest_url, link_type)),
            Event::End(TagEnd::Link) => {
                if let Some((destination, link_type)) = links.pop() {
                    let (prefix, position) = display.link_destination(&destination);
                    map.mark_row(prefix, range.start);
                    if let (Some((row, start)), Some((dest_row, dest))) = (prefix, position)
                        && row == dest_row
                    {
                        map.link_suffix(
                            row,
                            start..dest + normalized_len(&destination) + 1,
                            range.clone(),
                        );
                    }
                    if link_type == LinkType::Inline
                        && let Some(at) = position
                    {
                        map_destination(&mut map, at, &destination, source, range.clone());
                    }
                    if first == last {
                        anchor(&mut positions, first, prefix);
                    } else if let Some(offset) =
                        destination_offset(source, range, &destination, link_type)
                    {
                        anchor(&mut positions, source_line(&starts, offset), position);
                    }
                }
            }
            Event::Start(Tag::Image {
                dest_url,
                link_type,
                ..
            }) => {
                let at = display.image_prefix();
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
                images.push((dest_url, link_type, display.cursor));
            }
            Event::End(TagEnd::Image) => {
                if let Some((destination, link_type, cursor)) = images.pop()
                    && cursor == display.cursor
                    && !destination.is_empty()
                {
                    let at = display.find_content(&destination, source);
                    if let Some((row, byte)) = at {
                        map.image_paths
                            .entry(row)
                            .or_default()
                            .push(byte..byte + normalized_len(&destination));
                    }
                    if link_type == LinkType::Inline
                        && let Some(at) = at
                    {
                        map_destination(&mut map, at, &destination, source, range);
                    }
                }
            }
            Event::Start(Tag::BlockQuote(kind)) => {
                code_containers.push_quote();
                if kind.is_some() {
                    let at = display.alert_header();
                    anchor(&mut positions, first, at);
                    map.mark_row(at, range.start);
                }
            }
            Event::End(TagEnd::BlockQuote(_) | TagEnd::Item) => code_containers.pop(),
            Event::Start(Tag::Heading { level, .. }) => {
                let marker = "#".repeat(level as usize) + " ";
                let at = display.find(&marker);
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
            }
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                let start = starts[first];
                code_containers.push_item(first, &source[start..], range.start - start);
                let marker = if let Some(Some(number)) = lists.last_mut() {
                    let marker = format!("{number}. ");
                    *number += 1;
                    marker
                } else {
                    "- ".to_owned()
                };
                let at = display.list_item(&marker);
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
            }
            Event::Start(Tag::MetadataBlock(_)) => {
                metadata = true;
                let at = display.find("---");
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
            }
            Event::End(TagEnd::MetadataBlock(_)) => {
                metadata = false;
                let at = display.find("---");
                anchor(&mut positions, last, at);
                map.mark_row(at, range.end.saturating_sub(1));
            }
            Event::Rule => {
                let at = display.find("---");
                anchor(&mut positions, first, at);
                map.mark_row(at, range.start);
            }
            Event::SoftBreak if !metadata => {
                display.consume(" ");
            }
            Event::HardBreak if !images.is_empty() => {
                display.consume(" ");
            }
            _ => {}
        }
    }
    map.finish();
    (positions, diagram_sources, map)
}

fn map_footnote_label(
    map: &mut SourceMap,
    at: Option<Position>,
    label: &str,
    source: &str,
    range: Range<usize>,
) {
    if let Some((row, byte)) = at
        && source[range.clone()]
            .strip_prefix("[^")
            .and_then(|rest| rest.strip_prefix(label))
            .is_some_and(|rest| rest.starts_with(']'))
    {
        map.literal(row, byte + 1, label, range.start + 2);
    }
}

// Prefer the parser's slice. Escapes and entities make inline destinations
// owned; use the start of the destination syntax rather than a title's line.
fn destination_offset(
    source: &str,
    range: Range<usize>,
    destination: &CowStr<'_>,
    link: LinkType,
) -> Option<usize> {
    if let CowStr::Borrowed(value) = destination {
        return (value.as_ptr() as usize)
            .checked_sub(source.as_ptr() as usize)
            .filter(|offset| range.contains(offset));
    }
    if link != LinkType::Inline {
        return None;
    }
    let (label, rest) = source[range.clone()].split_once("](")?;
    Some(range.start + label.len() + 2 + rest.len() - rest.trim_start().len())
}

fn anchor(positions: &mut [Option<Position>], line: usize, position: Option<Position>) {
    if let (Some(slot), Some(position)) = (positions.get_mut(line), position) {
        *slot = Some(slot.map_or(position, |old| old.min(position)));
    }
}

// A code span joins physical lines with a space. Match continuation content
// from the end so repeated words on earlier lines cannot steal its position.
fn code_continuations(raw: &str, rendered: &str) -> Vec<(usize, usize)> {
    let fence = raw.bytes().take_while(|&byte| byte == b'`').count();
    let body = raw[fence..].strip_suffix(&raw[..fence]).unwrap_or(raw);
    let mut end = rendered.len();
    let mut offsets = Vec::new();
    let line_count = body.lines().count();
    for (count, line) in body
        .lines()
        .rev()
        .take(line_count.saturating_sub(1))
        .enumerate()
    {
        let mut line = line.trim_matches(' ');
        let offset = loop {
            if line.is_empty() {
                break None;
            }
            if let Some(offset) = rendered[..end].rfind(line) {
                break Some(offset);
            }
            // Continuation lines in a quote can still contain the source prefix.
            let Some(tail) = line.strip_prefix('>') else {
                break None;
            };
            line = tail.trim_start_matches(' ');
        };
        if let Some(offset) = offset {
            offsets.push((line_count - count - 1, normalized_len(&rendered[..offset])));
            end = offset;
        }
    }
    offsets
}

fn source_line(starts: &[usize], byte: usize) -> usize {
    starts
        .partition_point(|&start| start <= byte)
        .saturating_sub(1)
}

struct Display<'a> {
    text: &'a Text<'a>,
    spans: Vec<(usize, usize, &'a str)>,
    by_text: HashMap<&'a str, Vec<usize>>,
    line_starts: Vec<usize>,
    cursor: usize,
    limit: usize,
}

impl<'a> Display<'a> {
    fn new(text: &'a Text<'a>) -> Self {
        let mut display = Self {
            text,
            spans: Vec::new(),
            by_text: HashMap::new(),
            line_starts: Vec::new(),
            cursor: 0,
            limit: 0,
        };
        for (row, line) in text.lines.iter().enumerate() {
            display.line_starts.push(display.spans.len());
            let mut byte = 0;
            for span in &line.spans {
                let value = span.content.as_ref();
                display
                    .by_text
                    .entry(value)
                    .or_default()
                    .push(display.spans.len());
                display.spans.push((row, byte, value));
                byte += normalized_len(value);
            }
        }
        display.line_starts.push(display.spans.len());
        display.limit = display.spans.len();
        display
    }

    fn next(&self, value: &str) -> Option<usize> {
        let indices = self.by_text.get(value)?;
        indices
            .get(indices.partition_point(|&index| index < self.cursor))
            .copied()
            .filter(|&index| index < self.limit)
    }

    fn take(&mut self, index: usize) -> (usize, usize, &'a str) {
        self.cursor = index + 1;
        self.spans[index]
    }

    fn find(&mut self, value: &str) -> Option<(usize, usize)> {
        let (row, byte, _) = self.take(self.next(value)?);
        Some((row, byte))
    }

    fn find_content(&mut self, value: &str, source: &str) -> Option<Position> {
        let indices = self.by_text.get(value)?;
        let index = indices[indices.partition_point(|&i| i < self.cursor)..]
            .iter()
            .copied()
            .take_while(|&i| i < self.limit)
            .find(|&i| {
                let span = self.span(i);
                if span.style.add_modifier.contains(GENERATED) {
                    return false;
                }
                // These borrowed literals are the quote prefix and line-join padding,
                // not text events. A table-cell slice with that content borrows source.
                if !matches!(value, ">" | " ") {
                    return true;
                }
                match &span.content {
                    Cow::Owned(_) => true,
                    Cow::Borrowed(value) => (value.as_ptr() as usize)
                        .checked_sub(source.as_ptr() as usize)
                        .is_some_and(|offset| offset < source.len()),
                }
            })?;
        let (row, byte, _) = self.take(index);
        Some((row, byte))
    }

    fn span(&self, index: usize) -> &ratatui::text::Span<'_> {
        let row = self.spans[index].0;
        &self.text.lines[row].spans[index - self.line_starts[row]]
    }

    fn link_destination(&mut self, value: &str) -> (Option<Position>, Option<Position>) {
        let start = self.cursor;
        if start + 3 > self.limit
            || self.spans[start].2 != " ("
            || self.spans[start + 1].2 != value
            || self.spans[start + 2].2 != ")"
            || !self.span(start + 1).style.add_modifier.contains(LINK)
        {
            return (None, None);
        }
        let (row, byte, _) = self.spans[start];
        let (destination_row, destination_byte, _) = self.spans[start + 1];
        self.cursor += 3;
        (Some((row, byte)), Some((destination_row, destination_byte)))
    }

    fn consume(&mut self, expected: &str) -> Option<Position> {
        if self.cursor >= self.limit {
            return None;
        }
        let &(row, byte, value) = self.spans.get(self.cursor)?;
        if value == expected {
            self.cursor += 1;
            Some((row, byte))
        } else {
            None
        }
    }

    fn alert_header(&mut self) -> Option<Position> {
        let index =
            self.spans[self.cursor..]
                .iter()
                .enumerate()
                .find_map(|(i, &(row, _, _))| {
                    let index = self.cursor + i;
                    let span = &self.text.lines[row].spans[index - self.line_starts[row]];
                    span.style
                        .add_modifier
                        .contains(QUOTE | Modifier::BOLD)
                        .then_some(index)
                })?;
        let (row, byte, _) = self.take(index);
        Some((row, byte))
    }

    fn list_item(&mut self, marker: &str) -> Option<(usize, usize)> {
        let index = self.spans[self.cursor..]
            .iter()
            .position(|&(_, _, value)| {
                let value = value.trim_start();
                value == marker || (marker == "- " && matches!(value, "- [x] " | "- [ ] "))
            })?;
        let (row, byte, _) = self.take(self.cursor + index);
        Some((row, byte))
    }

    fn image_prefix(&mut self) -> Option<(usize, usize)> {
        let index = (self.cursor..self.limit).find(|&i| {
            matches!(self.spans[i].2, "[img]" | "[img] ")
                && self.span(i).style.add_modifier.contains(IMAGE)
        })?;
        let (row, byte, _) = self.take(index);
        Some((row, byte))
    }

    fn code_block<'src>(
        &mut self,
        kind: CodeBlockKind<'src>,
        range: Range<usize>,
        events: &mut impl Iterator<Item = (Event<'src>, Range<usize>)>,
        starts: &[usize],
        positions: &mut [Option<Position>],
        source: &'src str,
        map: &mut SourceMap,
    ) -> Option<DiagramSource> {
        let first = source_line(starts, range.start);
        let last = source_line(starts, range.end.saturating_sub(1));
        let fence = self.code_fence();
        let diagram = fence.is_some_and(|(_, _, marker)| marker == DIAGRAM_FENCE);
        let mut body = Vec::new();
        for (event, range) in events.by_ref() {
            match event {
                Event::Text(value) if !diagram => {
                    let start = source_line(starts, range.start);
                    let raw = borrowed_range(source, &value)
                        .filter(|raw| range.start <= raw.start && raw.end <= range.end)
                        .unwrap_or(range);
                    let literal = source[raw.clone()].lines().eq(value.lines());
                    let mut raw_start = raw.start;
                    let mut raw_parts = source[raw].split_inclusive('\n');
                    for (index, part) in value.split_inclusive('\n').enumerate() {
                        if body
                            .last()
                            .is_none_or(|(line, _, _)| *line != start + index)
                        {
                            body.push((start + index, String::new(), Vec::new()));
                        }
                        let (_, text, pieces) = body.last_mut().unwrap();
                        let payload = part.trim_end_matches(['\r', '\n']);
                        if literal && !payload.is_empty() {
                            pieces.push((text.len(), raw_start..raw_start + payload.len()));
                        }
                        text.push_str(part);
                        raw_start += raw_parts.next().map_or(0, str::len);
                    }
                }
                Event::End(TagEnd::CodeBlock) => break,
                _ => {}
            }
        }
        let (open, byte, _) = fence?;
        map.mark_row(Some((open, byte)), range.start);
        if diagram {
            // Retain the ordinary marker anchor for the hidden-line fallback.
            positions[first..=last].fill(Some((open, byte)));
            return Some(DiagramSource {
                source_lines: first..=last,
                logical_line: open,
            });
        }
        let fenced = matches!(kind, CodeBlockKind::Fenced(_));
        if fenced {
            anchor(positions, first, Some((open, byte)));
        }
        if let Some(close) = self.close_fence() {
            // Highlighting may omit a line on failure. Only advance on a
            // matching body row rather than shifting the remaining source lines.
            let mut row = open + 1;
            for (line, value, pieces) in &body {
                let value = value.trim_end_matches(['\r', '\n']);
                if row < close && self.ends_with(row, value) {
                    anchor(positions, *line, Some((row, 0)));
                    if let Some(&source) = starts.get(*line) {
                        map.mark_row(Some((row, 0)), source);
                    }
                    // If highlighting dropped a row, equal text on a later row
                    // is not evidence of correspondence. Skip character mapping.
                    if close - open - 1 == body.len() {
                        let rendered = self.text.lines[row].to_string();
                        let prefix = normalized_len(&rendered[..rendered.len() - value.len()]);
                        for (offset, raw) in pieces {
                            if *offset <= value.len() {
                                map.literal(
                                    row,
                                    prefix + normalized_len(&value[..*offset]),
                                    &source[raw.clone()],
                                    raw.start,
                                );
                            }
                        }
                    }
                    row += 1;
                }
            }
            if fenced && last > body.last().map_or(first, |(line, _, _)| *line) {
                anchor(positions, last, Some((close, 0)));
            }
            map.mark_row(Some((close, 0)), range.end.saturating_sub(1));
        }
        None
    }

    fn next_table_cell(&self, cells: &mut Range<usize>) -> Option<Position> {
        let border = |i: usize| {
            let row = self.spans[i].0;
            self.text.lines[row].spans[i - self.line_starts[row]]
                .style
                .add_modifier
                .contains(BORDER_MARKER)
        };
        let left = cells.clone().find(|&i| border(i))?;
        let right = (left + 1..cells.end).find(|&i| border(i))?;
        cells.start = right;
        // Each cell's content is enclosed by separate padding spans.
        (left + 2 < right).then_some((left + 2, right - 1))
    }

    fn code_fence(&mut self) -> Option<(usize, usize, &'a str)> {
        let index = self.spans[self.cursor..]
            .iter()
            .position(|(_, _, value)| value.starts_with(CODE_OPEN) || *value == DIAGRAM_FENCE)?;
        Some(self.take(self.cursor + index))
    }

    fn close_fence(&mut self) -> Option<usize> {
        self.find(CODE_CLOSE).map(|(row, _)| row)
    }

    fn ends_with(&self, row: usize, content: &str) -> bool {
        self.text.lines[row].to_string().ends_with(content)
    }

    fn table_rows(&mut self) -> Vec<usize> {
        let start = self
            .spans
            .get(self.cursor)
            .map_or(self.text.lines.len(), |&(row, _, _)| row);
        let mut rows = Vec::new();
        let mut inside = false;
        for (row, line) in self.text.lines.iter().enumerate().skip(start) {
            let mut borders = line
                .spans
                .iter()
                .filter(|span| span.style.add_modifier.contains(BORDER_MARKER));
            if let Some(border) = borders.next() {
                if border.content.starts_with('┌') {
                    inside = true;
                } else if inside && border.content.starts_with('└') {
                    self.cursor = self.line_starts[row + 1];
                    break;
                } else if inside && borders.next().is_some() {
                    rows.push(row);
                }
            } else if inside {
                break;
            }
        }
        rows
    }
}
