use std::{
    borrow::Cow,
    collections::BTreeMap,
    ops::RangeInclusive,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span, Text},
};

use crate::colorscheme::{Colorscheme, Group};

use super::{
    ImageLine, ImageReference, MarkdownLink, MarkdownRenderer, MarkdownResources, RenderedMarkdown,
    TextDiagramLine, mermaid,
    table::{BORDER_MARKER, take_tables},
};

#[derive(Debug, Default, Clone, Copy)]
pub struct TuiMarkdown;

impl MarkdownRenderer for TuiMarkdown {
    fn resources(&self, markdown: &str) -> MarkdownResources {
        extract_resources(markdown)
    }

    fn render_document(
        &self,
        markdown: &str,
        width: u16,
        resources: &MarkdownResources,
    ) -> RenderedMarkdown {
        self.render_with_placements(markdown, width, resources, &[])
    }
}

impl TuiMarkdown {
    /// The caller supplies already admitted, unwrapped rows keyed by fence ordinal.
    /// Missing or invalid entries remain ordinary code; ineligible ordinals are ignored.
    pub(crate) fn render_with_text_diagrams(
        &self,
        markdown: &str,
        width: u16,
        resources: &MarkdownResources,
        ready: &BTreeMap<usize, &[String]>,
    ) -> RenderedMarkdown {
        let placements: Vec<_> = mermaid::extract(markdown)
            .into_iter()
            .map(|diagram| {
                let placement = ready.get(&diagram.ordinal).copied().filter(|rows| {
                    !rows.is_empty()
                            // The existing viewport anchor stores the row index in a u16.
                            && u16::try_from(rows.len()).is_ok()
                            && rows.iter().all(|row| !row.chars().any(char::is_control))
                });
                (diagram.ordinal, placement)
            })
            .collect();
        self.render_with_placements(markdown, width, resources, &placements)
    }

    fn render_with_placements(
        &self,
        markdown: &str,
        width: u16,
        resources: &MarkdownResources,
        diagrams: &[(usize, Option<&[String]>)],
    ) -> RenderedMarkdown {
        // ANSIを経由するコードハイライトに、入力のESC等を渡さない。
        let source = if markdown.chars().any(is_unsafe_control) {
            Cow::Owned(markdown.replace(is_unsafe_control, "�"))
        } else {
            Cow::Borrowed(markdown)
        };
        // 表の自然幅を検索用に保ち、折り返しに必要な罫線の位置だけを渡す。
        let mut image_lines = Vec::new();
        let sheet = PositionMarkers {
            next: std::sync::Arc::new(AtomicUsize::new(0)),
            ordinals: resources.images.iter().map(|image| image.ordinal).collect(),
            fences: std::sync::Arc::new(AtomicUsize::new(0)),
            diagrams: diagrams.iter().map(|(ordinal, _)| *ordinal).collect(),
        };
        let options = ::tui_markdown::Options::new(sheet.clone());
        let mut text = ::tui_markdown::from_str_with_options(&source, &options);
        let Some(placed) = place_diagrams(&mut text, diagrams) else {
            // ライブラリ側のフェンス位置を確認できなければ、元のコードを描画する。
            return self.render_document(markdown, width, resources);
        };
        let (source_positions, diagram_sources, mut source_map) =
            super::source_lines::collect(&source, &text);
        source_map.set_source(markdown, is_unsafe_control);
        for diagram in &placed.text {
            text.lines[diagram.line] = Line::default();
        }
        if !resources.images.is_empty() {
            for (index, line) in text.lines.iter_mut().enumerate() {
                if let Some(prefix) = line.spans.first().filter(|span| {
                    span.style.add_modifier.contains(IMAGE_POSITION)
                        && matches!(span.content.as_ref(), "[img]" | "[img] ")
                }) {
                    image_lines.push((index, prefix.content.len()));
                }
                for span in &mut line.spans {
                    span.style.add_modifier.remove(IMAGE_POSITION);
                }
            }
            if image_lines.len() != resources.images.len()
                || sheet.next.load(Ordering::Relaxed) != resources.image_count
            {
                // adapter と描画側のイベント対応が崩れた場合は本文を従来どおり表示する。
                image_lines.clear();
            }
        }
        mark_code_blocks(&mut text);
        let tables = take_tables(&mut text, || {
            use pulldown_cmark::Alignment::{Center, Right};
            use ratatui::layout::Alignment;

            parser(&source)
                .filter_map(|event| match event {
                    Event::Start(Tag::Table(alignments)) => Some(
                        alignments
                            .into_iter()
                            .map(|alignment| match alignment {
                                Center => Alignment::Center,
                                Right => Alignment::Right,
                                _ => Alignment::Left,
                            })
                            .collect(),
                    ),
                    _ => None,
                })
                .collect()
        });
        let lines = text.lines.into_iter().map(|line| {
            let spans = line.spans.into_iter().map(|span| {
                let mut style = span.style;
                style.add_modifier.remove(GENERATED);
                Span::styled(
                    span.content
                        .replace('\t', "    ")
                        .replace(char::is_control, "�"),
                    style,
                )
            });
            let mut owned = spans.collect::<Line<'static>>().style(line.style);
            owned.alignment = line.alignment;
            owned
        });
        let mut owned = lines.collect::<Text<'static>>().style(text.style);
        owned.alignment = text.alignment;
        let mut document = RenderedMarkdown::new(owned, width);
        document.tables = tables;
        document.text_diagrams = placed.text;
        document.diagram_sources = diagram_sources;
        document.source_map = source_map;
        let mut seen = vec![false; document.line_ranges().len()];
        document.source_positions = source_positions
            .into_iter()
            .map(|position| {
                position.map(|(line, byte)| super::SourcePosition {
                    line,
                    byte: document.line_ranges()[line].start
                        + if std::mem::replace(&mut seen[line], true) {
                            byte
                        } else {
                            0
                        },
                })
            })
            .collect();
        document.diagram_ranges = placed
            .lines
            .into_iter()
            .map(|(ordinal, lines)| {
                (
                    ordinal,
                    document.line_ranges()[*lines.start()].start
                        ..document.line_ranges()[*lines.end()].end,
                )
            })
            .collect();
        document.images = image_lines
            .into_iter()
            .zip(&resources.images)
            .enumerate()
            .map(|(image, ((line, prefix_bytes), reference))| ImageLine {
                line,
                image,
                prefix_bytes,
                has_alt: reference.has_alt,
            })
            .collect();
        document
    }
}

#[derive(Default)]
struct PlacedDiagrams {
    text: Vec<TextDiagramLine>,
    lines: Vec<(usize, RangeInclusive<usize>)>,
}

// Replace only complete, marked logical blocks before calculating search offsets.
fn place_diagrams(
    text: &mut Text<'_>,
    diagrams: &[(usize, Option<&[String]>)],
) -> Option<PlacedDiagrams> {
    if diagrams.is_empty() {
        return Some(PlacedDiagrams::default());
    }
    let mut start = None;
    let mut blocks = Vec::new();
    for (index, line) in text.lines.iter().enumerate() {
        if let [span] = line.spans.as_slice()
            && let Some(suffix) = span.content.strip_prefix(DIAGRAM_FENCE)
        {
            match suffix {
                "mermaid" if start.is_none() => start = Some(index),
                "" => blocks.push(start.take()?..=index),
                _ => return None,
            }
        }
    }
    if start.is_some() || blocks.len() != diagrams.len() {
        return None;
    }
    let mut source = std::mem::take(&mut text.lines).into_iter();
    let mut consumed = 0;
    let mut placed = PlacedDiagrams::default();
    for (block, &(ordinal, placement)) in blocks.into_iter().zip(diagrams) {
        text.lines
            .extend(source.by_ref().take(block.start() - consumed));
        let start = text.lines.len();
        let count = block.end() - block.start() + 1;
        if let Some(rows) = placement {
            source.by_ref().take(count).for_each(drop);
            text.lines.push(Line::from(DIAGRAM_FENCE));
            placed.text.push(TextDiagramLine {
                line: start,
                rows: rows.to_vec(),
            });
            placed.lines.push((ordinal, start..=start));
        } else {
            text.lines.extend(source.by_ref().take(count));
            text.lines[start].spans[0].content = Cow::Owned(format!("{CODE_OPEN}mermaid"));
            text.lines[start + count - 1].spans[0].content = Cow::Borrowed(CODE_CLOSE);
            placed.lines.push((ordinal, start..=start + count - 1));
        }
        consumed = block.end() + 1;
    }
    text.lines.extend(source);
    Some(placed)
}

// image_alt は各画像開始時に呼ばれる。本文や代替文字列を照合せず、
// pulldown-cmark と描画側で同じ出現順を使って、対象画像の論理行だけに印を付ける。
const IMAGE_POSITION: Modifier = Modifier::HIDDEN;

// Private adapter tags travel with styles through wrapping and table layout.
// They are removed before rendering. Keep them disjoint from Ratatui's flags.
const HEADING_SHIFT: u32 = 9;
const HEADING: Modifier = Modifier::from_bits_retain(7 << HEADING_SHIFT);
pub(super) const QUOTE: Modifier = Modifier::from_bits_retain(1 << 12);
pub(super) const LINK: Modifier = Modifier::from_bits_retain(1 << 13);
// CODE tags inline spans or an entire fenced/indented block line.
const CODE: Modifier = Modifier::from_bits_retain(1 << 14);
pub(super) const IMAGE: Modifier = Modifier::from_bits_retain(1 << 15);
pub(super) const GENERATED: Modifier = Modifier::RAPID_BLINK;

// Markdown input cannot emit NUL: raw controls are sanitized before parsing.
pub(super) const CODE_OPEN: &str = "\0tvi-code-open:";
pub(super) const CODE_CLOSE: &str = "\0tvi-code-close:";
pub(super) const DIAGRAM_FENCE: &str = "\0tvi-diagram:";

fn mark_code_blocks(text: &mut Text<'_>) {
    let mut in_code = false;
    for line in &mut text.lines {
        let fence = line.spans.last_mut().and_then(|span| {
            if let Some(info) = span.content.strip_prefix(CODE_OPEN) {
                span.content = Cow::Owned(format!("```{info}"));
                Some(true)
            } else if span.content == CODE_CLOSE {
                span.content = Cow::Borrowed("```");
                Some(false)
            } else {
                None
            }
        });
        if in_code || fence.is_some() {
            line.style = line.style.add_modifier(CODE);
        }
        if let Some(open) = fence {
            in_code = open;
        }
    }
}

fn take_tags(style: &mut Style) -> Modifier {
    let tags = style.add_modifier & (HEADING | QUOTE | LINK | CODE | IMAGE);
    style.add_modifier.remove(tags);
    tags
}

/// Resolve adapter tags only on the visible copy; the cached layout is theme-independent.
pub(crate) fn apply_colorscheme(line: &mut Line<'_>, scheme: &Colorscheme) {
    let tags = take_tags(&mut line.style);
    let original = line.style;
    let code_block = tags.contains(CODE);
    if code_block {
        line.style = Style::reset().patch(original);
    } else {
        if tags.contains(QUOTE) {
            line.style = scheme.apply(Group::Quote, line.style);
        }
        if let Some(heading) = Group::heading((tags & HEADING).bits() >> HEADING_SHIFT) {
            line.style = scheme.apply(heading, line.style);
        }
    }
    for span in &mut line.spans {
        let tags = take_tags(&mut span.style);
        if tags.contains(IMAGE) && !code_block {
            span.style = Style::reset().patch(original).patch(span.style);
        } else if !code_block {
            // GFM alert labels carry the quote tag on their own styled span.
            if tags.contains(QUOTE) {
                span.style = scheme.apply(Group::Quote, span.style);
            }
            if tags.contains(LINK) {
                span.style = scheme.apply(Group::Link, span.style);
            }
            if tags.contains(CODE) {
                span.style = scheme.apply(Group::Code, span.style);
            }
        }
    }
}

#[derive(Clone)]
struct PositionMarkers {
    next: std::sync::Arc<AtomicUsize>,
    ordinals: std::sync::Arc<[usize]>,
    fences: std::sync::Arc<AtomicUsize>,
    diagrams: std::sync::Arc<[usize]>,
}

impl ::tui_markdown::StyleSheet for PositionMarkers {
    fn heading(&self, level: u8) -> Style {
        ::tui_markdown::DefaultStyleSheet
            .heading(level)
            .add_modifier(Modifier::from_bits_retain(
                u16::from(level) << HEADING_SHIFT,
            ))
    }

    fn blockquote(&self) -> Style {
        ::tui_markdown::DefaultStyleSheet
            .blockquote()
            .add_modifier(QUOTE)
    }

    fn alert(&self, kind: ::tui_markdown::AlertKind) -> Style {
        ::tui_markdown::DefaultStyleSheet
            .alert(kind)
            .add_modifier(QUOTE)
    }

    fn link(&self) -> Style {
        ::tui_markdown::DefaultStyleSheet.link().add_modifier(LINK)
    }

    fn heading_meta(&self) -> Style {
        ::tui_markdown::DefaultStyleSheet
            .heading_meta()
            .add_modifier(GENERATED)
    }

    fn code(&self) -> Style {
        ::tui_markdown::DefaultStyleSheet.code().add_modifier(CODE)
    }

    fn code_block_fence(&self) -> &str {
        // tui-markdown calls this for the opening and closing line of each block.
        let fence = self.fences.fetch_add(1, Ordering::Relaxed);
        let ordinal = fence / 2;
        if self.diagrams.binary_search(&ordinal).is_ok() {
            DIAGRAM_FENCE
        } else if fence.is_multiple_of(2) {
            CODE_OPEN
        } else {
            CODE_CLOSE
        }
    }

    fn table_border(&self) -> Style {
        ::tui_markdown::StyleSheet::table_border(&::tui_markdown::DefaultStyleSheet)
            .add_modifier(BORDER_MARKER)
    }

    fn image_alt(&self) -> Style {
        let ordinal = self.next.fetch_add(1, Ordering::Relaxed);
        let style = Style::new().add_modifier(Modifier::DIM | Modifier::ITALIC | IMAGE);
        if self.ordinals.binary_search(&ordinal).is_ok() {
            style.add_modifier(IMAGE_POSITION)
        } else {
            style
        }
    }
}

pub(super) fn parser(markdown: &str) -> Parser<'_> {
    // 描画側のパーサーと同じ拡張を有効にする。
    let options = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT
        | Options::ENABLE_MATH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_DEFINITION_LIST
        | Options::ENABLE_GFM
        | Options::ENABLE_TABLES;
    Parser::new_ext(markdown, options)
}

fn extract_resources(markdown: &str) -> MarkdownResources {
    let mut resources = MarkdownResources::default();
    let mut active: Option<MarkdownLink> = None;
    let mut image_depth = 0;
    let mut depth = 0;
    let mut paragraph = None;
    let mut candidate = None::<ImageReference>;
    for (event, range) in parser(markdown).into_offset_iter() {
        if matches!(&event, Event::End(_)) {
            depth -= 1;
        }
        match &event {
            Event::Start(Tag::Paragraph) if depth == 0 => paragraph = Some(range.clone()),
            Event::End(TagEnd::Paragraph) if depth == 0 => {
                if let Some(image) = candidate.take() {
                    resources.images.push(image);
                }
                paragraph = None;
            }
            Event::Start(Tag::Image { dest_url, .. }) if depth == 1 => {
                if let Some(block) = &paragraph
                    && markdown[block.start..range.start].trim_ascii().is_empty()
                    && markdown[range.end..block.end].trim_ascii().is_empty()
                    && let Some(target) = local_relative_target(dest_url)
                    && !target.is_empty()
                    && !target.contains(':')
                {
                    candidate = Some(ImageReference {
                        ordinal: resources.image_count,
                        target: target.replace('\\', "/"),
                        has_alt: false,
                    });
                }
            }
            Event::Text(_)
            | Event::Code(_)
            | Event::InlineHtml(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::FootnoteReference(_)
            | Event::SoftBreak
            | Event::HardBreak
            | Event::End(TagEnd::Image | TagEnd::Link)
                if depth >= 2 =>
            {
                if let Some(image) = &mut candidate {
                    image.has_alt = true;
                }
            }
            _ => {}
        }
        if matches!(&event, Event::Start(_)) {
            depth += 1;
        }
        match event {
            Event::Start(Tag::Image { .. }) => {
                image_depth += 1;
                resources.image_count += 1;
            }
            Event::End(TagEnd::Image) => image_depth -= 1,
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) if image_depth == 0
                && !matches!(link_type, LinkType::Autolink | LinkType::Email) =>
            {
                active = local_markdown_target(&dest_url).map(|target| MarkdownLink {
                    label: String::new(),
                    target,
                });
            }
            Event::End(TagEnd::Link) if image_depth == 0 => {
                if let Some(mut link) = active.take() {
                    let label = link.label.trim();
                    link.label = if label.is_empty() {
                        link.target.clone()
                    } else {
                        label.to_owned()
                    };
                    resources.links.push(link);
                }
            }
            event => {
                if let Some(MarkdownLink { label, .. }) = &mut active {
                    append_link_label(label, &event);
                }
            }
        }
    }
    resources
}

fn append_link_label(label: &mut String, event: &Event<'_>) {
    match event {
        Event::Text(text) | Event::Code(text) | Event::InlineHtml(text) => label.push_str(text),
        Event::SoftBreak | Event::HardBreak => label.push(' '),
        Event::InlineMath(math) => {
            label.push('$');
            label.push_str(math);
            label.push('$');
        }
        Event::FootnoteReference(reference) => {
            label.push('[');
            label.push_str(reference);
            label.push(']');
        }
        _ => {}
    }
}

fn is_unsafe_control(ch: char) -> bool {
    ch.is_control() && !matches!(ch, '\t' | '\r' | '\n')
}

fn local_markdown_target(target: &str) -> Option<String> {
    let target = local_relative_target(target)?;
    let file_name = target.rsplit(['/', '\\']).next().unwrap_or_default();
    Path::new(file_name)
        .extension()
        .is_some_and(|extension| extension == "md")
        .then(|| target.into_owned())
}

fn local_relative_target(target: &str) -> Option<Cow<'_, str>> {
    if target.contains(['#', '?']) {
        return None;
    }
    let target = decode_percent_encoding(target)?;
    if target.starts_with(['/', '\\']) || target.chars().any(char::is_control) {
        return None;
    }
    // URIのスキームとWindowsのドライブ指定はどちらも相対リンクの対象外。
    if target.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    }) {
        return None;
    }
    Some(target)
}

fn decode_percent_encoding(target: &str) -> Option<Cow<'_, str>> {
    if !target.contains('%') {
        return Some(Cow::Borrowed(target));
    }
    let mut remaining = target.as_bytes();
    let mut decoded = Vec::with_capacity(remaining.len());
    while let Some((&byte, tail)) = remaining.split_first() {
        if byte == b'%'
            && let [high, low, rest @ ..] = tail
            && let (Some(high), Some(low)) = (hex_digit(*high), hex_digit(*low))
        {
            decoded.push(high * 16 + low);
            remaining = rest;
        } else {
            decoded.push(byte);
            remaining = tail;
        }
    }
    String::from_utf8(decoded).ok().map(Cow::Owned)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_text_replaces_only_eligible_top_level_fences() {
        let source = concat!(
            "Intro\n\n",
            "```mermaid\nready_source\n```\n\n",
            "> ```mermaid\n> quoted_source\n> ```\n\n",
            "- ```mermaid\n  listed_source\n  ```\n\n",
            "````text\n```mermaid\nliteral_source\n```\n````\n\n",
            "```mermaid extra\ntagged_source\n```\n\n",
            "~~~mermaid\npending_source\n~~~\n\n",
            "```mermaid\nrejected_source\n```\n",
        );
        let extracted: Vec<_> = mermaid::extract(source)
            .into_iter()
            .map(|diagram| (diagram.ordinal, diagram.line, diagram.source))
            .collect();
        assert_eq!(
            extracted,
            vec![
                (0, 3, "ready_source\n".to_owned()),
                (5, 25, "pending_source\n".to_owned()),
                (6, 29, "rejected_source\n".to_owned()),
            ]
        );

        let rows = ["└─図─┘".to_owned()];
        let invalid = ["not a single\nrow".to_owned()];
        let mut ready = BTreeMap::from_iter((0..5).map(|ordinal| (ordinal, rows.as_slice())));
        ready.insert(6, &invalid);
        let resources = TuiMarkdown.resources(source);
        let document = TuiMarkdown.render_with_text_diagrams(source, 20, &resources, &ready);
        assert_eq!(document.text_diagrams.len(), 1);
        assert_eq!(document.text_diagrams[0].rows, rows);
        let search = document.search_text();
        assert!(!search.contains("ready_source"));
        assert!(!search.contains("└─図─┘"));
        for code in [
            "quoted_source",
            "listed_source",
            "literal_source",
            "tagged_source",
            "pending_source",
            "rejected_source",
        ] {
            assert!(
                search.contains(code),
                "{code} should still be ordinary code"
            );
        }
        assert_eq!(
            document
                .diagram_ranges
                .values()
                .filter(|range| !range.is_empty())
                .map(|range| &search[range.clone()])
                .collect::<Vec<_>>(),
            [
                "```mermaid\npending_source\n```",
                "```mermaid\nrejected_source\n```"
            ]
        );
    }

    #[test]
    fn links_follow_their_appearance_and_include_resolved_references() {
        let source = r#"
[**はじめに** and `setup`](<guide/start here.md> "Title")

[Line
break][guide]

[Guide][] and [guide]

[][guide]

[guide]: ../guide.md
"#;
        let links = TuiMarkdown.resources(source).links;
        let entries: Vec<_> = links
            .iter()
            .map(|link| (link.label.as_str(), link.target.as_str()))
            .collect();
        assert_eq!(
            entries,
            [
                ("はじめに and setup", "guide/start here.md"),
                ("Line break", "../guide.md"),
                ("Guide", "../guide.md"),
                ("guide", "../guide.md"),
                ("../guide.md", "../guide.md"),
            ]
        );
    }

    #[test]
    fn links_exclude_non_relative_destinations_code_and_image_contents() {
        let source = r#"---
metadata: "[YAML](metadata.md)"
---

![Alt [nested](nested.md)](image.md)
[![Image **label**](image.png)](image-guide.md)
[Website](https://example.test/index.md) [Scheme](custom:doc.md)
<user@example.md> [Network](//example.test/index.md)
[Anchor](#heading.md) [Fragment](file.md#heading) [Query](file.md?name=other.md)
[Absolute](/docs/index.md) [Drive](C:/docs/index.md) [Drive-relative](C:index.md)
[Windows root](\docs\index.md) [UNC](<\\server\docs\index.md>)
[Text](file.txt) [Directory](notes.md/) [Unknown][missing]
[Remote reference][remote]

[remote]: https://example.test/ref.md

`[Code](inline.md)`

Math $[Equation](math.md)$

```md
[Fenced](fenced.md)
```

    [Indented](indented.md)
"#;
        assert_eq!(
            TuiMarkdown.resources(source).links,
            [MarkdownLink {
                label: "Image label".to_owned(),
                target: "image-guide.md".to_owned(),
            }]
        );
    }

    #[test]
    fn encoded_local_paths_are_decoded_once_before_validation() {
        let source = r"
[Space](My%20Guide.md) [Ref][guide]
[Hash](%23notes.md) [Question](question%3F.md) [Once](A%2520B.md)
[Literal percent](100%.md) [Plus](A+B.md)
[Raw fragment](file.md#%68eading) [Raw query](file.md?name=%23notes.md)
[Root](%2Fdocs/index.md) [Windows root](%5Cdocs%5Cindex.md)
[Drive](%43%3A/docs/index.md) [Scheme](https%3A//example.test/index.md)
[NUL](zero%00.md) [Control](ctrl%C2%85.md) [Invalid UTF-8](bad%FF.md)

[guide]: ../%E6%97%A5%E6%9C%AC%2emd
";
        let targets: Vec<_> = TuiMarkdown
            .resources(source)
            .links
            .into_iter()
            .map(|link| link.target)
            .collect();
        assert_eq!(
            targets,
            [
                "My Guide.md",
                "../日本.md",
                "#notes.md",
                "question?.md",
                "A%20B.md",
                "100%.md",
                "A+B.md",
            ]
        );
    }

    #[test]
    fn only_single_top_level_images_with_local_relative_targets_are_placed() {
        let source = r"
before ![same](inline.png)

| Heading |
| --- |
| ![same](table.png) |

> ![same](quote.png)

![same](one.png) ![same](two.png)

![same](https://example.test/web.png)

![same](/absolute.png)

![same](C:drive.png)

![same](%5C%5Cserver/share/unc.png)

![same][ref]

![](empty-alt.png)

[ref]: ../first%20image.png
";
        let resources = TuiMarkdown.resources(source);
        let references: Vec<_> = resources
            .images
            .iter()
            .map(|image| (image.target.as_str(), image.has_alt))
            .collect();
        assert_eq!(
            references,
            [("../first image.png", true), ("empty-alt.png", false)]
        );
        assert!(resources.links.is_empty());
        let document = TuiMarkdown.render_document(source, 30, &resources);
        let lines: Vec<_> = document
            .images
            .iter()
            .map(|placement| document.text().lines[placement.line].to_string())
            .collect();
        assert_eq!(lines, ["[img] same", "[img] empty-alt.png"]);
        assert_eq!(
            document.search_text(),
            TuiMarkdown.render(source, 30).search_text()
        );
    }

    #[test]
    fn control_characters_do_not_become_terminal_sequences_in_highlighted_code() {
        let document = TuiMarkdown.render("```rust\nlet x = \"\x1b[31m\";\t// x\n```", 40);
        assert!(
            document
                .search_text()
                .contains("let x = \"�[31m\";    // x")
        );
        assert!(
            document
                .search_text()
                .chars()
                .all(|ch| ch == '\n' || !ch.is_control())
        );
    }
}
