use std::{
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

mod markdown;

use crate::markdown::{
    DiagramState, MarkdownRenderer, MarkdownResources, tui_markdown::TuiMarkdown,
};

pub(crate) use self::markdown::Markdown;
use super::{App, Direction, PreparedSearch, SearchQuery, ViewRows, Viewport};
use std::ops::Range;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

pub struct Document {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) path: PathBuf,
    content: Markdown,
}

pub struct DocumentLink {
    pub id: u64,
    pub label: String,
    pub target: String,
}

impl Document {
    pub(super) fn refresh_edited_markdown(&mut self) {
        let markdown = &mut self.content;
        let mut resources = TuiMarkdown.resources(markdown.text());
        let links = std::mem::take(&mut resources.links)
            .into_iter()
            .map(|link| DocumentLink {
                id: next_id(),
                label: link.label,
                target: link.target,
            })
            .collect();
        markdown.replace_indexes(resources, links);
    }

    #[cfg(test)]
    pub fn new(
        name: String,
        markdown: String,
        path: PathBuf,
        links: Vec<(String, String)>,
    ) -> Self {
        Self::with_markdown_text(name, Arc::new(markdown), path, links)
    }

    pub(crate) fn with_markdown_text(
        name: String,
        markdown: Arc<String>,
        path: PathBuf,
        links: Vec<(String, String)>,
    ) -> Self {
        Self {
            id: next_id(),
            name,
            path,
            content: Markdown::new(
                markdown,
                links
                    .into_iter()
                    .map(|(label, target)| DocumentLink {
                        id: next_id(),
                        label,
                        target,
                    })
                    .collect(),
            ),
        }
    }

    pub fn with_resources(mut self, resources: MarkdownResources) -> Self {
        self.content.set_resources(resources);
        self
    }

    pub(super) fn links(&self) -> &[DocumentLink] {
        self.content.links()
    }

    pub(crate) fn markdown(&self) -> Option<&Markdown> {
        Some(&self.content)
    }

    pub(super) fn markdown_mut(&mut self) -> Option<&mut Markdown> {
        Some(&mut self.content)
    }

    pub(crate) fn markdown_display_input(
        app: &mut App,
    ) -> Option<(&Path, &str, &mut MarkdownResources)> {
        app.document.display_input()
    }

    pub(crate) fn display_input(&mut self) -> Option<(&Path, &str, &mut MarkdownResources)> {
        let (text, resources) = self.content.display_input();
        Some((&self.path, text, resources))
    }

    pub(crate) fn diagram_state(&self) -> DiagramState {
        self.content.diagram_state()
    }

    pub(crate) fn install_diagram_state(app: &mut App, state: DiagramState) {
        if let Some((_, _, resources)) = Self::markdown_display_input(app) {
            resources.set_diagram_state(state);
        }
    }

    pub(crate) fn departing_markdown_resources(
        app: &mut App,
        id: u64,
    ) -> Option<&mut MarkdownResources> {
        let departing = &mut app.history.last_mut()?.document;
        if departing.id != id {
            return None;
        }
        Some(departing.markdown_mut()?.display_input().1)
    }

    pub(crate) fn restore_display_positions(
        app: &mut App,
        text: &str,
        expansions: &[Range<usize>],
        uncertain: bool,
    ) {
        if let Some(markdown) = app.document.markdown_mut() {
            markdown.restore_display_positions(
                &mut app.viewport.anchor.byte,
                text,
                expansions,
                uncertain,
            );
        }
    }

    pub(crate) fn collapse_diagram_positions(app: &mut App, text: &str, ranges: &[Range<usize>]) {
        if let Some(markdown) = app.document.markdown_mut() {
            markdown.collapse_diagram_positions(&mut app.viewport.anchor.byte, text, ranges);
        }
    }

    pub(crate) fn refresh_reloaded_positions(app: &mut App, text: &str) {
        if let Some(markdown) = app.document.markdown_mut() {
            markdown.refresh_reloaded_positions(&mut app.viewport.anchor.byte, text);
        }
    }

    pub(crate) fn search_query_for_frame(app: &App) -> SearchQuery {
        app.document.content.search().snapshot()
    }

    pub(crate) fn search_matches_frame(app: &App, prepared: &PreparedSearch) -> bool {
        app.document.content.search().matches_prepared(prepared)
    }

    pub(crate) fn install_prepared_expansion(
        app: &mut App,
        search: PreparedSearch,
        expansions: &[Range<usize>],
        limit: usize,
    ) {
        Self::install_prepared_positions(app, search, |offset| {
            Markdown::expanded_offset(offset, expansions).min(limit)
        });
    }

    pub(crate) fn install_prepared_collapse(
        app: &mut App,
        search: PreparedSearch,
        removed: &[Range<usize>],
    ) {
        Self::install_prepared_positions(app, search, |offset| {
            Markdown::collapsed_offset(offset, removed)
        });
    }

    fn install_prepared_positions(
        app: &mut App,
        search: PreparedSearch,
        remap: impl Fn(usize) -> usize,
    ) {
        app.viewport.anchor.byte = remap(app.viewport.anchor.byte);
        if let Some(target) = &mut app.viewport.line_target {
            target.byte = remap(target.byte);
        }
        app.remap_saved_comparison_position(&remap);
        if let Some(markdown) = app.document.markdown_mut() {
            markdown
                .search_mut()
                .apply_prepared(search, app.viewport.anchor.byte, remap);
        }
    }

    pub(super) fn freeze_for_history(&mut self) {
        self.content.freeze_for_history();
    }

    pub(super) fn reset_search(&mut self) {
        self.content.reset_search();
    }

    pub(super) fn inherit_search(&mut self, old: &mut Self) {
        self.content.inherit_search(&mut old.content);
    }

    pub(super) fn search_query(&self) -> &str {
        self.content.search().query()
    }

    pub(super) fn search_selection(&self) -> Option<(usize, usize)> {
        self.content.search().selection()
    }

    pub(super) fn search_highlights_enabled(&self) -> bool {
        self.content.search().highlights
    }

    pub(super) fn text_highlights(&self) -> (&[super::TextHit], Option<&super::TextHit>) {
        self.content.highlights()
    }

    pub(super) fn hide_highlights(&mut self) {
        self.content.hide_highlights();
    }

    pub(super) fn submit_search(
        &mut self,
        viewport: &mut Viewport,
        rows: &impl ViewRows,
        text: &str,
        query: String,
        direction: Direction,
    ) -> Option<String> {
        self.content
            .submit_search(viewport, rows, text, query, direction)
    }

    pub(super) fn repeat_search(
        &mut self,
        viewport: &mut Viewport,
        rows: &impl ViewRows,
        reverse: bool,
    ) -> Option<String> {
        self.content.repeat_search(viewport, rows, reverse)
    }

    pub(super) fn resolve_link(&self, id: u64) -> Result<PathBuf, String> {
        let link = self
            .links()
            .iter()
            .find(|link| link.id == id)
            .ok_or_else(|| "Link does not belong to the current document".to_owned())?;
        let target = Path::new(&link.target);
        if target.has_root() || matches!(target.components().next(), Some(Component::Prefix(_))) {
            return Err("Link target is not a relative path".into());
        }
        let parent = self.path.parent().unwrap_or_else(|| Path::new(""));
        Ok(parent.join(target))
    }
}
