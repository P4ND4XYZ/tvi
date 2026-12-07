use std::{ops::Range, sync::Arc};

use crate::markdown::{MarkdownResources, SourceSpan};

use super::super::{Direction, ViewRows, Viewport, edit::EditBuffer, search::Search};
use super::DocumentLink;

pub(crate) struct Markdown {
    pub(in crate::app) edit: EditBuffer,
    links: Vec<DocumentLink>,
    resources: MarkdownResources,
    search: Search,
}

impl Markdown {
    pub(super) fn new(text: Arc<String>, links: Vec<DocumentLink>) -> Self {
        Self {
            edit: EditBuffer::new(text),
            links,
            resources: MarkdownResources::default(),
            search: Search::default(),
        }
    }

    pub(crate) fn text(&self) -> &str {
        self.shared_text()
    }

    pub(crate) fn shared_text(&self) -> &Arc<String> {
        self.edit.shared_text()
    }

    pub(in crate::app) fn source_line(&self, byte: usize) -> SourceSpan {
        let text = self.text().as_bytes();
        let start = text[..byte]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let end = text[byte..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(text.len(), |i| byte + i + 1);
        SourceSpan { start, end }
    }

    pub(crate) fn source_coordinates(&self, span: SourceSpan) -> [(usize, usize); 2] {
        [span.start, span.end].map(|byte| {
            let prefix = &self.text().as_bytes()[..byte];
            let start = prefix
                .iter()
                .rposition(|&byte| byte == b'\n')
                .map_or(0, |i| i + 1);
            let line = prefix[..start]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count()
                + 1;
            (line, byte - start + 1)
        })
    }

    pub(super) fn links(&self) -> &[DocumentLink] {
        &self.links
    }

    pub(super) fn set_resources(&mut self, resources: MarkdownResources) {
        self.resources = resources;
    }

    pub(super) fn replace_indexes(
        &mut self,
        resources: MarkdownResources,
        links: Vec<DocumentLink>,
    ) {
        self.resources = resources;
        self.links = links;
        self.search.invalidate_offsets();
    }

    pub(super) fn diagram_state(&self) -> crate::markdown::DiagramState {
        self.resources.diagram_state()
    }

    #[cfg(test)]
    pub(crate) fn resources(&self) -> &MarkdownResources {
        &self.resources
    }

    pub(super) fn display_input(&mut self) -> (&str, &mut MarkdownResources) {
        (self.edit.shared_text(), &mut self.resources)
    }

    pub(super) fn freeze_for_history(&mut self) {
        // A page left before its first draw (e.g. by Lua) must not convert on return.
        self.resources.successful_diagrams.get_or_insert_default();
    }

    pub(super) fn inherit_search(&mut self, old: &mut Self) {
        self.search = std::mem::take(&mut old.search);
    }

    pub(super) fn reset_search(&mut self) {
        self.search = Search::default();
    }

    pub(in crate::app) fn search(&self) -> &Search {
        &self.search
    }

    pub(in crate::app) fn search_mut(&mut self) -> &mut Search {
        &mut self.search
    }

    pub(super) fn highlights(&self) -> (&[crate::app::TextHit], Option<&crate::app::TextHit>) {
        if self.search.highlights {
            (self.search.matches(), self.search.current())
        } else {
            (&[], None)
        }
    }

    pub(super) fn hide_highlights(&mut self) {
        self.search.highlights = false;
    }

    pub(super) fn submit_search(
        &mut self,
        viewport: &mut Viewport,
        rows: &impl ViewRows,
        text: &str,
        query: String,
        direction: Direction,
    ) -> Option<String> {
        let offset = rows.anchor_at(viewport.top).unwrap_or(viewport.anchor).byte;
        self.search.submit(query, direction, text, offset, rows);
        self.reveal_search(viewport, rows)
    }

    pub(super) fn repeat_search(
        &mut self,
        viewport: &mut Viewport,
        rows: &impl ViewRows,
        reverse: bool,
    ) -> Option<String> {
        self.search.step(reverse);
        self.reveal_search(viewport, rows)
    }

    fn reveal_search(&self, viewport: &mut Viewport, rows: &impl ViewRows) -> Option<String> {
        if let Some(hit) = self.search.current() {
            viewport.search_target(hit.anchor, rows);
            None
        } else if self.search.query().is_empty() {
            Some("No previous search".into())
        } else {
            Some("No matches".into())
        }
    }

    pub(super) fn restore_display_positions(
        &mut self,
        anchor: &mut usize,
        text: &str,
        expansions: &[Range<usize>],
        uncertain: bool,
    ) {
        if expansions.is_empty() && !uncertain {
            return;
        }
        // Each restored block replaces one empty line. Its new byte range is the
        // number of bytes added, excluding the newline that already followed it.
        let remap = |offset| Self::expanded_offset(offset, expansions);
        *anchor = remap(*anchor);
        self.search.refresh(text, remap, *anchor);
    }

    pub(super) fn expanded_offset(offset: usize, expansions: &[Range<usize>]) -> usize {
        let mut added = 0;
        for range in expansions {
            if offset <= range.start - added {
                break;
            }
            added += range.len();
        }
        offset + added
    }

    pub(super) fn collapse_diagram_positions(
        &mut self,
        anchor: &mut usize,
        text: &str,
        ranges: &[Range<usize>],
    ) {
        let remap = |offset| Self::collapsed_offset(offset, ranges);
        *anchor = remap(*anchor);
        self.search.refresh(text, remap, *anchor);
    }

    pub(super) fn collapsed_offset(offset: usize, ranges: &[Range<usize>]) -> usize {
        let removed = ranges
            .iter()
            .take_while(|range| range.start < offset)
            .map(|range| offset.min(range.end) - range.start)
            .sum::<usize>();
        offset - removed
    }

    pub(super) fn refresh_reloaded_positions(&mut self, anchor: &mut usize, text: &str) {
        *anchor = (*anchor).min(text.len());
        self.search.refresh(text, |offset| offset, *anchor);
    }
}
