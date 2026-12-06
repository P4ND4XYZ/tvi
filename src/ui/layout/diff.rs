use std::{collections::BTreeMap, mem, ops::Range, sync::Arc};

use image::DynamicImage;
use ratatui::text::Line;

use crate::{
    app::{
        ViewAnchor, ViewRows,
        vcs_diff::{Anchor, AnchorTarget, Snapshot},
    },
    markdown::{
        RenderedMarkdown, SourceSpan, TableLine,
        diff::{AlignedBlock, BlockSide, Change},
    },
    terminal::ImageMode,
};

use super::{Layout, Row, cursor};

pub(in crate::ui) fn columns(width: u16) -> (u16, u16, u16) {
    let gutter = u16::from(width >= 3);
    let base = (width - gutter) / 2;
    (base, gutter, width - gutter - base)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum Kind {
    Same,
    Added,
    Removed,
    Changed,
}

struct Band {
    aligned: Range<usize>,
    base: Range<usize>,
    work: Range<usize>,
    kind: Kind,
    focus: usize,
}

pub(in crate::ui) struct DisplayRow<'a> {
    pub kind: Kind,
    pub base: Option<usize>,
    pub work: Option<usize>,
    pub base_marks: &'a [Range<usize>],
    pub work_marks: &'a [Range<usize>],
}

pub(in crate::ui) struct Comparison<'a> {
    pub base: Layout<'a>,
    bands: Vec<Band>,
    work_rows: Vec<usize>,
    base_marks: Marks,
    work_marks: Marks,
}

type Marks = BTreeMap<usize, Vec<Range<usize>>>;

impl<'a> Layout<'a> {
    #[cfg(test)]
    pub(crate) fn with_comparison(
        snapshot: &'a Snapshot,
        document: &'a RenderedMarkdown,
        width: u16,
        images: &[Option<DynamicImage>],
        mode: ImageMode,
    ) -> Self {
        Self::comparison_layout(snapshot, document, width, |i| images.get(i)?.as_ref(), mode)
    }

    pub(crate) fn with_shared_comparison(
        snapshot: &'a Snapshot,
        document: &'a RenderedMarkdown,
        width: u16,
        images: &[Option<Arc<DynamicImage>>],
        mode: ImageMode,
    ) -> Self {
        Self::comparison_layout(
            snapshot,
            document,
            width,
            |i| images.get(i)?.as_deref(),
            mode,
        )
    }

    fn comparison_layout<'image>(
        snapshot: &'a Snapshot,
        document: &'a RenderedMarkdown,
        width: u16,
        image_at: impl FnMut(usize) -> Option<&'image DynamicImage>,
        mode: ImageMode,
    ) -> Self {
        let (base_width, _, work_width) = columns(width);
        let base = Self::with_images(&snapshot.base, base_width, &[], ImageMode::Text);
        let mut work = Self::with_image_source(document, work_width, image_at, mode);
        let blocks = &snapshot.difference.blocks;
        let base_counts = counts(&base, blocks, |block| block.base.as_ref());
        let work_counts = counts(&work, blocks, |block| block.work.as_ref());
        let (mut aligned_at, mut base_at, mut work_at) = (0, 0, 0);
        let mut bands = Vec::with_capacity(blocks.len());
        let mut base_marks = Marks::new();
        let mut work_marks = Marks::new();
        for (i, block) in blocks.iter().enumerate() {
            let left = base_at..base_at + base_counts[i];
            let right = work_at..work_at + work_counts[i];
            let kind = match (&block.base, &block.work) {
                (None, Some(_)) => Kind::Added,
                (Some(_), None) => Kind::Removed,
                (Some(base_side), Some(work_side))
                    if !base_side.changes.is_empty() || !work_side.changes.is_empty() =>
                {
                    mark(&base, left.clone(), &base_side.changes, &mut base_marks);
                    mark(&work, right.clone(), &work_side.changes, &mut work_marks);
                    Kind::Changed
                }
                _ => Kind::Same,
            };
            // A structural change can have no glyphs (or the left pane can
            // be hidden at width one), but still has a navigation stop.
            let length = left
                .len()
                .max(right.len())
                .max(usize::from(width != 0 && kind != Kind::Same));
            let aligned = aligned_at..aligned_at + length;
            let whole_structure = [&block.base, &block.work]
                .into_iter()
                .flatten()
                .flat_map(|side| &side.changes)
                .any(|change| matches!(change, Change::Structure(_)));
            let focus = if kind == Kind::Changed && !whole_structure {
                let first = |marks: &Marks, rows: &Range<usize>| {
                    marks
                        .range(rows.clone())
                        .next()
                        .map(|(&row, _)| row - rows.start)
                };
                aligned.start
                    + first(&base_marks, &left)
                        .into_iter()
                        .chain(first(&work_marks, &right))
                        .min()
                        .unwrap_or(0)
            } else {
                aligned.start
            };
            (aligned_at, base_at, work_at) = (aligned.end, left.end, right.end);
            bands.push(Band {
                aligned,
                base: left,
                work: right,
                kind,
                focus,
            });
        }
        // Do not discard an unmapped rendered row, even if a snapshot has
        // no source block on that side.
        let left = base_at..base.rows.len();
        let right = work_at..work.rows.len();
        let tail = left.len().max(right.len());
        if tail > 0 {
            bands.push(Band {
                aligned: aligned_at..aligned_at + tail,
                base: left,
                work: right,
                kind: Kind::Same,
                focus: aligned_at,
            });
            aligned_at += tail;
        }
        let work_rows = align_work(&mut work, document, &bands, aligned_at);
        work.comparison = Some(Box::new(Comparison {
            base,
            bands,
            work_rows,
            base_marks,
            work_marks,
        }));
        work
    }
}

fn counts(
    layout: &Layout<'_>,
    blocks: &[AlignedBlock],
    side: impl Fn(&AlignedBlock) -> Option<&BlockSide>,
) -> Vec<usize> {
    let mut counts = vec![0; blocks.len()];
    let Some(document) = layout.document.as_deref() else {
        return counts;
    };
    let sources: Vec<_> = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, block)| side(block).map(|side| (side.source.start, i)))
        .collect();
    let Some(&(_, first)) = sources.first() else {
        return counts;
    };
    let mut anchors: Vec<_> = (0..document.line_ranges().len())
        .map(|row| document.source_map.logical_source_start(row))
        .collect();
    for table in &document.tables {
        let Some(header) = table
            .lines
            .iter()
            .position(|row| matches!(row, TableLine::Cells(_)))
        else {
            continue;
        };
        let at = table.start + header;
        // The opening border belongs to the header. Subsequent generated
        // separators go with the preceding actual table row.
        let source = anchors[at];
        anchors[table.start..at].fill(source);
    }
    let mut owner = first;
    let mut next = 1;
    for (rows, source) in layout.logical_rows.windows(2).zip(anchors) {
        if let Some(at) = source {
            while sources.get(next).is_some_and(|&(start, _)| start <= at) {
                owner = sources[next].1;
                next += 1;
            }
        }
        counts[owner] += rows[1] - rows[0];
    }
    counts
}

fn merge(mut spans: Vec<SourceSpan>) -> Vec<SourceSpan> {
    spans.sort_unstable();
    let mut merged: Vec<SourceSpan> = Vec::new();
    for span in spans {
        if let Some(last) = merged.last_mut().filter(|last| span.start <= last.end) {
            last.end = last.end.max(span.end);
        } else {
            merged.push(span);
        }
    }
    merged
}

fn intersects(spans: &[SourceSpan], source: SourceSpan) -> bool {
    let at = spans.partition_point(|span| span.end <= source.start);
    spans.get(at).is_some_and(|span| span.intersects(source))
}

fn mark(layout: &Layout<'_>, rows: Range<usize>, changes: &[Change], output: &mut Marks) {
    let Some(document) = layout.document.as_deref() else {
        return;
    };
    let textual = merge(
        changes
            .iter()
            .filter_map(|change| {
                if let Change::Text(span) = change {
                    Some(*span)
                } else {
                    None
                }
            })
            .collect(),
    );
    let destinations = merge(
        changes
            .iter()
            .filter_map(|change| {
                if let Change::LinkDestination(span) = change {
                    Some(*span)
                } else {
                    None
                }
            })
            .collect(),
    );
    if textual.is_empty() && destinations.is_empty() {
        // The gutter also reports changes without an addressable glyph, such
        // as an empty table column or an image's binary-independent reference.
        return;
    }
    let mut row = layout
        .logical_rows
        .partition_point(|&start| start <= rows.start)
        .saturating_sub(1);
    for physical in rows {
        while layout
            .logical_rows
            .get(row + 1)
            .is_some_and(|&start| start <= physical)
        {
            row += 1;
        }
        let start = document.line_ranges()[row].start;
        let suffixes: Vec<_> = document
            .source_map
            .link_suffixes(row)
            .filter(|&(_, source)| intersects(&destinations, source))
            .map(|(bytes, _)| bytes.start + 2..bytes.end - 1)
            .collect();
        let mut columns: Vec<Range<usize>> = Vec::new();
        for cell in &layout.rows[physical].cells {
            let bytes = cell.bytes.start - start..cell.bytes.end - start;
            if suffixes
                .iter()
                .any(|suffix| suffix.start < bytes.end && bytes.start < suffix.end)
                || document
                    .source_map
                    .span(row, bytes)
                    .is_some_and(|source| intersects(&textual, source))
            {
                if let Some(last) = columns
                    .last_mut()
                    .filter(|last| last.end == cell.columns.start)
                {
                    last.end = cell.columns.end;
                } else {
                    columns.push(cell.columns.clone());
                }
            }
        }
        if !columns.is_empty() {
            output.insert(physical, columns);
        }
    }
}

fn align_work(
    layout: &mut Layout<'_>,
    document: &RenderedMarkdown,
    bands: &[Band],
    length: usize,
) -> Vec<usize> {
    let original = mem::take(&mut layout.rows);
    let mut rows = original.into_iter();
    let mut lines = mem::take(&mut layout.text.lines).into_iter();
    let mut real = Vec::new();
    layout.rows.reserve(length);
    layout.text.lines.reserve(length);
    for band in bands {
        let count = band.work.len();
        real.extend(band.aligned.start..band.aligned.start + count);
        layout.rows.extend(rows.by_ref().take(count));
        layout.text.lines.extend(lines.by_ref().take(count));
        for _ in count..band.aligned.len() {
            layout.rows.push(Row {
                anchor: ViewAnchor::text(0),
                cells: Vec::new(),
            });
            layout.text.lines.push(Line::default());
        }
    }
    debug_assert!(rows.next().is_none() && lines.next().is_none());
    for row in &mut layout.logical_rows {
        *row = real.get(*row).copied().unwrap_or(length);
    }
    let remap_range = |rows: &Range<usize>| real[rows.start]..real[rows.end - 1] + 1;
    for (_, rows) in &mut layout.reflowed {
        *rows = remap_range(rows);
    }
    for image in &mut layout.images {
        image.rows = remap_range(&image.rows);
    }
    layout.cursor = Some(cursor::build(layout, document));
    real
}

impl Comparison<'_> {
    pub(super) fn into_prepared(self, base_document: Arc<RenderedMarkdown>) -> Comparison<'static> {
        Comparison {
            base: self.base.into_prepared(base_document, None),
            bands: self.bands,
            work_rows: self.work_rows,
            base_marks: self.base_marks,
            work_marks: self.work_marks,
        }
    }

    fn band(&self, row: usize) -> Option<(usize, &Band, usize)> {
        let index = self.bands.partition_point(|band| band.aligned.end <= row);
        let band = self.bands.get(index)?;
        Some((index, band, row - band.aligned.start))
    }

    pub(in crate::ui) fn display_row(&self, row: usize) -> Option<DisplayRow<'_>> {
        let (_, band, relative) = self.band(row)?;
        let base = (relative < band.base.len()).then_some(band.base.start + relative);
        let work = (relative < band.work.len()).then_some(band.work.start + relative);
        let base_marks = base
            .and_then(|row| self.base_marks.get(&row))
            .map_or(&[][..], Vec::as_slice);
        let work_marks = work
            .and_then(|row| self.work_marks.get(&row))
            .map_or(&[][..], Vec::as_slice);
        let kind = if band.kind == Kind::Changed
            && row != band.focus
            && base_marks.is_empty()
            && work_marks.is_empty()
        {
            Kind::Same
        } else {
            band.kind
        };
        Some(DisplayRow {
            kind,
            base,
            work,
            base_marks,
            work_marks,
        })
    }

    pub(super) fn anchor_at(&self, row: usize) -> Option<Anchor> {
        let (block, band, relative) = self.band(row)?;
        let base = if relative < band.work.len() || relative >= band.base.len() {
            None
        } else {
            self.base.anchor_at(band.base.start + relative)
        };
        Some(Anchor {
            block,
            target: AnchorTarget::Reading { base },
        })
    }

    pub(super) fn block_focus(&self, block: usize) -> Option<Range<usize>> {
        let band = self.bands.get(block)?;
        Some(band.focus..band.aligned.end)
    }

    pub(super) fn row_at(&self, anchor: Anchor, work: usize) -> Option<usize> {
        let band = self.bands.get(anchor.block)?;
        Some(match anchor.target {
            // Use the reprojected change, not a coincident reading offset
            // from the pane opposite the change.
            AnchorTarget::Change => band.focus,
            AnchorTarget::Reading { base: Some(anchor) } => {
                let relative = self.base.row_at(anchor).saturating_sub(band.base.start);
                band.aligned.start + relative.min(band.aligned.len().saturating_sub(1))
            }
            AnchorTarget::Reading { base: None } if band.aligned.contains(&work) => work,
            AnchorTarget::Reading { base: None } => band.aligned.start,
        })
    }

    pub(super) fn last_work_before(&self, end: usize) -> Option<usize> {
        let index = self.work_rows.partition_point(|&row| row < end);
        self.work_rows.get(index.checked_sub(1)?).copied()
    }

    pub(super) fn near_work_row(&self, row: usize) -> Option<usize> {
        let index = self.work_rows.partition_point(|&actual| actual < row);
        self.work_rows
            .get(index)
            .or_else(|| self.work_rows.last())
            .copied()
    }

    pub(super) fn work_row_at(&self, rows: &[Row], position: ViewAnchor) -> usize {
        let real = RealRows {
            rows,
            indices: &self.work_rows,
        };
        self.work_rows
            .get(real.row_at(position))
            .copied()
            .unwrap_or(0)
    }
}

struct RealRows<'a> {
    rows: &'a [Row],
    indices: &'a [usize],
}

impl ViewRows for RealRows<'_> {
    fn len(&self) -> usize {
        self.indices.len()
    }

    fn anchor_at(&self, row: usize) -> Option<ViewAnchor> {
        Some(self.rows[*self.indices.get(row)?].anchor)
    }

    fn row_at(&self, position: ViewAnchor) -> usize {
        self.row_at_ordered(position)
    }
}
