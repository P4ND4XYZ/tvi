use std::ops::Range;

use crate::markdown::{MarkdownResources, SourceSpan};

use super::super::{Direction, ViewAnchor, ViewRows, Viewport, search::Search};
use super::DocumentLink;

pub(crate) struct Markdown {
    text: String,
    links: Vec<DocumentLink>,
    resources: MarkdownResources,
    search: Search,
}

impl Markdown {
    pub(super) fn new(text: String, links: Vec<DocumentLink>) -> Self {
        Self {
            text,
            links,
            resources: MarkdownResources::default(),
            search: Search::default(),
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(in crate::app) fn source_line(&self, byte: usize) -> SourceSpan {
        let text = self.text.as_bytes();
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
            let prefix = &self.text.as_bytes()[..byte];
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

    #[cfg(test)]
    pub(crate) fn resources(&self) -> &MarkdownResources {
        &self.resources
    }

    pub(super) fn display_input(&mut self) -> (&str, &mut MarkdownResources) {
        (&self.text, &mut self.resources)
    }

    pub(super) fn freeze_for_history(&mut self) {
        // A page left before its first draw (e.g. by Lua) must not convert on return.
        self.resources.pending_diagrams.get_or_insert_default();
    }

    pub(super) fn inherit_search(&mut self, old: &mut Self) {
        self.search = std::mem::take(&mut old.search);
    }

    pub(super) fn reset_search(&mut self) {
        self.search = Search::default();
    }

    pub(super) fn search(&self) -> &Search {
        &self.search
    }

    pub(super) fn highlights(&self) -> (&[Range<usize>], Option<&Range<usize>>) {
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
        self.search.submit(query, direction, text, offset);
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
            viewport.search_target(hit.start, rows);
            None
        } else if self.search.query().is_empty() {
            Some("No previous search".into())
        } else {
            Some("No matches".into())
        }
    }

    pub(super) fn remap_diagram_positions(
        &mut self,
        anchor: &mut ViewAnchor,
        text: &str,
        edits: &[(Range<usize>, Range<usize>)],
    ) {
        if edits.is_empty() {
            return;
        }
        // Only the contents change: an empty marker and its code block each
        // retain the logical newline separating them from the next block.
        let remap = |offset: usize| {
            let mut ends = (0, 0);
            for (old, new) in edits {
                if offset < old.start {
                    break;
                }
                if offset <= old.end {
                    return new.start;
                }
                ends = (old.end, new.end);
            }
            ends.1 + (offset - ends.0)
        };
        if let Some((_, new)) = edits
            .iter()
            .find(|(old, _)| old.start <= anchor.byte && anchor.byte <= old.end)
        {
            anchor.image_row = if new.is_empty() { 0 } else { u16::MAX };
        }
        anchor.byte = remap(anchor.byte);
        self.search.refresh(text, remap, anchor.byte);
    }

    pub(super) fn refresh_reloaded_positions(&mut self, anchor: &mut usize, text: &str) {
        *anchor = (*anchor).min(text.len());
        self.search.refresh(text, |offset| offset, *anchor);
    }
}
