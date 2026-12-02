use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use image::DynamicImage;
use serde_json::json;

use crate::{
    app::{App, Document},
    images::{self, Budget},
    logging::{self, Level},
    markdown::{
        MarkdownResources, ReadyDiagram, RenderedMarkdown, SourceSpan, mermaid::extract,
        tui_markdown::TuiMarkdown,
    },
    mermaid::{Conversion, Failure, Mermaid, TextDiagram, TimeoutScope},
    terminal::ImageMode,
    ui::layout::diagram_width_matches,
};

mod worker;
use worker::{Event, Request};
pub(super) use worker::{Jobs, Updates};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Target {
    document: u64,
    epoch: u64,
}

impl Target {
    pub(super) fn new(app: &App) -> Self {
        Self {
            document: app.document_id(),
            epoch: app.display_epoch(),
        }
    }
}

pub(super) struct PreparedDisplay {
    pub document: RenderedMarkdown,
    pub images: Vec<Option<DynamicImage>>,
    pub(super) deferred: bool,
    spans: BTreeMap<usize, SourceSpan>,
    batch: Option<Batch>,
    mermaid_failures: Cell<usize>,
}

struct Batch {
    started: Arc<OnceLock<Instant>>,
    name: String,
    converted: usize,
    failures: usize,
}

impl Batch {
    fn log(&self) {
        logging::emit(
            Level::Debug,
            "mermaid.summary",
            json!({
                "document": self.name,
                "converted": self.converted,
                "fallbacks": self.failures,
                "elapsed_ms": self.started.get().map_or(0, |start| start.elapsed().as_millis()),
            }),
        );
    }

    fn record_failure(
        &mut self,
        line: usize,
        failure: Failure,
        elapsed: Duration,
        timeout_limit: Option<Duration>,
        remaining: usize,
    ) {
        self.failures += 1;
        match failure {
            Failure::Timeout(scope) => {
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
            failure => {
                if let Some(reason) = failure.diagnostic() {
                    logging::emit(
                        Level::Warn,
                        "mermaid.convert_failed",
                        json!({
                            "document": self.name, "line": line, "stage": "convert", "reason": reason,
                            "elapsed_ms": elapsed.as_millis(), "fallback": "code",
                        }),
                    );
                }
            }
        }
    }
}

// Recreate the projection associated with saved positions before applying new
// frame columns. Ready rows are held in document history, never on disk.
pub(super) fn prepare(
    app: &mut App,
    mode: ImageMode,
    renderer: Option<&Mermaid>,
    jobs: &mut Jobs,
) -> PreparedDisplay {
    let target = Target::new(app);
    let Some((path, markdown, resources)) = Document::markdown_display_input(app) else {
        unreachable!("only Markdown documents use Markdown preparation");
    };
    let images = if mode == ImageMode::Text {
        Vec::new()
    } else {
        images::load(path, &resources.images, &mut Budget::default())
    };
    let mut batch = None;
    let mut spans = BTreeMap::new();
    if let Some(renderer) = renderer {
        let diagrams = extract(markdown);
        spans.extend(
            diagrams
                .iter()
                .map(|diagram| (diagram.ordinal, diagram.span)),
        );
        let pending = resources
            .pending_diagrams
            .get_or_insert_with(|| spans.keys().copied().collect());
        let diagrams: Vec<_> = diagrams
            .into_iter()
            .filter(|diagram| pending.contains(&diagram.ordinal))
            .collect();
        if !diagrams.is_empty() {
            let started = Arc::new(OnceLock::new());
            jobs.queue(Request {
                target,
                renderer: renderer.clone(),
                diagrams,
                started: Arc::clone(&started),
            });
            batch = Some(Batch {
                started,
                name: logging::basename(path),
                converted: 0,
                failures: 0,
            });
        }
    }
    let document = render(markdown, resources, &resources.shown_diagrams);
    PreparedDisplay {
        document,
        images,
        deferred: false,
        spans,
        batch,
        mermaid_failures: Cell::new(0),
    }
}

fn render(
    markdown: &str,
    resources: &MarkdownResources,
    shown: &BTreeSet<usize>,
) -> RenderedMarkdown {
    let rows = shown
        .iter()
        .filter_map(|id| Some((*id, resources.ready_diagrams.get(id)?.rows.as_slice())))
        .collect();
    TuiMarkdown.render_with_text_diagrams(markdown, 0, resources, &rows)
}

fn store_ready(resources: &mut MarkdownResources, ordinal: usize, diagram: TextDiagram) {
    // Width fit is ordinary presentation, not a conversion error. Reject
    // incompatible geometry even at large widths: padding cannot restore a
    // label that moves a single border relative to the rest of the diagram.
    if diagram_width_matches(&diagram.rows, diagram.width) {
        resources.ready_diagrams.insert(
            ordinal,
            ReadyDiagram {
                rows: diagram.rows,
                width: diagram.width,
            },
        );
    }
}

pub(super) fn archive_completed(
    resources: &mut MarkdownResources,
    completed: impl IntoIterator<Item = Updates>,
) {
    for event in completed.into_iter().flat_map(|updates| updates.events) {
        match event {
            Event::Diagram {
                ordinal,
                conversion,
                ..
            } => {
                let Some(pending) = resources.pending_diagrams.as_mut() else {
                    continue;
                };
                if !pending.remove(&ordinal) {
                    continue;
                }
                match conversion.result {
                    Ok(diagram) => store_ready(resources, ordinal, diagram),
                    Err(Failure::Timeout(TimeoutScope::Document)) => pending.clear(),
                    Err(_) => {}
                }
            }
            Event::Stopped(_) => {
                resources.pending_diagrams.get_or_insert_default().clear();
            }
        }
    }
}

pub(super) fn publish(app: &mut App, display: &mut PreparedDisplay, updates: Updates) {
    if updates.target != Target::new(app) {
        return;
    }
    let Some((_, _, resources)) = Document::markdown_display_input(app) else {
        return;
    };
    let Some(batch) = &mut display.batch else {
        return;
    };
    for event in updates.events {
        let pending = resources.pending_diagrams.get_or_insert_default();
        match event {
            Event::Diagram {
                ordinal,
                line,
                conversion: Conversion { result, elapsed },
                timeout_limit,
            } => {
                if !pending.remove(&ordinal) {
                    continue;
                }
                match result {
                    Ok(diagram) => {
                        batch.converted += 1;
                        store_ready(resources, ordinal, diagram);
                    }
                    Err(failure) => {
                        batch.record_failure(line, failure, elapsed, timeout_limit, pending.len());
                        if failure == Failure::Timeout(TimeoutScope::Document) {
                            batch.failures += pending.len();
                            pending.clear();
                        }
                    }
                }
            }
            Event::Stopped(error) if !pending.is_empty() => {
                logging::emit(
                    Level::Warn,
                    "mermaid.worker_failed",
                    json!({
                        "document": batch.name, "reason": error.map_or("stopped", io_reason), "fallback": "code",
                    }),
                );
                batch.failures += pending.len();
                pending.clear();
            }
            Event::Stopped(_) => {}
        }
    }
    if resources
        .pending_diagrams
        .as_ref()
        .is_none_or(BTreeSet::is_empty)
        && let Some(batch) = display.batch.take()
    {
        batch.log();
        display
            .mermaid_failures
            .set(display.mermaid_failures.get() + batch.failures);
    }
}

pub(super) fn project(app: &mut App, display: &mut PreparedDisplay, columns: u16) {
    let selection = app.visual_source();
    let Some((_, markdown, resources)) = Document::markdown_display_input(app) else {
        return;
    };
    display.deferred = false;
    let shown = resources
        .ready_diagrams
        .iter()
        .filter_map(|(&id, diagram)| {
            let span = display.spans.get(&id)?;
            if diagram.width > usize::from(columns) {
                return None;
            }
            let blocked = !resources.shown_diagrams.contains(&id)
                && selection.is_some_and(|selection| selection.intersects(*span));
            display.deferred |= blocked;
            (!blocked).then_some(id)
        })
        .collect();
    if shown == resources.shown_diagrams {
        return;
    }

    let next = render(markdown, resources, &shown);
    // Match by ordinal so collapse and expansion can occur in the same frame.
    let edits: Vec<_> = display
        .document
        .diagram_ranges
        .iter()
        .filter_map(|(id, old)| {
            let new = next.diagram_ranges.get(id)?;
            (old.is_empty() != new.is_empty()).then(|| (old.clone(), new.clone()))
        })
        .collect();
    resources.shown_diagrams = shown;
    display.document = next;
    Document::remap_diagram_positions(app, display.document.search_text(), &edits);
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
    use std::{
        path::Path,
        sync::{
            atomic::{AtomicU64, AtomicUsize, Ordering},
            mpsc,
        },
        thread,
    };

    use super::super::{Session, document_from_markdown, read_document};
    use super::*;
    use crate::{
        app::{Action, Direction},
        colorscheme::Colorscheme,
        mermaid::{Limits, TextFailure},
        ui::{self, layout::Layout},
    };
    use ratatui::{Terminal, backend::TestBackend};

    const CODE: &str = "```mermaid\nflowchart TD\nA[開始] --> B[完了]\n```\n";
    const KITTY: ImageMode = ImageMode::Kitty {
        cell_width: 10,
        cell_height: 20,
    };

    fn fixture(renderer: Mermaid, mode: ImageMode, source: &str) -> Session {
        Session::with_images(
            document_from_markdown(Path::new("example.md"), source.into()),
            mode,
            Some(renderer),
        )
    }

    fn text_diagram(rows: &[&str], width: usize) -> TextDiagram {
        TextDiagram {
            rows: rows.iter().map(|row| (*row).to_owned()).collect(),
            width,
        }
    }

    fn diagram() -> TextDiagram {
        text_diagram(&["┌────┐", "│日本│", "└────┘"], 6)
    }

    fn gate() -> (mpsc::SyncSender<()>, impl Fn() + Send + Sync + 'static) {
        let (send, receive) = mpsc::sync_channel(1);
        let receive = std::sync::Mutex::new(receive);
        (send, move || {
            // Release on sender drop too, so a failed assertion cannot hang teardown.
            let _ready = receive.lock().unwrap().recv_timeout(Duration::from_secs(8));
        })
    }

    fn until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !predicate() {
            assert!(
                Instant::now() < deadline,
                "worker did not reach the expected state"
            );
            thread::yield_now();
        }
    }

    fn poll(state: &mut Session, columns: u16) {
        if let Some(updates) = state.mermaid_jobs.poll() {
            state.receive_mermaid(updates);
            drop(state.prepare_markdown_frame(columns));
        }
    }

    fn settle(state: &mut Session, columns: u16) {
        drop(state.prepare_markdown_frame(columns));
        until(|| {
            poll(state, columns);
            state.display().batch.is_none()
        });
    }

    fn buffer(state: &mut Session, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let display = state.prepare_markdown_frame(width);
        let mode = state.image_mode;
        let layout = Layout::with_images(&display.document, width, &display.images, mode);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                state.app.reflow(&layout, usize::from(height - 1));
                ui::draw(
                    frame,
                    &state.app,
                    &layout,
                    false,
                    None,
                    &Colorscheme::default(),
                );
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn width_not_image_mode_or_height_projects_the_same_diagram() {
        for mode in [ImageMode::Text, KITTY] {
            let calls = Arc::new(AtomicUsize::new(0));
            let worker_calls = Arc::clone(&calls);
            let renderer = Mermaid::scripted(move |_, _| {
                worker_calls.fetch_add(1, Ordering::Relaxed);
                Ok(diagram())
            });
            let mut state = fixture(renderer, mode, CODE);
            settle(&mut state, 6);
            let full = buffer(&mut state, 6, 4);
            assert_eq!(full[(5, 0)].symbol(), "┐");
            assert_eq!(full[(1, 1)].symbol(), "日");
            assert_eq!(full[(3, 1)].symbol(), "本");
            assert!(state.display().images.is_empty());
            assert!(state.display().document.images.is_empty());
            let shorter = buffer(&mut state, 6, 2);
            assert_eq!(shorter[(5, 0)].symbol(), "┐");

            let narrow = buffer(&mut state, 5, 4);
            assert_eq!(narrow[(0, 0)].symbol(), "`");
            assert!(state.display().document.search_text().contains("A[開始]"));
            let wide_again = buffer(&mut state, 6, 4);
            assert_eq!(wide_again[(5, 0)].symbol(), "┐");
            assert_eq!(wide_again[(5, 2)].symbol(), "┘");
            assert_eq!(calls.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn pending_completion_and_widening_respect_visual_spans() {
        for complete_while_narrow in [false, true] {
            let (release, wait) = gate();
            let (entered, started) = mpsc::sync_channel(1);
            let renderer = Mermaid::scripted(move |_, _| {
                entered.send(()).unwrap();
                wait();
                Ok(diagram())
            });
            let mut state = fixture(renderer, ImageMode::Text, CODE);
            let columns = if complete_while_narrow { 5 } else { 6 };
            let display = state.prepare_markdown_frame(columns);
            let layout = Layout::at_width(&display.document, columns);
            assert!(display.document.search_text().contains("A[開始]"));
            state.app.reflow(&layout, 6);
            state
                .app
                .place_line_cursor(layout.cursor_for_source_line(1));
            state.apply(
                Action::StartVisualLine,
                &layout,
                display.document.search_text(),
            );
            let selection = state.app.visual_source().unwrap();
            drop(layout);
            drop(display);
            assert!(state.mermaid_jobs.poll().is_none());
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            // Columns can change while the worker still owns its only attempt.
            drop(state.prepare_markdown_frame(4));
            release.send(()).unwrap();
            settle(&mut state, columns);

            let display = state.prepare_markdown_frame(6);
            assert!(display.deferred);
            assert!(display.document.text_diagrams.is_empty());
            assert_eq!(state.app.visual_source(), Some(selection));
            let layout = Layout::at_width(&display.document, 6);
            state.apply(Action::Cancel, &layout, display.document.search_text());
            drop(layout);
            drop(display);
            assert_eq!(
                state.prepare_markdown_frame(6).document.text_diagrams.len(),
                1
            );
        }
    }

    #[test]
    fn a_halfwidth_voicing_mark_that_changes_geometry_keeps_source() {
        let mut state = fixture(
            Mermaid::scripted(|_, _| Ok(text_diagram(&["│ｶﾞA│"], 5))),
            KITTY,
            CODE,
        );
        settle(&mut state, 60);
        let display = state.display();
        assert!(display.document.text_diagrams.is_empty());
        assert!(display.document.search_text().contains("A[開始]"));
        assert_eq!(
            display.mermaid_failures.get(),
            0,
            "geometry rejection is not a conversion error"
        );
    }

    #[test]
    fn real_conversion_skips_non_diagrams_and_keeps_the_normal_image()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("diagram.md");
        let input = format!(
            "```mermaid\nflowchart TD\nA[\n```\n\n\
             ```mermaid\nradar-beta\naxis A, B\ncurve one{{1,2}}\n```\n\n\
             ```mermaid\njourney\n    title A trip\n    section Start\n      Walk: 5: Me\n```\n\n\
             ![caption](normal.png)\n\n{CODE}\nAfter"
        );
        std::fs::write(&path, &input)?;
        image::RgbImage::from_pixel(10, 20, image::Rgb([30, 90, 180]))
            .save(dir.path().join("normal.png"))?;
        let mut state =
            Session::with_images(read_document(&path)?, KITTY, Some(Mermaid::default()));
        settle(&mut state, 60);
        let display = state.display();
        let search = display.document.search_text();
        for code in ["A[", "radar-beta", "journey", "caption", "After"] {
            assert!(search.contains(code), "{code}");
        }
        assert!(!search.contains("開始") && !search.contains("完了"));
        assert_eq!(display.document.text_diagrams.len(), 1);
        assert!(
            display.document.text_diagrams[0]
                .rows
                .iter()
                .any(|row| row.contains("開始"))
        );
        assert_eq!(display.images.len(), 1);
        assert_eq!(
            display.images[0]
                .as_ref()
                .unwrap()
                .to_rgb8()
                .get_pixel(0, 0)
                .0,
            [30, 90, 180]
        );
        assert_eq!(display.document.images.len(), 1);
        assert_eq!(display.document.images[0].image, 0);
        assert_eq!(std::fs::read_to_string(path)?, input);
        Ok(())
    }

    #[test]
    fn adjacent_matches_and_source_anchors_survive_width_changes_and_history() {
        let source = format!("Before target\n\n{CODE}\nAfter target\n\nTrailing");
        let mut state = fixture(
            Mermaid::scripted(|_, _| Ok(diagram())),
            ImageMode::Text,
            &source,
        );
        settle(&mut state, 6);
        let initial_id = state.app.document_id();
        let display = state.display();
        let layout = Layout::at_width(&display.document, 6);
        state.app.reflow(&layout, 3);
        let text = display.document.search_text();
        state.apply(Action::StartSearch(Direction::Forward), &layout, text);
        for ch in "target".chars() {
            state.apply(Action::Insert(ch), &layout, text);
        }
        state.apply(Action::Submit, &layout, text);
        state.apply(Action::RepeatSearch { reverse: false }, &layout, text);
        assert_eq!(state.app.search_selection(), Some((2, 2)));
        drop(layout);
        drop(display);

        let assert_position = |state: &mut Session, columns, diagrams| {
            let display = state.prepare_markdown_frame(columns);
            assert_eq!(display.document.text_diagrams.len(), diagrams);
            let text = display.document.search_text();
            let layout = Layout::at_width(&display.document, columns);
            state.app.reflow(&layout, 3);
            assert_eq!(state.app.search_selection(), Some((2, 2)));
            let hit = state.app.highlights().1.unwrap().start;
            assert_eq!(hit, text.rfind("target").unwrap());
            let row = layout.row_for_offset(hit).unwrap();
            assert!((state.app.top_row()..state.app.top_row() + 3).contains(&row));
            let after = source
                .lines()
                .position(|line| line.starts_with("After"))
                .unwrap();
            let cell = layout.cursor_for_source_line(after).unwrap();
            assert_eq!(cell.source.start, source.find("After").unwrap());
        };
        assert_position(&mut state, 5, 0);
        assert_position(&mut state, 6, 1);
        state.app.open_document(document_from_markdown(
            Path::new("other.md"),
            "Other".into(),
        ));
        state.archive_markdown(initial_id);
        let display = state.display();
        let layout = Layout::at_width(&display.document, 5);
        state.apply(Action::JumpBack, &layout, display.document.search_text());
        assert_eq!(state.app.document_id(), initial_id);
        assert_position(&mut state, 5, 0);
        assert_position(&mut state, 6, 1);
    }

    #[test]
    fn reload_cancels_started_work_and_rejects_old_generation() {
        let (release, wait) = gate();
        let (enter, entered) = mpsc::sync_channel(1);
        let seen_cancel = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::clone(&seen_cancel);
        let renderer = Mermaid::scripted(move |source, control| {
            if source.contains("old") {
                enter.send(()).unwrap();
                wait();
                if control.is_cancelled() {
                    cancelled.fetch_add(1, Ordering::Relaxed);
                }
                Ok(text_diagram(&["OLD"], 3))
            } else {
                Ok(text_diagram(&["NEW"], 3))
            }
        });
        let mut state = fixture(renderer, ImageMode::Text, "```mermaid\nold\n```");
        let old_target = Target::new(&state.app);
        drop(state.prepare_markdown_frame(6));
        assert!(state.mermaid_jobs.poll().is_none());
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        state.clear_markdown();
        state.app.replace_document(document_from_markdown(
            Path::new("example.md"),
            "```mermaid\nnew\n```".into(),
        ));
        let display = state.prepare_markdown_frame(6);
        assert!(display.document.search_text().contains("new"));
        drop(display);
        state.receive_mermaid(Updates {
            target: old_target,
            events: vec![Event::Diagram {
                ordinal: 0,
                line: 1,
                timeout_limit: None,
                conversion: Conversion {
                    result: Ok(text_diagram(&["STALE"], 5)),
                    elapsed: Duration::ZERO,
                },
            }],
        });
        assert!(state.mermaid_received.is_none());
        release.send(()).unwrap();
        settle(&mut state, 6);
        assert_eq!(state.display().document.text_diagrams[0].rows, ["NEW"]);
        assert_eq!(seen_cancel.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn fake_clock_discards_late_results_and_distinguishes_both_deadline_scopes() {
        for (per_document, expected_calls, expected_diagrams) in [(30, 2, 1), (7, 1, 0)] {
            let now = Arc::new(AtomicU64::new(0));
            let source_clock = Arc::clone(&now);
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            let origin = Instant::now();
            let renderer = Mermaid::scripted(move |source, _| {
                observed.fetch_add(1, Ordering::Relaxed);
                if source.contains("slow") {
                    now.store(10, Ordering::Relaxed);
                }
                Ok(diagram())
            })
            .with_clock(
                Limits {
                    per_diagram: Duration::from_millis(5),
                    per_document: Duration::from_millis(per_document),
                },
                move || origin + Duration::from_millis(source_clock.load(Ordering::Relaxed)),
            );
            let mut state = fixture(
                renderer,
                ImageMode::Text,
                &format!("```mermaid\nslow\n```\n\n{CODE}"),
            );
            settle(&mut state, 10);
            let display = state.display();
            assert_eq!(display.document.text_diagrams.len(), expected_diagrams);
            assert!(display.document.search_text().contains("slow"));
            assert_eq!(calls.load(Ordering::Relaxed), expected_calls);
            assert_eq!(
                display.mermaid_failures.get(),
                if per_document == 7 { 2 } else { 1 }
            );
        }
    }

    #[test]
    fn a_failed_attempt_does_not_retry_on_return_from_history() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let mut state = fixture(
            Mermaid::scripted(move |_, _| {
                observed.fetch_add(1, Ordering::Relaxed);
                Err(TextFailure::InvalidDiagram)
            }),
            ImageMode::Text,
            CODE,
        );
        settle(&mut state, 20);
        let id = state.app.document_id();
        state.app.open_document(document_from_markdown(
            Path::new("other.md"),
            "Other".into(),
        ));
        state.archive_markdown(id);
        let display = state.display();
        state.apply(
            Action::JumpBack,
            &Layout::at_width(&display.document, 20),
            display.document.search_text(),
        );
        settle(&mut state, 20);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(state.display().document.text_diagrams.is_empty());
    }

    #[test]
    fn history_keeps_completed_rows_and_restarts_only_the_interrupted_tail() {
        let (release, wait) = gate();
        let (enter, entered) = mpsc::sync_channel(1);
        let first_calls = Arc::new(AtomicUsize::new(0));
        let tail_calls = Arc::new(AtomicUsize::new(0));
        let first = Arc::clone(&first_calls);
        let tail = Arc::clone(&tail_calls);
        let renderer = Mermaid::scripted(move |source, _| {
            if source.contains("tail") {
                if tail.fetch_add(1, Ordering::Relaxed) == 0 {
                    enter.send(()).unwrap();
                    wait();
                }
                Ok(text_diagram(&["TAIL"], 4))
            } else {
                first.fetch_add(1, Ordering::Relaxed);
                Ok(diagram())
            }
        });
        let mut state = fixture(
            renderer,
            ImageMode::Text,
            &format!("{CODE}\n```mermaid\ntail\n```"),
        );
        let id = state.app.document_id();
        drop(state.prepare_markdown_frame(6));
        if let Some(updates) = state.mermaid_jobs.poll() {
            state.receive_mermaid(updates);
        }
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        // Departure archives the queued result even though it has not reached a frame.
        state.app.open_document(document_from_markdown(
            Path::new("other.md"),
            "Other".into(),
        ));
        state.archive_markdown(id);
        let display = state.display();
        state.apply(
            Action::JumpBack,
            &Layout::at_width(&display.document, 6),
            display.document.search_text(),
        );
        assert_eq!(
            state.prepare_markdown_frame(6).document.text_diagrams.len(),
            1
        );
        release.send(()).unwrap();
        settle(&mut state, 6);
        assert_eq!(state.display().document.text_diagrams.len(), 2);
        assert_eq!(first_calls.load(Ordering::Relaxed), 1);
        assert_eq!(tail_calls.load(Ordering::Relaxed), 2);
    }
}
