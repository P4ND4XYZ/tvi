use std::sync::Arc;

use crate::markdown::{
    MarkdownRenderer, MarkdownResources, RenderedMarkdown, diff::Difference,
    tui_markdown::TuiMarkdown,
};

use super::{App, Direction, ViewAnchor, ViewRows};

/// A completed comparison for the current working document. The basis has no
/// image resources from the working tree. Its rendered text is reusable.
pub(crate) struct Snapshot {
    pub base: Arc<RenderedMarkdown>,
    pub difference: Difference,
}

impl Snapshot {
    /// Render checked-out text without looking up image or Mermaid resources.
    pub(crate) fn render_base(source: &str) -> Arc<RenderedMarkdown> {
        Arc::new(TuiMarkdown.render_document(source, 0, &MarkdownResources::default()))
    }
}

/// Unlike a right-hand search offset, this can name a row without working text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub(crate) block: usize,
    pub(crate) target: AnchorTarget,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnchorTarget {
    Reading { base: Option<ViewAnchor> },
    Change,
}

pub(super) struct Active {
    snapshot: Arc<Snapshot>,
    saved: (ViewAnchor, Option<ViewAnchor>),
    selected: Option<usize>,
    pending: bool,
    seed_origin: bool,
}

impl App {
    /// Accept an off-thread result only for the currently displayed generation.
    /// Ordinary rendering never produces or recomputes this comparison.
    #[cfg(test)]
    pub(crate) fn install_comparison(
        &mut self,
        generation: (u64, u64),
        snapshot: Arc<Snapshot>,
    ) -> bool {
        self.install_comparison_with_navigation(generation, snapshot, &[])
    }

    pub(crate) fn install_comparison_with_navigation(
        &mut self,
        generation: (u64, u64),
        snapshot: Arc<Snapshot>,
        navigation: &[Option<usize>],
    ) -> bool {
        if (self.document_id(), self.display_epoch()) != generation
            || self.document.markdown().is_none()
        {
            return false;
        }
        let saved = self
            .comparison
            .as_ref()
            .map_or((self.viewport.anchor, self.viewport.line_target), |prior| {
                prior.saved
            });
        let selected = self
            .comparison
            .as_ref()
            .and_then(|prior| navigation.get(prior.selected?))
            .copied()
            .flatten();
        self.comparison = Some(Active {
            snapshot,
            saved,
            selected,
            pending: selected.is_some(),
            seed_origin: self.comparison.is_none(),
        });
        self.viewport.diff_anchor = None;
        self.viewport.diff_block = None;
        self.viewport.diff_target = None;
        true
    }

    pub(crate) fn replace_comparison_document(&mut self, document: super::Document) {
        // The caller installs the matching snapshot in the same UI borrow,
        // retaining the ordinary position saved by the first snapshot.
        self.replace_document_content(document);
    }

    pub(super) fn resolve_diff_origin(&mut self, rows: &impl ViewRows) {
        if self
            .comparison
            .as_mut()
            .is_some_and(|active| std::mem::take(&mut active.seed_origin))
        {
            let position = self
                .viewport
                .line_target
                .map(|anchor| rows.row_at(anchor))
                .or_else(|| {
                    rows.cursor_grid()
                        .and_then(|grid| self.cursor_cell(grid))
                        .map(|cell| cell.row)
                });
            self.viewport.diff_target = position
                .and_then(|row| rows.diff_anchor_at(row))
                .map(|anchor| anchor.block);
        }
    }

    pub(crate) fn comparison(&self) -> Option<&Arc<Snapshot>> {
        self.comparison.as_ref().map(|active| &active.snapshot)
    }

    pub(crate) fn close_comparison(&mut self) -> bool {
        let Some((saved, line_target)) = self.comparison.as_ref().map(|active| active.saved) else {
            return false;
        };
        self.detach_comparison();
        self.viewport.anchor = saved;
        self.viewport.line_target = line_target;
        self.place_line_cursor(None);
        true
    }

    /// Leaving a document keeps the current working-side position for history,
    /// unlike explicitly closing its comparison.
    pub(super) fn detach_comparison(&mut self) {
        self.comparison = None;
        self.viewport.diff_anchor = None;
        self.viewport.diff_block = None;
        self.viewport.diff_target = None;
    }

    pub(crate) fn step_comparison(&mut self, direction: Direction) -> bool {
        let Some(active) = &mut self.comparison else {
            return false;
        };
        if self.help || self.viewport.height == 0 {
            return false;
        }
        let hunks = &active.snapshot.difference.hunks;
        let block = self.viewport.logical_diff_block().unwrap_or(0);
        let next = match (active.selected, direction) {
            (Some(i), Direction::Forward) => Some(i + 1),
            (Some(i), Direction::Backward) => i.checked_sub(1),
            (None, Direction::Forward) => Some(hunks.partition_point(|h| h.end <= block)),
            (None, Direction::Backward) => {
                hunks.partition_point(|h| h.start <= block).checked_sub(1)
            }
        };
        if let Some(i) = next.filter(|&i| i < hunks.len()) {
            active.selected = Some(i);
            active.pending = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn comparison_move_pending(&self) -> bool {
        self.comparison
            .as_ref()
            .is_some_and(|active| active.pending)
    }

    pub(super) fn remap_saved_comparison_position(&mut self, remap: impl Fn(usize) -> usize) {
        if let Some(active) = &mut self.comparison {
            active.saved.0.byte = remap(active.saved.0.byte);
            if let Some(target) = &mut active.saved.1 {
                target.byte = remap(target.byte);
            }
        }
    }

    pub(super) fn check_diff_navigation(&mut self) {
        // An ordinary move only restarts hunk navigation once the logical
        // reading position leaves the selected hunk.
        if let Some(active) = &mut self.comparison
            && let Some(i) = active.selected
            && self
                .viewport
                .logical_diff_block()
                .is_none_or(|block| !active.snapshot.difference.hunks[i].contains(&block))
        {
            active.selected = None;
            active.pending = false;
        }
    }

    pub(super) fn apply_diff_navigation(&mut self, rows: &impl ViewRows) {
        let Some(active) = &mut self.comparison else {
            return;
        };
        if !active.pending || self.viewport.height == 0 {
            return;
        }
        let Some(hunk) = active
            .selected
            .and_then(|i| active.snapshot.difference.hunks.get(i))
        else {
            return;
        };
        let Some((index, block)) = hunk
            .clone()
            .filter_map(|i| rows.diff_block_focus(i).map(|span| (i, span)))
            .find(|(_, rows)| !rows.is_empty())
        else {
            return;
        };
        active.pending = false;
        self.viewport.show(block.start, rows);
        // Keep the target (not the height-clamped top) through a resize.
        self.viewport.diff_anchor = Some(Anchor {
            block: index,
            target: AnchorTarget::Change,
        });
        self.viewport.diff_block = Some(index);
        self.viewport.diff_target = None;
        if let Some(anchor) = rows.anchor_at(block.start) {
            self.viewport.anchor = anchor;
        }
        self.place_line_cursor(
            rows.cursor_grid()
                .and_then(|grid| grid.in_rows(block.start, block.end).first().copied()),
        );
    }

    pub(super) fn diff_cursor_detached(&self) -> bool {
        // A deletion-only stop has no working cursor; do not select a cell on
        // a later row merely because it is also visible in the viewport.
        self.cursor_source().is_none()
            && self
                .comparison
                .as_ref()
                .is_some_and(|active| active.selected.is_some())
    }
}
