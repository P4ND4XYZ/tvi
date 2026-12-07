use std::{
    cell::Cell,
    collections::BTreeMap,
    io,
    ops::Range,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use image::DynamicImage;
use serde_json::json;

use crate::{
    app::{App, Document, PreparedSearch},
    images::{self, Budget},
    logging::{self, Level},
    markdown::{
        MarkdownResources, RenderedMarkdown,
        mermaid::{Diagram, extract},
        tui_markdown::TuiMarkdown,
    },
    mermaid::{Conversion, Failure, Mermaid, RasterLimits, TimeoutScope},
    terminal::ImageMode,
    ui::kitty_image_bounds,
};

mod worker;
use worker::{Event, Kind, Request};
pub(super) use worker::{Jobs, Updates};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Viewport {
    columns: u16,
    cell_width: u16,
    cell_height: u16,
}

impl Viewport {
    pub(super) fn new(columns: u16, mode: ImageMode) -> Option<Self> {
        let ImageMode::Kitty {
            cell_width,
            cell_height,
        } = mode
        else {
            return None;
        };
        kitty_image_bounds(columns, cell_width, cell_height)?;
        Some(Self {
            columns,
            cell_width,
            cell_height,
        })
    }

    fn limits(self, budget: Budget) -> RasterLimits {
        let (width, height) = kitty_image_bounds(self.columns, self.cell_width, self.cell_height)
            .expect("viewport was validated");
        RasterLimits {
            max_width: width.min(images::MAX_DIMENSION),
            max_height: height.min(images::MAX_DIMENSION),
            max_pixels: images::MAX_PIXELS,
            remaining_rgba_bytes: budget.remaining_rgba_bytes(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Target {
    pub epoch: u64,
    pub revision: u64,
    pub viewport: Viewport,
}

#[derive(Clone)]
pub(super) struct PreparedDisplay {
    pub document: Arc<RenderedMarkdown>,
    pub images: Vec<Option<Arc<DynamicImage>>>,
    diagrams: Arc<[Diagram]>,
    placements: Vec<Placement>,
    raster_sizes: BTreeMap<usize, Viewport>,
    budget: Budget,
    batch: Option<Batch>,
    mermaid_failures: Cell<usize>,
}

impl PreparedDisplay {
    pub(super) fn fork_for_updates(&self) -> Self {
        let copy = self.clone();
        copy.mermaid_failures.set(0);
        copy
    }

    pub(super) fn inherit_notices(&self, previous: &Self) {
        self.mermaid_failures
            .set(self.mermaid_failures.get() + previous.mermaid_failures.replace(0));
    }

    #[cfg(test)]
    fn has_pending_mermaid(&self) -> bool {
        self.batch.is_some()
    }

    pub(super) fn watches_mermaid_viewport(&self) -> bool {
        self.batch.is_some() || !self.raster_sizes.is_empty()
    }

    fn place_completed(
        &mut self,
        markdown: &str,
        resources: &mut MarkdownResources,
        added: Vec<(usize, DynamicImage)>,
        viewport: Viewport,
    ) -> Vec<Range<usize>> {
        if added.is_empty() {
            return Vec::new();
        }
        let mut removed = Vec::new();
        // Code ranges are in the old display. Remove only ranges for newly
        // placed diagrams; already-rendered diagrams occupy one empty line.
        let mut ranges = self.document.expanded_diagrams.iter();
        let mut decoded = added.into_iter().peekable();
        for (ordinal, slot) in &mut self.placements {
            if slot.is_none() {
                let range = ranges.next();
                if decoded.peek().is_some_and(|(id, _)| id == ordinal)
                    && let Some((_, image)) = decoded.next()
                {
                    removed.extend(range.cloned());
                    self.budget.charge(&image);
                    *slot = Some(self.images.len());
                    self.images.push(Some(Arc::new(image)));
                    self.raster_sizes.insert(*ordinal, viewport);
                }
            }
        }
        resources.successful_diagrams = Some(successful(&self.placements));
        self.document =
            Arc::new(TuiMarkdown.render_with_diagrams(markdown, 0, resources, &self.placements));
        removed
    }
}

type Placement = (usize, Option<usize>);

#[derive(Clone)]
struct Batch {
    started: Arc<OnceLock<Instant>>,
    name: String,
    converted: usize,
    cache_hits: usize,
    failures: usize,
}

impl Batch {
    fn log(&self) {
        logging::emit(
            Level::Debug,
            "mermaid.summary",
            json!({
                "document": self.name, "converted": self.converted, "cache_hits": self.cache_hits,
                "fallbacks": self.failures,
                "elapsed_ms": self.started.get().map_or(0, |start| start.elapsed().as_millis()),
            }),
        );
    }

    fn record_diagram(
        &mut self,
        line: usize,
        conversion: Conversion,
        timeout_limit: Option<Duration>,
        remaining: usize,
    ) -> Option<DynamicImage> {
        match conversion.result {
            Ok(image) => {
                if conversion.cache_hit {
                    self.cache_hits += 1;
                } else {
                    self.converted += 1;
                }
                return Some(image);
            }
            Err(Failure::Timeout(scope)) => {
                let mut fields = json!({
                    "document": self.name,
                    "scope": match scope {
                        TimeoutScope::Diagram => "diagram",
                        TimeoutScope::Document => "document",
                    },
                    "limit_ms": timeout_limit.map(|limit| limit.as_millis()),
                    "fallback": "code",
                });
                if scope == TimeoutScope::Document {
                    fields["remaining"] = (remaining + 1).into();
                } else {
                    fields["line"] = line.into();
                }
                logging::emit(Level::Warn, "mermaid.timeout", fields);
            }
            Err(failure) => {
                if let Some((stage, reason)) = failure.diagnostic() {
                    logging::emit(
                        Level::Warn,
                        "mermaid.convert_failed",
                        json!({
                            "document": self.name, "line": line, "stage": stage, "reason": reason,
                            "elapsed_ms": conversion.elapsed.as_millis(), "fallback": "code",
                        }),
                    );
                }
            }
        }
        self.failures += 1;
        None
    }

    fn fail_remaining(&mut self, resources: &mut MarkdownResources) {
        self.failures += resources.pending_diagrams.len() + resources.unshown_diagrams.len();
        resources.pending_diagrams.clear();
        resources.unshown_diagrams.clear();
    }
}

pub(super) fn prepare(app: &mut App, mode: ImageMode, render_mermaid: bool) -> PreparedDisplay {
    let Some((path, markdown, resources)) = Document::markdown_display_input(app) else {
        unreachable!("only Markdown documents use Markdown preparation");
    };
    let (display, expansion) = prepare_input(path, markdown, resources, mode, render_mermaid);
    expansion.apply(app, display.document.search_text());
    display
}

pub(super) struct Expansion {
    ranges: Vec<Range<usize>>,
    uncertain: bool,
}

impl Expansion {
    pub(super) fn apply(self, app: &mut App, search_text: &str) {
        Document::restore_display_positions(app, search_text, &self.ranges, self.uncertain);
    }

    pub(super) fn apply_prepared(self, app: &mut App, len: usize, search: PreparedSearch) {
        Document::install_prepared_expansion(app, search, &self.ranges, len);
    }
}

pub(super) fn prepare_document(
    document: &mut Document,
    mode: ImageMode,
    render_mermaid: bool,
) -> (PreparedDisplay, Expansion) {
    let (path, markdown, resources) = document.display_input().expect("Markdown preparation");
    prepare_input(path, markdown, resources, mode, render_mermaid)
}

fn prepare_input(
    path: &std::path::Path,
    markdown: &str,
    resources: &mut MarkdownResources,
    mode: ImageMode,
    render_mermaid: bool,
) -> (PreparedDisplay, Expansion) {
    let mut budget = Budget::default();
    // Local images keep their original indices and have priority in the shared budget.
    let images = if mode == ImageMode::Text {
        Vec::new()
    } else {
        images::load(path, &resources.images, &mut budget)
            .into_iter()
            .map(|image| image.map(Arc::new))
            .collect()
    };
    let render_mermaid = render_mermaid && mode != ImageMode::Text;
    let previous = resources.successful_diagrams.take();
    let pending = std::mem::take(&mut resources.pending_diagrams);
    let unshown = std::mem::take(&mut resources.unshown_diagrams);
    let mut placements = Vec::new();
    let diagrams = if render_mermaid || previous.as_ref().is_some_and(|ids| !ids.is_empty()) {
        extract(markdown)
    } else {
        Vec::new()
    };
    {
        for diagram in &diagrams {
            let ordinal = diagram.ordinal;
            let shown = previous
                .as_ref()
                .is_some_and(|ids| ids.binary_search(&ordinal).is_ok());
            let retry =
                render_mermaid && (previous.is_none() || pending.binary_search(&ordinal).is_ok());
            // Both kinds of earlier success are cache-only, but only an already
            // shown diagram needs position correction when expanding back to code.
            let restore = render_mermaid && (shown || unshown.binary_search(&ordinal).is_ok());
            if restore {
                resources.unshown_diagrams.push(ordinal);
            } else if retry {
                resources.pending_diagrams.push(ordinal);
            }
            if shown || retry || restore {
                placements.push((ordinal, None));
            }
        }
    }

    let document = TuiMarkdown.render_with_diagrams(markdown, 0, resources, &placements);
    let uncertain = document.expanded_diagrams.len() != placements.len();
    let expansions = placements
        .iter()
        .zip(&document.expanded_diagrams)
        .filter(|((ordinal, _), _)| {
            previous
                .as_ref()
                .is_some_and(|ids| ids.binary_search(ordinal).is_ok())
        })
        .map(|(_, range)| range.clone())
        .collect::<Vec<_>>();
    let mut batch = Batch {
        started: Arc::new(OnceLock::new()),
        name: logging::basename(path),
        converted: 0,
        cache_hits: 0,
        failures: 0,
    };
    if uncertain {
        batch.fail_remaining(resources);
        placements.clear();
        batch.log();
    }
    resources.successful_diagrams = Some(Vec::new());
    let failures = batch.failures;
    let batch = (remaining(resources) != 0).then_some(batch);
    let display = PreparedDisplay {
        document: Arc::new(document),
        images,
        diagrams: diagrams.into(),
        placements,
        raster_sizes: BTreeMap::new(),
        budget,
        batch,
        mermaid_failures: Cell::new(failures),
    };
    (
        display,
        Expansion {
            ranges: expansions,
            uncertain: previous.is_some() && uncertain,
        },
    )
}

pub(super) fn queue(
    app: &mut App,
    display: &PreparedDisplay,
    renderer: &Mermaid,
    jobs: &mut Jobs,
    target: Target,
) {
    if display.batch.is_none()
        && display
            .raster_sizes
            .values()
            .all(|&size| size == target.viewport)
    {
        return;
    }
    let Some((_, _, resources)) = Document::markdown_display_input(app) else {
        return;
    };
    let mut initial = Vec::new();
    let mut replacements = Vec::new();
    for diagram in display.diagrams.iter() {
        let ordinal = diagram.ordinal;
        let owned = || Diagram {
            ordinal,
            line: diagram.line,
            source: diagram.source.clone(),
        };
        if resources.pending_diagrams.binary_search(&ordinal).is_ok() {
            initial.push((owned(), Kind::Initial));
        } else if resources.unshown_diagrams.binary_search(&ordinal).is_ok() {
            initial.push((owned(), Kind::Restore));
        } else if display
            .raster_sizes
            .get(&ordinal)
            .is_some_and(|&size| size != target.viewport)
        {
            replacements.push(owned());
        }
    }
    if !initial.is_empty() || !replacements.is_empty() {
        jobs.queue(Request {
            target,
            renderer: renderer.clone(),
            initial,
            replacements,
            budget: display.budget,
            started: display
                .batch
                .as_ref()
                .map_or_else(Arc::default, |batch| Arc::clone(&batch.started)),
        });
    }
}

fn successful(placements: &[Placement]) -> Vec<usize> {
    placements
        .iter()
        .filter_map(|&(ordinal, slot)| slot.map(|_| ordinal))
        .collect()
}

fn remaining(resources: &MarkdownResources) -> usize {
    resources.pending_diagrams.len() + resources.unshown_diagrams.len()
}

fn pending_ids(resources: &mut MarkdownResources, kind: Kind) -> &mut Vec<usize> {
    match kind {
        Kind::Initial => &mut resources.pending_diagrams,
        Kind::Restore => &mut resources.unshown_diagrams,
        Kind::Replace => unreachable!("replacing a displayed diagram is not history work"),
    }
}

pub(super) struct RecordedOutcomes {
    pub target: Target,
    outcomes: Vec<(usize, Kind, Result<(), Failure>)>,
}

impl RecordedOutcomes {
    pub(super) fn of(updates: &Updates) -> Self {
        Self {
            target: updates.target,
            outcomes: updates
                .events
                .iter()
                .filter_map(|event| match event {
                    Event::Diagram {
                        ordinal,
                        kind,
                        conversion,
                        ..
                    } if *kind != Kind::Replace => Some((
                        *ordinal,
                        *kind,
                        conversion.result.as_ref().map(|_| ()).map_err(|e| *e),
                    )),
                    _ => None,
                })
                .collect(),
        }
    }
}

pub(super) fn archive_completed(
    resources: &mut MarkdownResources,
    staged: Option<RecordedOutcomes>,
    completed: impl IntoIterator<Item = Updates>,
) {
    let outcomes = staged
        .into_iter()
        .chain(
            completed
                .into_iter()
                .map(|updates| RecordedOutcomes::of(&updates)),
        )
        .flat_map(|record| record.outcomes);
    let mut successes = Vec::new();
    for (ordinal, kind, result) in outcomes {
        let ids = pending_ids(resources, kind);
        let Ok(pending) = ids.binary_search(&ordinal) else {
            continue;
        };
        ids.remove(pending);
        match result {
            Ok(()) => successes.push(ordinal),
            Err(Failure::Timeout(TimeoutScope::Document)) => {
                resources.pending_diagrams.clear();
                resources.unshown_diagrams.clear();
                break;
            }
            Err(_) => {}
        }
    }
    if !successes.is_empty() {
        resources.unshown_diagrams.extend(successes);
        resources.unshown_diagrams.sort_unstable();
    }
}

pub(super) fn publish(app: &mut App, display: &mut PreparedDisplay, updates: Updates) {
    let Some((path, markdown, resources)) = Document::markdown_display_input(app) else {
        return;
    };
    let effects = publish_input(path, markdown, resources, display, updates);
    effects.apply(app, display.document.search_text());
}

pub(super) struct DiagramEffects {
    removed: Vec<Range<usize>>,
    credit: (Arc<AtomicUsize>, usize),
}

impl DiagramEffects {
    pub(super) fn apply(self, app: &mut App, text: &str) {
        if !self.removed.is_empty() {
            Document::collapse_diagram_positions(app, text, &self.removed);
        }
        self.credit.0.fetch_add(self.credit.1, Ordering::Release);
    }

    pub(super) fn changes_text(&self) -> bool {
        !self.removed.is_empty()
    }

    pub(super) fn apply_prepared(self, app: &mut App, search: Option<PreparedSearch>) {
        if let Some(search) = search {
            Document::install_prepared_collapse(app, search, &self.removed);
        }
        self.credit.0.fetch_add(self.credit.1, Ordering::Release);
    }
}

pub(super) fn publish_document(
    document: &mut Document,
    display: &mut PreparedDisplay,
    updates: Updates,
) -> DiagramEffects {
    let (path, markdown, resources) = document.display_input().expect("Markdown update");
    publish_input(path, markdown, resources, display, updates)
}

fn publish_input(
    path: &std::path::Path,
    markdown: &str,
    resources: &mut MarkdownResources,
    display: &mut PreparedDisplay,
    updates: Updates,
) -> DiagramEffects {
    let mut added = Vec::new();
    let mut freed = 0;
    let viewport = updates.target.viewport;
    for event in updates.events {
        match event {
            Event::Diagram {
                kind: Kind::Replace,
                ordinal,
                line,
                conversion,
                timeout_limit,
            } => match conversion.result {
                Ok(image) => {
                    let slot = display
                        .placements
                        .binary_search_by_key(&ordinal, |p| p.0)
                        .ok()
                        .and_then(|index| display.placements[index].1)
                        .expect("replacement has a displayed slot in this epoch");
                    display.budget.charge(&image);
                    let old = display.images[slot]
                        .replace(Arc::new(image))
                        .expect("displayed slot has pixels");
                    let released = old.as_bytes().len();
                    drop(old);
                    display.budget.release(released);
                    freed += released;
                    display.raster_sizes.insert(ordinal, viewport);
                }
                Err(Failure::Timeout(scope)) => logging::emit(
                    Level::Warn,
                    "mermaid.timeout",
                    json!({
                        "document": logging::basename(path),
                        "line": line, "scope": match scope {
                            TimeoutScope::Diagram => "diagram",
                            TimeoutScope::Document => "document",
                        },
                        "limit_ms": timeout_limit.map(|limit| limit.as_millis()),
                        "fallback": "keep_image",
                    }),
                ),
                Err(failure) => {
                    if let Some((stage, reason)) = failure.diagnostic() {
                        logging::emit(
                            Level::Warn,
                            "mermaid.convert_failed",
                            json!({
                                "document": logging::basename(path), "line": line,
                                "stage": stage, "reason": reason,
                                "elapsed_ms": conversion.elapsed.as_millis(),
                                "fallback": "keep_image",
                            }),
                        );
                    }
                }
            },
            Event::Diagram {
                kind,
                ordinal,
                line,
                conversion,
                timeout_limit,
            } => {
                let Some(batch) = &mut display.batch else {
                    continue;
                };
                let ids = pending_ids(resources, kind);
                let Ok(pending) = ids.binary_search(&ordinal) else {
                    continue;
                };
                ids.remove(pending);
                let document_timeout = matches!(
                    conversion.result,
                    Err(Failure::Timeout(TimeoutScope::Document))
                );
                if let Some(image) =
                    batch.record_diagram(line, conversion, timeout_limit, remaining(resources))
                {
                    added.push((ordinal, image));
                }
                if document_timeout {
                    batch.fail_remaining(resources);
                }
            }
            Event::Stopped(error) => {
                if let Some(batch) = &mut display.batch
                    && remaining(resources) != 0
                {
                    logging::emit(
                        Level::Warn,
                        "mermaid.worker_failed",
                        json!({
                            "document": batch.name,
                            "reason": error.map_or("stopped", io_reason),
                            "fallback": "code",
                        }),
                    );
                    batch.fail_remaining(resources);
                }
            }
        }
    }
    if remaining(resources) == 0
        && let Some(batch) = display.batch.take()
    {
        batch.log();
        display
            .mermaid_failures
            .set(display.mermaid_failures.get() + batch.failures);
    }
    let removed = display.place_completed(markdown, resources, added, viewport);
    DiagramEffects {
        removed,
        credit: (updates.released, freed),
    }
}

pub(super) fn show_notice(app: &mut App, display: &PreparedDisplay) {
    let count = display.mermaid_failures.replace(0);
    if count != 0 {
        app.set_notice(format!("Mermaidの図 {count} 件をコードで表示します"));
    }
}

fn io_reason(kind: io::ErrorKind) -> &'static str {
    logging::io_reason(&io::Error::from(kind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{Action, Direction, Motion, ViewRows},
        lua::Host,
        mermaid::Limits,
        session::{BODY_VIEW, Session, document_from_markdown, read_document},
        ui::layout::Layout,
    };
    use ratatui::{Terminal, backend::TestBackend};
    use std::{
        cell::RefCell,
        fs,
        path::Path,
        rc::Rc,
        sync::{
            Mutex,
            atomic::{AtomicU64, AtomicUsize, Ordering},
            mpsc,
        },
        thread,
    };

    const MODE: ImageMode = ImageMode::Kitty {
        cell_width: 10,
        cell_height: 20,
    };
    const TEST_WAIT: Duration = Duration::from_secs(45);
    const GATE_WAIT: Duration = Duration::from_secs(5);

    fn fixture(markdown: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.md");
        fs::write(&path, markdown).unwrap();
        (root, path)
    }

    fn session(path: &Path, renderer: Mermaid) -> Session {
        Session::with_images(read_document(path).unwrap(), MODE, Some(renderer))
    }

    fn shot(columns: u16) -> Option<Viewport> {
        Viewport::new(columns, MODE)
    }

    fn tick(state: &mut Session) {
        if let Some(updates) = state.mermaid_jobs.poll() {
            let viewport = updates.target.viewport;
            state.receive_mermaid(updates);
            state.publish_mermaid_for_frame(Some(viewport));
        }
    }

    fn start(state: &mut Session, viewport: Option<Viewport>) {
        drop(state.display());
        state.sync_mermaid_viewport(viewport);
        tick(state);
    }

    fn until(mut ready: impl FnMut() -> bool) {
        let started = Instant::now();
        while !ready() {
            assert!(
                started.elapsed() < TEST_WAIT,
                "Mermaid test condition timed out"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn settle(state: &mut Session) -> Rc<PreparedDisplay> {
        until(|| {
            tick(state);
            !state.display().has_pending_mermaid()
        });
        state.display()
    }

    fn rgba(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            width,
            height,
            image::Rgba([255, 0, 0, 128]),
        ))
    }

    // The outer loop's final size check still saw the old, confirmed geometry.
    // Only the actual next frame is allowed to reveal a different geometry.
    fn receive_last_result(state: &mut Session, columns: u16, mode: ImageMode) {
        let viewport = Viewport::new(columns, mode);
        state.sync_mermaid_viewport(viewport);
        let mut received = None;
        until(|| {
            received = state.mermaid_jobs.poll();
            received.is_some()
        });
        state.receive_mermaid(received.unwrap());
    }

    fn mermaid_test_frame(
        state: &mut Session,
        columns: u16,
        mode: ImageMode,
        cells: crate::terminal::CellSizeStatus,
    ) -> (Rc<PreparedDisplay>, Vec<u32>) {
        let mut terminal = Terminal::new(TestBackend::new(columns, 24)).unwrap();
        let mut drawn = None;
        terminal
            .draw(|frame| {
                let area = frame.area();
                let display = state.prepare_markdown_frame(area.as_size(), mode, cells);
                let layout = Layout::with_shared_images(
                    &display.document,
                    area.width,
                    &display.images,
                    mode,
                );
                layout.draw_images(frame, area, 0);
                let ids = layout.transmitted_ids().collect();
                drop(layout);
                drawn = Some((display, ids));
            })
            .unwrap();
        drawn.unwrap()
    }

    #[test]
    fn mermaid_first_frame_accepts_the_last_result_at_the_same_confirmed_size() {
        use crate::terminal::CellSizeStatus::Ready;
        let (_root, path) = fixture("```mermaid\nfirst\n```");
        let renderer = Mermaid::scripted(|_, limits, _| Ok(rgba(limits.max_width, 20)));
        let mut state = session(&path, renderer);
        drop(state.display());
        receive_last_result(&mut state, 16, MODE);

        let (display, drawn) = mermaid_test_frame(&mut state, 16, MODE, Ready);
        assert_eq!(drawn.len(), 1);
        assert_eq!(display.images[0].as_ref().unwrap().width(), 160);
        assert!(!display.document.search_text().contains("first"));
        assert_eq!(
            state
                .app
                .markdown_resources()
                .successful_diagrams
                .as_deref(),
            Some(&[0][..])
        );
        assert!(!display.has_pending_mermaid());
    }

    #[test]
    fn mermaid_first_frame_discarded_handoff_leaves_no_image_or_position_change_and_restarts() {
        use crate::terminal::CellSizeStatus::{Pending, Ready, Unconfirmed};
        let larger_cells = ImageMode::Kitty {
            cell_width: 12,
            cell_height: 18,
        };
        for (columns, mode, cells, new_width) in [
            (20, MODE, Ready, 200),
            (16, larger_cells, Ready, 192),
            (16, MODE, Pending, 160),
            (16, MODE, Unconfirmed, 160),
        ] {
            let (_root, path) = fixture("before\n\n```mermaid\nfirst\n```\n\nlast needle");
            let renderer = Mermaid::scripted(|_, limits, _| {
                Ok(rgba(limits.max_width, limits.max_height / 160))
            });
            let mut state = session(&path, renderer);
            let before = state.display();
            let layout = Layout::with_shared_images(&before.document, 16, &before.images, MODE);
            let text = before.document.search_text();
            state.app.reflow(&layout, 1);
            state.apply(Action::StartSearch(Direction::Forward), &layout, text);
            for ch in "needle".chars() {
                state.apply(Action::Insert(ch), &layout, text);
            }
            state.apply(Action::Submit, &layout, text);
            let search_before = state.app.highlights().1.cloned();
            let text_before = text.to_owned();
            let budget_before = before.budget.remaining_rgba_bytes();
            drop(layout);
            drop(before);
            receive_last_result(&mut state, 16, MODE);

            let (display, drawn) = mermaid_test_frame(&mut state, columns, mode, cells);
            assert!(drawn.is_empty(), "{columns} columns, {mode:?}, {cells:?}");
            assert!(display.images.is_empty());
            assert_eq!(display.document.search_text(), text_before);
            assert_eq!(display.budget.remaining_rgba_bytes(), budget_before);
            assert_eq!(state.app.highlights().1.cloned(), search_before);
            assert!(display.has_pending_mermaid());
            assert_eq!(state.app.markdown_resources().pending_diagrams, [0]);
            assert_eq!(
                state
                    .app
                    .markdown_resources()
                    .successful_diagrams
                    .as_deref(),
                Some(&[][..])
            );
            drop(display);

            receive_last_result(&mut state, columns, mode);
            let (fresh, drawn) = mermaid_test_frame(&mut state, columns, mode, Ready);
            assert_eq!(drawn.len(), 1);
            let image = fresh.images[0].as_ref().unwrap();
            assert_eq!(image.width(), new_width);
            assert_eq!(
                fresh.budget.remaining_rgba_bytes(),
                budget_before - image.as_bytes().len()
            );
            assert!(!fresh.has_pending_mermaid());
            assert!(!fresh.document.search_text().contains("first"));
            assert_eq!(
                state.app.highlights().1.unwrap().anchor,
                fresh.document.search_text().find("needle").unwrap()
            );
        }
    }

    #[test]
    fn kitty_layout_places_real_merman_after_invalid_fence_and_preserves_local_image() {
        let (root, path) = fixture(concat!(
            "![blue](blue.png)\n\n",
            "```mermaid\nprivate invalid diagram\n```\n\n",
            "```mermaid\nflowchart LR\n a[wide label] --> b[another wide label]\n```\n\nlast needle",
        ));
        image::RgbImage::from_pixel(2, 2, image::Rgb([0, 0, 255]))
            .save(root.path().join("blue.png"))
            .unwrap();
        let logs = root.path().join("logs");
        let cache = root.path().join("svg-v1");
        let mut state = session(&path, Mermaid::default().with_cache(cache.clone()));
        let shown = logging::capture_for_test(&logs, || {
            let initial = state.display();
            assert_eq!(initial.document.images.len(), 1);
            assert!(initial.document.search_text().contains("flowchart LR"));
            drop(initial);
            start(&mut state, shot(5));
            settle(&mut state)
        });
        let text = shown.document.search_text();
        assert!(text.contains("private invalid diagram"));
        assert!(!text.contains("flowchart LR"));
        assert_eq!(
            shown
                .document
                .images
                .iter()
                .map(|slot| slot.image)
                .collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(
            *shown.images[0]
                .as_ref()
                .unwrap()
                .as_rgb8()
                .unwrap()
                .get_pixel(0, 0),
            image::Rgb([0, 0, 255])
        );
        let diagram = shown.images[1].as_ref().unwrap().as_rgba8().unwrap();
        assert_eq!(diagram.width(), 50);
        assert!(diagram.height() <= 3200 && diagram.pixels().any(|px| px[3] != 0));
        let saved = fs::read_dir(&cache)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "svg"))
            .collect::<Vec<_>>();
        assert_eq!(saved.len(), 1);
        let natural = fs::read_to_string(&saved[0]).unwrap();
        assert!(natural.contains("<svg") && natural.contains("http://www.w3.org/2000/svg"));

        let layout = Layout::with_shared_images(&shown.document, 5, &shown.images, MODE);
        let rows = u16::try_from(layout.rows().len()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(5, rows)).unwrap();
        assert_eq!(layout.transmitted_ids().count(), 0);
        terminal
            .draw(|frame| layout.draw_images(frame, frame.area(), 0))
            .unwrap();
        assert_eq!(layout.transmitted_ids().count(), 2);

        let raw = fs::read_to_string(logs.join("tvi.log")).unwrap();
        let entries: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["event"], "mermaid.convert_failed");
        assert_eq!(entries[0]["document"], "source.md");
        assert_eq!(entries[0]["line"], 3);
        assert_eq!(entries[0]["fallback"], "code");
        assert!(matches!(
            entries[0]["reason"].as_str(),
            Some("invalid_or_unsupported_diagram" | "no_diagram")
        ));
        assert!(!raw.contains("private invalid diagram") && !raw.contains("another wide label"));
        assert!(!raw.contains(&root.path().display().to_string().replace('\\', "\\\\")));
        show_notice(&mut state.app, &shown);
        assert_eq!(
            state.app.notice(),
            Some("Mermaidの図 1 件をコードで表示します")
        );

        let other = root.path().join("other.md");
        fs::write(&other, "other document").unwrap();
        // A valid cached SVG visibly different from Merman's output proves
        // resize and history restoration do not regenerate layout.
        let marker = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40"><rect width="100" height="40" fill="red"/></svg>"#;
        fs::write(&saved[0], marker).unwrap();
        drop(layout);
        drop(shown);
        start(&mut state, shot(8));
        until(|| {
            tick(&mut state);
            state.display().images[1].as_ref().unwrap().width() == 80
        });
        let resized = state.display();
        assert_eq!(resized.document.images[1].image, 1);
        assert_eq!(
            resized.images[1]
                .as_ref()
                .unwrap()
                .as_rgba8()
                .unwrap()
                .get_pixel(0, 0)
                .0,
            [255, 0, 0, 255]
        );
        assert_eq!(fs::read_to_string(&saved[0]).unwrap(), marker);
        let layout = Layout::with_shared_images(&resized.document, 40, &resized.images, MODE);
        let text = resized.document.search_text();
        state.app.reflow(&layout, 1);
        state.apply(Action::StartSearch(Direction::Forward), &layout, text);
        for ch in "needle".chars() {
            state.apply(Action::Insert(ch), &layout, text);
        }
        state.apply(Action::Submit, &layout, text);
        assert_position(&mut state, &resized);
        drop(layout);
        drop(resized);

        let state = RefCell::new(state);
        state.open_file(BODY_VIEW, &other).unwrap();
        {
            let mut current = state.borrow_mut();
            current.apply(Action::JumpBack, &[], "");
            let code = current.display();
            assert!(code.document.search_text().contains("flowchart LR"));
            assert_eq!(code.images.len(), 1);
            assert_position(&mut current, &code);
            drop(code);
            start(&mut current, shot(6));
            let restored = settle(&mut current);
            let image = restored.images[1].as_ref().unwrap().as_rgba8().unwrap();
            assert_eq!(image.width(), 60);
            assert_eq!(image.get_pixel(0, 0).0, [255, 0, 0, 255]);
            assert_position(&mut current, &restored);
        }

        // Corruption is not regenerated on history return. A new document
        // with the same diagram, at a different path, repairs the shared entry.
        fs::write(&saved[0], "broken SVG").unwrap();
        state.open_file(BODY_VIEW, &other).unwrap();
        {
            let mut current = state.borrow_mut();
            current.apply(Action::JumpBack, &[], "");
            start(&mut current, shot(7));
            let restored = settle(&mut current);
            assert_eq!(restored.images.len(), 1);
            assert!(restored.document.search_text().contains("flowchart LR"));
            assert_eq!(fs::read_to_string(&saved[0]).unwrap(), "broken SVG");
        }
        fs::write(
            &other,
            "~~~mermaid\nflowchart LR\n a[wide label] --> b[another wide label]\n~~~",
        )
        .unwrap();
        state.open_file(BODY_VIEW, &other).unwrap();
        let mut current = state.borrow_mut();
        start(&mut current, shot(4));
        let repaired = settle(&mut current);
        assert_eq!(repaired.images[0].as_ref().unwrap().width(), 40);
        assert_eq!(fs::read_to_string(&saved[0]).unwrap(), natural);
        drop(repaired);
        drop(current);

        // A fresh document also hits the same SVG. Depart after handoff but
        // before the first frame, to exercise the unshown-success history path.
        let shared = root.path().join("shared.md");
        fs::copy(&other, &shared).unwrap();
        fs::write(&saved[0], marker).unwrap();
        state.open_file(BODY_VIEW, &shared).unwrap();
        {
            let mut current = state.borrow_mut();
            drop(current.display());
            receive_last_result(&mut current, 5, MODE);
            assert!(current.display().images.is_empty());
        }
        state.open_file(BODY_VIEW, &path).unwrap();
        let mut current = state.borrow_mut();
        current.apply(Action::JumpBack, &[], "");
        assert_eq!(current.app.markdown_resources().unshown_diagrams, [0]);
        start(&mut current, shot(9));
        let restored = settle(&mut current);
        let image = restored.images[0].as_ref().unwrap().as_rgba8().unwrap();
        assert_eq!(image.width(), 90);
        assert_eq!(image.get_pixel(0, 0).0, [255, 0, 0, 255]);
    }

    #[test]
    fn text_mode_skips_images_and_never_invokes_mermaid() {
        let (root, path) = fixture("![blue](blue.png)\n\n```mermaid\nflowchart LR\n a --> b\n```");
        image::RgbImage::new(1, 1)
            .save(root.path().join("blue.png"))
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let renderer = Mermaid::scripted({
            let calls = Arc::clone(&calls);
            move |_, _, _| {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(rgba(1, 1))
            }
        });
        let mut state = Session::with_images(
            read_document(&path).unwrap(),
            ImageMode::Text,
            Some(renderer),
        );
        start(&mut state, Viewport::new(40, ImageMode::Text));
        let shown = state.display();
        assert!(!shown.has_pending_mermaid() && shown.images.is_empty());
        assert!(shown.document.search_text().contains("[img] blue"));
        assert!(shown.document.search_text().contains("flowchart LR"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(state.mermaid_target.is_none());
    }

    #[test]
    fn worker_receives_shared_bounds_and_charges_only_successful_rgba_after_local_images() {
        let (root, path) = fixture(concat!(
            "```mermaid\none\n```\n\n```mermaid\nerror\n```\n\n```mermaid\nthree\n```",
            "\n\n![local](local.png)",
        ));
        image::RgbImage::new(2, 2)
            .save(root.path().join("local.png"))
            .unwrap();
        let (send, observed) = mpsc::channel();
        let renderer = Mermaid::scripted(move |src, limits, _| {
            send.send((src.trim().to_owned(), limits)).unwrap();
            if src.trim() == "error" {
                Err(Failure::InvalidDiagram)
            } else {
                Ok(rgba(10, 20))
            }
        });
        let mut state = session(&path, renderer);
        start(
            &mut state,
            Viewport::new(
                200,
                ImageMode::Kitty {
                    cell_width: 30,
                    cell_height: 24,
                },
            ),
        );
        let shown = settle(&mut state);
        let first = 64 * 1024 * 1024 - 12; // 2 by 2, RGB8 local image.
        for (name, remaining) in [
            ("one", first),
            ("error", first - 800),
            ("three", first - 800),
        ] {
            let (src, lim) = observed.recv_timeout(GATE_WAIT).unwrap();
            assert_eq!(src, name);
            assert_eq!((lim.max_width, lim.max_height), (4096, 3200));
            assert_eq!(lim.max_pixels, 4 * 1024 * 1024);
            assert_eq!(lim.remaining_rgba_bytes, remaining);
        }
        assert_eq!(shown.budget.remaining_rgba_bytes(), first - 1600);
        assert_eq!(
            shown
                .document
                .images
                .iter()
                .map(|slot| slot.image)
                .collect::<Vec<_>>(),
            [1, 2, 0]
        );
    }

    #[test]
    fn navigation_and_search_are_corrected_when_replacing_code_and_restoring_it_from_history() {
        let (root, path) = fixture("first\n\n```mermaid\ngate\n```\n\nlast needle");
        let other = root.path().join("other.md");
        fs::write(&other, "other document").unwrap();
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let gate = Mutex::new(release_rx);
        let renderer = Mermaid::scripted(move |_, _, _| {
            entered_tx.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(GATE_WAIT).unwrap();
            Ok(rgba(20, 60))
        });
        let mut state = session(&path, renderer);
        start(&mut state, shot(40));
        entered.recv_timeout(GATE_WAIT).unwrap();
        let initial = state.display();
        let text = initial.document.search_text();
        assert!(text.contains("gate"));
        let layout = Layout::with_shared_images(&initial.document, 40, &initial.images, MODE);
        state.app.reflow(&layout, 1);
        state.apply(Action::Move(Motion::LineDown), &layout, text);
        state.apply(Action::StartSearch(Direction::Forward), &layout, text);
        for ch in "needle".chars() {
            state.apply(Action::Insert(ch), &layout, text);
        }
        state.apply(Action::Submit, &layout, text);
        assert_position(&mut state, &initial);
        drop(layout);
        drop(initial);
        release.send(()).unwrap();

        let rendered = settle(&mut state);
        assert!(!rendered.document.search_text().contains("gate"));
        assert_eq!(rendered.document.images.len(), 1);
        assert_position(&mut state, &rendered);

        let state = RefCell::new(state);
        state.open_file(BODY_VIEW, &other).unwrap();
        let mut current = state.borrow_mut();
        current.apply(Action::JumpBack, &[], "");
        let before_restore = current.display();
        assert!(before_restore.document.search_text().contains("gate"));
        assert!(before_restore.document.images.is_empty());
        assert_position(&mut current, &before_restore);
        drop(before_restore);
        start(&mut current, shot(40));
        let restored = settle(&mut current);
        assert!(restored.document.search_text().contains("gate"));
        assert!(restored.document.images.is_empty());
        assert_position(&mut current, &restored);
    }

    fn assert_position(state: &mut Session, display: &PreparedDisplay) {
        let text = display.document.search_text();
        let layout = Layout::with_shared_images(&display.document, 40, &display.images, MODE);
        state.app.reflow(&layout, 1);
        assert_eq!(
            layout.anchor_at(state.app.top_row()).unwrap().byte,
            text.find("last needle").unwrap()
        );
        assert_eq!(state.app.search_query(), "needle");
        assert_eq!(state.app.search_selection(), Some((1, 1)));
        assert_eq!(
            state.app.highlights().1.unwrap().anchor,
            text.find("needle").unwrap()
        );
    }

    #[test]
    fn history_allows_first_mermaid_conversion_after_source_only_visit() {
        use crate::terminal::CellSizeStatus::Ready;

        let (entered, calls) = mpsc::channel();
        let renderer = Mermaid::scripted(move |source, _, _| {
            entered.send(source.trim().to_owned()).unwrap();
            Ok(rgba(1, 1))
        });
        let mut state = Session::with_images(
            document_from_markdown(Path::new("first.md"), "first".into()),
            MODE,
            Some(renderer),
        );
        let open = |state: &mut Session, path: &str, text: &str| {
            let id = state.app.document_id();
            state
                .app
                .open_document(document_from_markdown(Path::new(path), text.into()));
            state.archive_markdown(id);
        };
        let source = "```mermaid\nfirst diagram\n```";
        state.toggle_markdown_view().unwrap();
        open(&mut state, "diagram.md", source);
        let raw = state.markdown_layout(None, 40, MODE).unwrap();
        assert_eq!(raw.body_search_text(), source);
        assert!(state.prepared.is_none());
        assert_eq!(calls.try_recv(), Err(mpsc::TryRecvError::Empty));

        open(&mut state, "last.md", "last");
        state.apply(Action::JumpBack, &[], "");
        let raw = state.markdown_layout(None, 40, MODE).unwrap();
        assert_eq!(raw.body_search_text(), source);
        assert!(state.prepared.is_none());
        assert_eq!(calls.try_recv(), Err(mpsc::TryRecvError::Empty));

        state.toggle_markdown_view().unwrap();
        let (display, _) = mermaid_test_frame(&mut state, 40, MODE, Ready);
        assert!(
            display.has_pending_mermaid(),
            "first conversion was not scheduled"
        );
        drop(display);
        start(&mut state, shot(40));
        assert_eq!(calls.recv_timeout(GATE_WAIT).unwrap(), "first diagram");
        assert_eq!(settle(&mut state).document.images.len(), 1);
    }

    #[test]
    fn history_does_not_retry_buffered_success_or_failure() {
        let (root, path) = fixture("```mermaid\nsuccess\n```\n\n```mermaid\ninvalid\n```");
        let other = root.path().join("other.md");
        fs::write(&other, "other document").unwrap();
        let renderer = Mermaid::scripted(|source, _, _| {
            if source.trim() == "success" {
                Ok(rgba(1, 1))
            } else {
                Err(Failure::InvalidDiagram)
            }
        });
        let session = RefCell::new(session(&path, renderer));
        {
            let mut current = session.borrow_mut();
            start(&mut current, shot(40));
            until(|| current.mermaid_jobs.finished_with_receiver());
            assert_eq!(current.app.markdown_resources().pending_diagrams, [0, 1]);
            assert!(current.display().document.images.is_empty());
        }
        session.open_file(BODY_VIEW, &other).unwrap();
        let mut current = session.borrow_mut();
        current.apply(Action::JumpBack, &[], "");
        assert_eq!(current.app.markdown_resources().unshown_diagrams, [0]);
        assert!(current.app.markdown_resources().pending_diagrams.is_empty());
        let before_restore = current.display();
        assert!(before_restore.has_pending_mermaid());
        drop(before_restore);
        start(&mut current, shot(40));
        let restored = settle(&mut current);
        assert!(restored.document.images.is_empty() && !restored.has_pending_mermaid());
        assert!(restored.document.search_text().contains("success"));
        assert!(restored.document.search_text().contains("invalid"));
    }

    #[test]
    fn history_restarts_only_the_interrupted_conversion_without_waiting_for_it() {
        let (root, path) = fixture(concat!(
            "```mermaid\nfirst\n```\n\n```mermaid\ninvalid\n```",
            "\n\n```mermaid\ninterrupted\n```",
        ));
        let other = root.path().join("other.md");
        fs::write(&other, "other document").unwrap();
        let (entered, calls) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (exited, exit_rx) = mpsc::channel();
        let gate = Mutex::new(Some(release_rx));
        let renderer = Mermaid::scripted(move |source, _, control| {
            let source = source.trim();
            entered.send(source.to_owned()).unwrap();
            match source {
                "invalid" => Err(Failure::InvalidDiagram),
                "interrupted" => {
                    if let Some(rx) = gate.lock().unwrap().take() {
                        rx.recv_timeout(GATE_WAIT).unwrap();
                        exited.send(control.is_cancelled()).unwrap();
                    }
                    Ok(rgba(1, 1))
                }
                _ => Ok(rgba(1, 1)),
            }
        });
        let session = RefCell::new(session(&path, renderer));
        {
            let mut current = session.borrow_mut();
            start(&mut current, shot(40));
            for source in ["first", "invalid", "interrupted"] {
                assert_eq!(calls.recv_timeout(GATE_WAIT).unwrap(), source);
            }
            tick(&mut current);
            assert_eq!(current.display().document.images.len(), 1);
            assert_eq!(current.app.markdown_resources().pending_diagrams, [2]);
        }

        session.open_file(BODY_VIEW, &other).unwrap();
        let mut current = session.borrow_mut();
        assert_eq!(current.display().document.search_text(), "other document");
        current.apply(Action::JumpBack, &[], "");
        assert_eq!(
            current
                .app
                .markdown_resources()
                .successful_diagrams
                .as_deref(),
            Some(&[0][..])
        );
        assert_eq!(current.app.markdown_resources().pending_diagrams, [2]);
        start(&mut current, shot(40));
        assert!(
            calls.try_recv().is_err(),
            "replacement started before old worker finished"
        );
        release.send(()).unwrap();
        assert!(exit_rx.recv_timeout(GATE_WAIT).unwrap());
        let restored = settle(&mut current);
        assert_eq!(calls.recv_timeout(GATE_WAIT).unwrap(), "interrupted");
        assert!(calls.try_recv().is_err());
        let text = restored.document.search_text();
        assert!(
            text.contains("first") && text.contains("invalid") && !text.contains("interrupted")
        );
        assert_eq!(restored.document.images.len(), 1);
    }

    #[test]
    fn resize_waits_for_confirmed_viewport_and_restarts_unshown_work_at_new_size() {
        let (_root, path) = fixture("```mermaid\nfirst\n```");
        let (entered, observed) = mpsc::channel();
        let (unblock, gate) = mpsc::channel();
        let (exited, exit_rx) = mpsc::channel();
        let gate = Mutex::new(Some(gate));
        let renderer = Mermaid::scripted(move |_, lim, control| {
            entered.send((lim.max_width, lim.max_height)).unwrap();
            if let Some(gate) = gate.lock().unwrap().take() {
                gate.recv_timeout(GATE_WAIT).unwrap();
                exited.send(control.is_cancelled()).unwrap();
            }
            Ok(rgba(lim.max_width, 1))
        });
        let mut state = session(&path, renderer);
        start(&mut state, shot(0));
        assert!(state.display().has_pending_mermaid());
        assert!(observed.try_recv().is_err());
        start(&mut state, shot(40));
        assert_eq!(observed.recv_timeout(GATE_WAIT).unwrap(), (400, 3200));

        // After size detection, old cell sizes aren't valid for a new job.
        state.sync_mermaid_viewport(None);
        tick(&mut state);
        assert!(state.display().document.images.is_empty());
        state.sync_mermaid_viewport(shot(12));
        tick(&mut state);
        let new_view = Viewport::new(
            10,
            ImageMode::Kitty {
                cell_width: 8,
                cell_height: 12,
            },
        );
        state.sync_mermaid_viewport(new_view);
        tick(&mut state);
        assert!(observed.try_recv().is_err());
        unblock.send(()).unwrap();
        assert!(exit_rx.recv_timeout(GATE_WAIT).unwrap());
        let shown = settle(&mut state);
        assert_eq!(observed.recv_timeout(GATE_WAIT).unwrap(), (80, 1920));
        assert_eq!(shown.images[0].as_ref().unwrap().width(), 80);

        // An already published image keeps its slot and pixels until its replacement.
        state.sync_mermaid_viewport(shot(3));
        assert!(Rc::ptr_eq(&shown, &state.display()));
        assert!(observed.try_recv().is_err());
    }

    #[test]
    fn mermaid_replacement_waits_for_the_matching_frame_then_swaps_one_slot() {
        use crate::terminal::CellSizeStatus::{Pending, Ready};
        let (_root, path) = fixture("~~~mermaid\nfirst\n~~~");
        let now = Arc::new(AtomicU64::new(0));
        let (observed, calls) = mpsc::channel();
        let renderer = with_test_clock(
            Mermaid::scripted(move |_, lim, _| {
                observed
                    .send((lim.max_width, lim.remaining_rgba_bytes))
                    .unwrap();
                if lim.max_width == 320 {
                    Err(Failure::RasterBudget)
                } else {
                    Ok(rgba(lim.max_width, 1))
                }
            }),
            Arc::clone(&now),
        );
        let mut state = session(&path, renderer);
        let full_budget = Budget::default().remaining_rgba_bytes();
        start(&mut state, shot(16));
        drop(settle(&mut state));
        assert_eq!(calls.recv_timeout(GATE_WAIT).unwrap(), (160, full_budget));
        let (_, old_ids) = mermaid_test_frame(&mut state, 16, MODE, Ready);
        assert_eq!(old_ids.len(), 1);
        now.store(31, Ordering::Relaxed);

        for (columns, cells) in [(20, Pending), (24, Ready)] {
            receive_last_result(&mut state, 20, MODE);
            assert_eq!(
                calls.recv_timeout(GATE_WAIT).unwrap(),
                (200, full_budget - 640)
            );
            let (provisional, ids) = mermaid_test_frame(&mut state, columns, MODE, cells);
            assert_eq!(ids.len(), 1);
            assert_eq!(provisional.images[0].as_ref().unwrap().width(), 160);
            assert_eq!(provisional.budget.remaining_rgba_bytes(), full_budget - 640);
        }

        receive_last_result(&mut state, 24, MODE);
        assert_eq!(
            calls.recv_timeout(GATE_WAIT).unwrap(),
            (240, full_budget - 640)
        );
        let (fresh, ids) = mermaid_test_frame(&mut state, 24, MODE, Ready);
        assert_eq!(ids.len(), 1);
        assert_ne!(ids, old_ids);
        assert_eq!(fresh.document.images[0].image, 0);
        assert_eq!(fresh.images.len(), 1);
        assert_eq!(fresh.images[0].as_ref().unwrap().width(), 240);
        assert_eq!(fresh.budget.remaining_rgba_bytes(), full_budget - 960);
        drop(fresh);

        receive_last_result(&mut state, 32, MODE);
        assert_eq!(
            calls.recv_timeout(GATE_WAIT).unwrap(),
            (320, full_budget - 960)
        );
        let (kept, _) = mermaid_test_frame(&mut state, 32, MODE, Ready);
        assert_eq!(kept.images[0].as_ref().unwrap().width(), 240);
        assert_eq!(kept.budget.remaining_rgba_bytes(), full_budget - 960);
        assert!(!kept.document.search_text().contains("first"));
    }

    #[test]
    fn resize_processes_the_unshown_tail_before_replacing_an_existing_diagram() {
        for expired in [false, true] {
            let (_root, path) = fixture("~~~mermaid\nfirst\n~~~\n\n~~~mermaid\ntail\n~~~");
            let now = Arc::new(AtomicU64::new(0));
            let (entered, calls) = mpsc::channel();
            let (release, recv) = mpsc::channel();
            let gate = Mutex::new(Some(recv));
            let renderer = with_test_clock(
                Mermaid::scripted(move |source, lim, control| {
                    entered
                        .send((source.trim().to_owned(), lim.max_width))
                        .unwrap();
                    if source.trim() == "tail"
                        && let Some(recv) = gate.lock().unwrap().take()
                    {
                        recv.recv_timeout(GATE_WAIT).unwrap();
                        assert!(control.is_cancelled());
                    }
                    Ok(rgba(lim.max_width, 1))
                }),
                Arc::clone(&now),
            );
            let mut state = session(&path, renderer);
            start(&mut state, shot(16));
            for name in ["first", "tail"] {
                assert_eq!(calls.recv_timeout(GATE_WAIT).unwrap(), (name.into(), 160));
            }
            tick(&mut state);
            let before = state.display();
            assert_eq!(before.images[0].as_ref().unwrap().width(), 160);
            assert!(before.document.search_text().contains("tail"));
            drop(before);

            state.sync_mermaid_viewport(shot(10));
            now.store(if expired { 31 } else { 1 }, Ordering::Relaxed);
            release.send(()).unwrap();
            until(|| {
                tick(&mut state);
                let display = state.display();
                !display.has_pending_mermaid() && display.images[0].as_ref().unwrap().width() == 100
            });
            let after = state.display();
            if !expired {
                assert_eq!(calls.recv_timeout(GATE_WAIT).unwrap(), ("tail".into(), 100));
                assert_eq!(after.images[1].as_ref().unwrap().width(), 100);
            }
            assert_eq!(
                calls.recv_timeout(GATE_WAIT).unwrap(),
                ("first".into(), 100)
            );
            assert!(calls.try_recv().is_err());
            assert_eq!(after.document.search_text().contains("tail"), expired);
            assert_eq!(after.images.len(), if expired { 1 } else { 2 });
        }
    }

    #[test]
    fn stale_images_and_completion_are_rejected_after_resize_or_reload() {
        for reload in [false, true] {
            let (_root, path) = fixture("```mermaid\nold\n```");
            let renderer = Mermaid::scripted(|_, lim, _| Ok(rgba(lim.max_width, 1)));
            let mut state = session(&path, renderer);
            start(&mut state, shot(40));
            until(|| state.mermaid_jobs.finished_with_receiver());
            let old_updates = state.mermaid_jobs.poll().unwrap();
            assert_eq!(old_updates.events.len(), 2, "one image and one completion");
            if reload {
                // The watcher closes the old handoff before replacing the same file.
                state.clear_markdown();
                state
                    .app
                    .replace_document(document_from_markdown(&path, "```mermaid\nnew\n```".into()));
                drop(state.display());
            } else {
                state.sync_mermaid_viewport(None);
            }
            state.sync_mermaid_viewport(shot(10));
            state.receive_mermaid(old_updates);
            assert_eq!(state.app.markdown_resources().pending_diagrams, [0]);
            assert!(state.display().document.images.is_empty());
            let shown = settle(&mut state);
            assert_eq!(shown.images[0].as_ref().unwrap().width(), 100);
        }
    }

    #[test]
    fn a_resize_does_not_reset_an_already_started_document_deadline() {
        let (root, path) = fixture("```mermaid\nfirst\n```\n\n```mermaid\ntail\n```");
        let now = Arc::new(AtomicU64::new(0));
        let (entered, observed) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(Some(gate));
        let renderer = with_test_clock(
            Mermaid::scripted(move |source, _, _| {
                entered.send(source.trim().to_owned()).unwrap();
                if let Some(gate) = gate.lock().unwrap().take() {
                    gate.recv_timeout(GATE_WAIT).unwrap();
                }
                Ok(rgba(1, 1))
            }),
            Arc::clone(&now),
        );
        let mut state = session(&path, renderer);
        start(&mut state, shot(40));
        assert_eq!(observed.recv_timeout(GATE_WAIT).unwrap(), "first");
        state.sync_mermaid_viewport(shot(10));
        now.store(31, Ordering::Relaxed);
        release.send(()).unwrap();
        let logs = root.path().join("logs");
        let shown = logging::capture_for_test(&logs, || settle(&mut state));
        assert!(shown.document.images.is_empty());
        assert_eq!(shown.mermaid_failures.get(), 2);
        assert!(observed.try_recv().is_err());
        let raw = fs::read_to_string(logs.join("tvi.log")).unwrap();
        let records: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["event"], "mermaid.timeout");
        assert_eq!(records[0]["scope"], "document");
        assert_eq!(records[0]["remaining"], 2);
    }

    #[test]
    fn deadline_rejects_late_rgba_and_only_diagram_timeout_allows_the_next_conversion() {
        let (root, path) = fixture(concat!(
            "```mermaid\nslow\n```\n\n```mermaid\nok\n```",
            "\n\n```mermaid\nlate\n```\n\n```mermaid\ntail\n```",
        ));
        let now = Arc::new(AtomicU64::new(0));
        let (entered, calls) = mpsc::channel();
        let render_time = Arc::clone(&now);
        let renderer = with_test_clock(
            Mermaid::scripted(move |source, _, _| {
                let name = source.trim();
                entered.send(name.to_owned()).unwrap();
                match name {
                    "slow" => {
                        render_time.fetch_add(11, Ordering::Relaxed);
                    }
                    "late" => {
                        render_time.fetch_add(20, Ordering::Relaxed);
                    }
                    _ => {}
                }
                Ok(rgba(1, 1))
            }),
            Arc::clone(&now),
        );
        let mut state = session(&path, renderer);
        drop(state.display());
        state.sync_mermaid_viewport(shot(40));
        now.store(100, Ordering::Relaxed); // Time spent preparing/queued does not count.
        let log_dir = root.path().join("logs");
        let shown = logging::capture_for_test(&log_dir, || settle(&mut state));
        let text = shown.document.search_text();
        assert!(text.contains("slow") && text.contains("late") && text.contains("tail"));
        assert!(!text.contains("\nok\n"));
        assert_eq!(shown.document.images.len(), 1);
        assert_eq!(shown.mermaid_failures.get(), 3);
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), ["slow", "ok", "late"]);
        let raw = fs::read_to_string(log_dir.join("tvi.log")).unwrap();
        let logs: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0]["event"], "mermaid.timeout");
        assert_eq!(logs[0]["scope"], "diagram");
        assert_eq!(logs[0]["line"], 1);
        assert_eq!(logs[0]["limit_ms"], 10);
        assert_eq!(logs[1]["event"], "mermaid.timeout");
        assert_eq!(logs[1]["scope"], "document");
        assert_eq!(logs[1]["remaining"], 2);
        assert_eq!(logs[1]["limit_ms"], 30);
    }

    #[test]
    fn buffered_document_timeout_does_not_restart_history_tail() {
        let (root, path) = fixture("```mermaid\nlate\n```\n\n```mermaid\ntail\n```");
        let other = root.path().join("other.md");
        fs::write(&other, "other document").unwrap();
        let now = Arc::new(AtomicU64::new(0));
        let render_time = Arc::clone(&now);
        let renderer = with_test_clock(
            Mermaid::scripted(move |source, _, _| {
                assert_eq!(source.trim(), "late");
                render_time.store(31, Ordering::Relaxed);
                Ok(rgba(1, 1))
            }),
            now,
        );
        let session = RefCell::new(session(&path, renderer));
        {
            let mut current = session.borrow_mut();
            start(&mut current, shot(40));
            until(|| current.mermaid_jobs.finished_with_receiver());
            assert!(current.display().document.images.is_empty());
        }
        session.open_file(BODY_VIEW, &other).unwrap();
        let mut current = session.borrow_mut();
        current.apply(Action::JumpBack, &[], "");
        assert!(current.app.markdown_resources().pending_diagrams.is_empty());
        let restored = current.display();
        assert!(restored.document.images.is_empty() && !restored.has_pending_mermaid());
        assert!(restored.document.search_text().contains("tail"));
    }

    fn with_test_clock(renderer: Mermaid, millis: Arc<AtomicU64>) -> Mermaid {
        let origin = Instant::now();
        renderer.with_clock(
            Limits {
                per_diagram: Duration::from_millis(10),
                per_document: Duration::from_millis(30),
            },
            move || origin + Duration::from_millis(millis.load(Ordering::Relaxed)),
        )
    }
}
