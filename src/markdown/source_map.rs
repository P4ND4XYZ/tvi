use std::{collections::BTreeMap, ops::Range};

use pulldown_cmark::{CowStr, Event};

use super::tui_markdown::parser;

// Logical row and normalized display byte within that row.
pub(super) type Position = (usize, usize);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct SourceSpan {
    pub start: usize,
    pub end: usize,
}

impl SourceSpan {
    pub(crate) fn cover(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    pub(crate) fn intersects(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

struct Run {
    display: Range<usize>,
    source: Range<usize>,
    literal: bool,
}

/// Appended " (destination)" has visible delimiters but no cursor cells on
/// those delimiters. Keep this separate from cursor/source runs.
struct LinkSuffix {
    bytes: Range<usize>,
    source: Range<usize>,
}

/// This map is separate from search/viewport offsets: generated spans can be
/// searchable and have a viewport anchor without denoting any source characters.
#[derive(Default)]
pub(crate) struct SourceMap {
    lines: Vec<Vec<Run>>,
    // Generated markers (e.g. list bullets and code fences) do not add cursor runs.
    row_marks: Vec<Option<usize>>,
    // (end in parser input, cumulative bytes added by sanitizing the input).
    replacements: Vec<(usize, usize)>,
    starts: Vec<usize>,
    pub(crate) quote_spacers: Vec<usize>,
    pub(crate) table_source_lines: BTreeMap<usize, usize>,
    // Displayed fallback for an image with no description, not caption text.
    pub(crate) image_paths: BTreeMap<usize, Vec<Range<usize>>>,
    suffixes: BTreeMap<usize, Vec<LinkSuffix>>,
    // Rendered source syntax may remain navigable but isn't owned body text.
    protected: BTreeMap<usize, Vec<Range<usize>>>,
}

impl SourceMap {
    pub(super) fn protect(&mut self, row: usize, bytes: Range<usize>) {
        self.protected.entry(row).or_default().push(bytes);
    }

    pub(super) fn link_suffix(&mut self, row: usize, bytes: Range<usize>, source: Range<usize>) {
        self.suffixes
            .entry(row)
            .or_default()
            .push(LinkSuffix { bytes, source });
    }

    pub(crate) fn link_suffixes(
        &self,
        row: usize,
    ) -> impl Iterator<Item = (&Range<usize>, SourceSpan)> {
        self.suffixes.get(&row).into_iter().flatten().map(|link| {
            (
                &link.bytes,
                SourceSpan {
                    start: self.original(link.source.start),
                    end: self.original(link.source.end),
                },
            )
        })
    }

    pub(super) fn new(lines: usize) -> Self {
        Self {
            lines: (0..lines).map(|_| Vec::new()).collect(),
            row_marks: vec![None; lines],
            ..Self::default()
        }
    }

    pub(super) fn mark_row(&mut self, at: Option<Position>, source: usize) {
        if let Some((row, _)) = at
            && let Some(mark) = self.row_marks.get_mut(row)
        {
            *mark = Some(mark.map_or(source, |previous| previous.min(source)));
        }
    }

    pub(crate) fn logical_source_start(&self, row: usize) -> Option<usize> {
        let marker = self.row_marks.get(row).copied().flatten();
        self.lines
            .get(row)?
            .iter()
            .map(|run| run.source.start)
            .chain(marker)
            .min()
            .map(|offset| self.original(offset))
    }

    pub(super) fn set_source(&mut self, original: &str, replaced: impl Fn(char) -> bool) {
        let mut added = 0;
        self.replacements = original
            .char_indices()
            .filter(|&(_, ch)| replaced(ch))
            .map(|(start, ch)| {
                added += '�'.len_utf8() - ch.len_utf8();
                (start + ch.len_utf8() + added, added)
            })
            .collect();
        self.starts = std::iter::once(0)
            .chain(original.match_indices('\n').map(|(byte, _)| byte + 1))
            .filter(|&byte| byte < original.len())
            .collect();
    }

    pub(crate) fn line(&self, line: usize) -> Option<Range<usize>> {
        let line = line.min(self.starts.len().checked_sub(1)?);
        Some(self.starts[line]..self.starts.get(line + 1).copied().unwrap_or(usize::MAX))
    }

    pub(super) fn literal(&mut self, row: usize, mut display: usize, value: &str, start: usize) {
        let mut offset = 0;
        for (index, ch) in value.char_indices().filter(|&(_, ch)| ch.is_control()) {
            self.add(
                row,
                display,
                start + offset..start + index,
                index - offset,
                true,
            );
            display += index - offset;
            offset = index + ch.len_utf8();
            let width = if ch == '\t' { 4 } else { '�'.len_utf8() };
            self.add(row, display, start + index..start + offset, width, false);
            display += width;
        }
        self.add(
            row,
            display,
            start + offset..start + value.len(),
            value.len() - offset,
            true,
        );
    }

    pub(super) fn atomic(
        &mut self,
        row: usize,
        display: usize,
        bytes: usize,
        source: Range<usize>,
    ) {
        self.add(row, display, source, bytes, false);
    }

    fn add(
        &mut self,
        row: usize,
        display: usize,
        source: Range<usize>,
        bytes: usize,
        literal: bool,
    ) {
        if bytes > 0 && !source.is_empty() {
            self.lines[row].push(Run {
                display: display..display + bytes,
                source,
                literal,
            });
        }
    }

    pub(super) fn finish(&mut self) {
        for line in &mut self.lines {
            line.sort_unstable_by_key(|run| run.display.start);
        }
    }

    pub(crate) fn span(&self, line: usize, bytes: Range<usize>) -> Option<SourceSpan> {
        self.mapped_span(line, bytes, false)
    }

    /// Unlike navigation, editing cannot fill holes in the source or claim
    /// only part of an indivisible source token.
    pub(crate) fn contiguous_span(&self, line: usize, bytes: Range<usize>) -> Option<SourceSpan> {
        self.mapped_span(line, bytes, true)
    }

    pub(crate) fn protected(&self, line: usize, bytes: &Range<usize>) -> bool {
        self.protected.get(&line).is_some_and(|runs| {
            runs.iter()
                .any(|r| r.start < bytes.end && bytes.start < r.end)
        })
    }

    fn mapped_span(&self, line: usize, bytes: Range<usize>, strict: bool) -> Option<SourceSpan> {
        let runs = self.lines.get(line)?;
        let first = runs.partition_point(|run| run.display.end <= bytes.start);
        let mut mapped: Option<SourceSpan> = None;
        let mut next = bytes.start;
        for (i, run) in runs.iter().enumerate().skip(first) {
            if run.display.start > next {
                break;
            }
            let end = bytes.end.min(run.display.end);
            if end <= next {
                continue;
            }
            if strict
                && runs
                    .get(i + 1)
                    .is_some_and(|other| other.display.start < end)
            {
                return None;
            }
            let source = if run.literal {
                (run.source.start + next - run.display.start)
                    ..(run.source.start + end - run.display.start)
            } else {
                // Expanded tabs are one source grapheme, even when wrapped.
                let tab = run.display.len() == 4 && run.source.len() == 1;
                if strict && !tab && (next != run.display.start || end != run.display.end) {
                    return None;
                }
                run.source.clone()
            };
            let span = SourceSpan {
                start: self.original(source.start),
                end: self.original(source.end),
            };
            if strict && mapped.is_some_and(|left| left.end != span.start) {
                return None;
            }
            mapped = Some(mapped.map_or(span, |left| left.cover(span)));
            next = end;
            if next == bytes.end {
                return mapped;
            }
        }
        None
    }

    fn original(&self, byte: usize) -> usize {
        let end = self.replacements.partition_point(|&(end, _)| end <= byte);
        end.checked_sub(1)
            .map_or(byte, |i| byte - self.replacements[i].1)
    }
}

pub(super) fn borrowed_range(source: &str, value: &CowStr<'_>) -> Option<Range<usize>> {
    let CowStr::Borrowed(value) = value else {
        return None;
    };
    let start = (value.as_ptr() as usize).checked_sub(source.as_ptr() as usize)?;
    let end = start.checked_add(value.len())?;
    (end <= source.len()).then_some(start..end)
}

/// A borrowed parser slice may start just after the escaping backslash.
pub(super) fn escaped_punctuation(source: &str, start: usize) -> bool {
    let bytes = source.as_bytes();
    bytes.get(start).is_some_and(u8::is_ascii_punctuation)
        && bytes[..start]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count()
            % 2
            == 1
}

pub(super) fn map_text(
    map: &mut SourceMap,
    row: usize,
    byte: usize,
    value: &str,
    source: &str,
    raw: Range<usize>,
) {
    let syntax = &source[raw.clone()];
    if syntax == value {
        map.literal(row, byte, value, raw.start);
    } else if syntax.strip_prefix('\\') == Some(value)
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_punctuation)
    {
        map.literal(row, byte, value, raw.start + 1);
        map.protect(row, byte..byte + normalized_len(value));
    } else if syntax.starts_with('&')
        && syntax.ends_with(';')
        && syntax[1..syntax.len() - 1]
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'#')
    {
        // The parser has already decoded this complete entity.
        map.atomic(row, byte, normalized_len(value), raw);
    }
}

/// The containers pulldown-cmark checks, in order, after a code-span newline.
#[derive(Default)]
pub(super) struct CodeContainers(Vec<Container>);

enum Container {
    Quote,
    Item { line: usize, indent: Option<usize> },
}

impl CodeContainers {
    pub(super) fn push_quote(&mut self) {
        self.0.push(Container::Quote);
    }

    pub(super) fn push_item(&mut self, line: usize, text: &str, offset: usize) {
        // Replay the outer prefixes of this opening line: the item offset is
        // local to its container and may account for part of a tab.
        let indent = (|| {
            let mut prefix = LinePrefix::new(text);
            for container in &self.0 {
                let matched = match *container {
                    Container::Quote => prefix.quote(),
                    Container::Item {
                        line: opened,
                        indent: Some(indent),
                    } if opened == line => prefix
                        .item_marker()
                        .is_some_and(|(_, found)| found == indent),
                    Container::Item {
                        indent: Some(indent),
                        ..
                    } => prefix.indent(indent),
                    Container::Item { indent: None, .. } => false,
                };
                if !matched {
                    return None;
                }
            }
            let (start, indent) = prefix.item_marker()?;
            (start == offset).then_some(indent)
        })();
        self.0.push(Container::Item { line, indent });
    }

    pub(super) fn pop(&mut self) {
        self.0.pop();
    }

    fn continuation(&self, text: &str) -> Option<usize> {
        let mut prefix = LinePrefix::new(text);
        for container in &self.0 {
            let mut next = prefix;
            let matched = match *container {
                Container::Quote => next.quote(),
                Container::Item { indent, .. } => next.indent(indent?),
            };
            if !matched {
                break; // Lazy continuation: leave the unconsumed bytes literal.
            }
            prefix = next;
        }
        Some(prefix.byte)
    }
}

#[derive(Clone, Copy)]
struct LinePrefix<'a> {
    text: &'a [u8],
    byte: usize,
    tab_start: usize,
    tab_left: usize,
}

impl<'a> LinePrefix<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text: text.as_bytes(),
            byte: 0,
            tab_start: 0,
            tab_left: 0,
        }
    }

    fn space(&mut self, limit: usize) -> usize {
        let mut used = self.tab_left.min(limit);
        self.tab_left -= used;
        while used < limit {
            match self.text.get(self.byte) {
                Some(b' ') => {
                    self.byte += 1;
                    used += 1;
                }
                Some(b'\t') => {
                    let width = 4 - (self.byte - self.tab_start) % 4;
                    self.byte += 1;
                    self.tab_start = self.byte;
                    let taken = width.min(limit - used);
                    used += taken;
                    self.tab_left = width - taken;
                }
                _ => break,
            }
        }
        used
    }

    fn eol(&self) -> bool {
        matches!(self.text.get(self.byte), None | Some(b'\n' | b'\r'))
    }

    fn indent(&mut self, count: usize) -> bool {
        self.space(count) == count || self.eol()
    }

    fn quote(&mut self) -> bool {
        self.space(3);
        if self.text.get(self.byte) != Some(&b'>') {
            return false;
        }
        self.byte += 1;
        self.space(1);
        true
    }

    fn item_marker(&mut self) -> Option<(usize, usize)> {
        let leading = self.space(4);
        if leading == 4 {
            return None;
        }
        let marker = self.byte;
        let start = marker.checked_sub(leading)?;
        match self.text.get(marker)? {
            b'-' | b'+' | b'*' => self.byte += 1,
            b'0'..=b'9' => {
                let digits = self.text[marker..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if digits > 9 || !matches!(self.text.get(marker + digits), Some(b'.' | b')')) {
                    return None;
                }
                self.byte += digits + 1;
            }
            _ => return None,
        }
        let mut indent = leading + self.byte - marker + 1;
        if self.space(1) == 0 && !self.eol() {
            return None;
        }
        let after_marker = *self;
        let extra = self.space(4);
        if extra == 4 || self.eol() {
            *self = after_marker;
        } else {
            indent += extra;
        }
        Some((start, indent))
    }
}

pub(super) fn map_code(
    map: &mut SourceMap,
    (row, byte): Position,
    value: &CowStr<'_>,
    source: &str,
    range: Range<usize>,
    containers: &CodeContainers,
    in_table: bool,
) -> Option<Vec<(usize, usize)>> {
    if let Some(raw) = borrowed_range(source, value)
        && range.start <= raw.start
        && raw.end <= range.end
    {
        map.literal(row, byte, value, raw.start);
        if in_table && value.starts_with('|') && escaped_punctuation(source, raw.start) {
            map.protect(row, byte..byte + 1);
        }
        return Some(Vec::new());
    }
    let runs = code_source_runs(value, source, range, containers, in_table)?;
    let mut anchors = Vec::new();
    for (display, raw) in runs {
        let offset = normalized_len(&value[..display.start]);
        let part = &value[display];
        map.literal(row, byte + offset, part, raw.start);
        if in_table && part == "|" && escaped_punctuation(source, raw.start) {
            map.protect(row, byte + offset..byte + offset + 1);
        }
        anchors.push((raw.start, offset));
    }
    Some(anchors)
}

/// Byte ranges in the parsed inline code paired with their literal source.
pub(super) fn code_source_runs(
    value: &CowStr<'_>,
    source: &str,
    range: Range<usize>,
    containers: &CodeContainers,
    in_table: bool,
) -> Option<Vec<(Range<usize>, Range<usize>)>> {
    if let Some(raw) = borrowed_range(source, value)
        && range.start <= raw.start
        && raw.end <= range.end
    {
        return Some(vec![(0..raw.len(), raw)]);
    }
    let raw = &source[range.clone()];
    let ticks = raw.bytes().take_while(|&b| b == b'`').count();
    if ticks == 0 {
        return None;
    }
    let body = raw[ticks..].strip_suffix(&raw[..ticks])?;
    // Validate the entire event, including joins, before associating any
    // characters. Equal text on different physical lines is not interchangeable.
    let (normalized, pieces) = code_pieces(body, range.start + ticks, containers, in_table)?;
    let trim = if normalized == value.as_ref() {
        0
    } else if normalized
        .strip_prefix(' ')
        .and_then(|s| s.strip_suffix(' '))
        == Some(value.as_ref())
        && normalized.bytes().any(|b| b != b' ')
    {
        1
    } else {
        return None;
    };
    let mut runs = Vec::new();
    for (offset, raw) in pieces {
        let from = offset.max(trim);
        let to = (offset + raw.len()).min(trim + value.len());
        if from < to {
            let original = raw.start + from - offset;
            runs.push((from - trim..to - trim, original..original + to - from));
        }
    }
    Some(runs)
}

fn code_pieces(
    mut tail: &str,
    mut start: usize,
    containers: &CodeContainers,
    in_table: bool,
) -> Option<(String, Vec<(usize, Range<usize>)>)> {
    let mut normalized = String::new();
    let mut pieces = Vec::new();
    while !tail.is_empty() {
        let end = tail.find(['\r', '\n']).unwrap_or(tail.len());
        let end = if in_table {
            tail[..end].find("\\|").unwrap_or(end)
        } else {
            end
        };
        if end != 0 {
            pieces.push((normalized.len(), start..start + end));
            normalized.push_str(&tail[..end]);
        }
        tail = &tail[end..];
        start += end;
        if tail.starts_with("\\|") {
            pieces.push((normalized.len(), start + 1..start + 2));
            normalized.push('|');
            tail = &tail[2..];
            start += 2;
        } else if !tail.is_empty() {
            // The parser processes the two bytes of CRLF separately.
            normalized.push(' ');
            tail = &tail[1..];
            let prefix = containers.continuation(tail)?;
            tail = &tail[prefix..];
            start += 1 + prefix;
        }
    }
    Some((normalized, pieces))
}

pub(super) fn normalized_len(value: &str) -> usize {
    value
        .chars()
        .map(|ch| match ch {
            '\t' => 4,
            ch if ch.is_control() => 3,
            ch => ch.len_utf8(),
        })
        .sum()
}

pub(super) fn map_destination(
    map: &mut SourceMap,
    (row, byte): Position,
    value: &CowStr<'_>,
    source: &str,
    range: Range<usize>,
) {
    if let Some(raw) = borrowed_range(source, value)
        && range.start <= raw.start
        && raw.end <= range.end
    {
        map.literal(row, byte, value, raw.start);
        if escaped_punctuation(source, raw.start) {
            map.protect(row, byte..byte + 1);
        }
        return;
    }

    // Only the actual destination is eligible. A label or title can contain
    // the same spelling; accept a synthesized destination only if unambiguous.
    let mut matches = source[range.clone()]
        .match_indices("](")
        .filter_map(|(offset, _)| {
            let start = range.start + offset + 2;
            let tail = &source[start..range.end];
            let raw = tail.trim_start_matches(|c: char| c.is_ascii_whitespace());
            destination_pieces(raw, start + tail.len() - raw.len(), value)
        });
    let Some(pieces) = matches.next() else { return };
    if matches.next().is_some() {
        return;
    }
    for piece in pieces {
        if piece.literal {
            map.literal(
                row,
                byte + piece.display.start,
                &source[piece.source.clone()],
                piece.source.start,
            );
            if escaped_punctuation(source, piece.source.start) {
                let start = byte + piece.display.start;
                map.protect(row, start..start + 1);
            }
        } else {
            map.atomic(
                row,
                byte + piece.display.start,
                piece.display.len(),
                piece.source,
            );
        }
    }
}

fn destination_pieces(mut raw: &str, mut start: usize, mut value: &str) -> Option<Vec<Run>> {
    let angle = raw.starts_with('<');
    if angle {
        raw = &raw[1..];
        start += 1;
    }
    let mut display = 0;
    let mut runs: Vec<Run> = Vec::new();
    while let Some(ch) = value.chars().next() {
        let (skip, consumed, rendered, literal) = if let Some(entity) = decoded_entity(raw) {
            if !value.starts_with(&entity.1) {
                return None;
            }
            (0, entity.0, entity.1.len(), false)
        } else {
            let skip = usize::from(
                raw.starts_with('\\')
                    && raw.as_bytes().get(1).is_some_and(u8::is_ascii_punctuation),
            );
            if !raw.get(skip..)?.starts_with(ch) {
                return None;
            }
            (skip, skip + ch.len_utf8(), ch.len_utf8(), true)
        };
        let displayed = normalized_len(&value[..rendered]);
        let raw_span = start + skip..start + consumed;
        if literal
            && let Some(last) = runs.last_mut()
            && last.literal
            && last.source.end == raw_span.start
        {
            last.display.end += displayed;
            last.source.end = raw_span.end;
        } else {
            runs.push(Run {
                display: display..display + displayed,
                source: raw_span,
                literal,
            });
        }
        value = &value[rendered..];
        raw = &raw[consumed..];
        start += consumed;
        display += displayed;
    }
    let rest = if angle { raw.strip_prefix('>')? } else { raw };
    (rest.starts_with(')') || rest.starts_with(|c: char| c.is_ascii_whitespace())).then_some(runs)
}

fn decoded_entity(raw: &str) -> Option<(usize, String)> {
    if !raw.starts_with('&') {
        return None;
    }
    let end = raw.as_bytes().iter().take(34).position(|&b| b == b';')?;
    let token = &raw[..=end];
    if !token[1..end]
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'#')
    {
        return None;
    }
    parser(token)
        .into_offset_iter()
        .find_map(|(event, range)| match event {
            Event::Text(text) if range == (0..token.len()) && text.as_ref() != token => {
                Some((token.len(), text.into_string()))
            }
            _ => None,
        })
}
