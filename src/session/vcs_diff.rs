use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use crate::{
    app::{Document, Mode, vcs_diff::Snapshot},
    lua::{VcsDiffCallback, VcsDiffError, VcsDiffResult},
    markdown::{RenderedMarkdown, diff},
    vcs,
};

use super::{Session, document_from_markdown, document_from_shared_markdown, mermaid};

pub(super) mod presentation;
use presentation::{Content, Install, Presentation, Purpose, ResultFrame, Status};
pub(super) use presentation::{Frame, Geometry};

#[derive(Default)]
pub(super) struct Comparison {
    serial: u64,
    active: Option<Active>,
    closing: Option<Closing>,
    presentation: Presentation,
    frame_epoch: Option<u64>,
    source_origin: Option<(u64, super::MarkdownPosition)>,
    delivery: Option<Delivery>,
    #[cfg(test)]
    launch: Option<Launch>,
}

#[cfg(test)]
type Launch = Box<dyn Fn(Work, Arc<AtomicBool>) -> io::Result<Receiver<Computed>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    epoch: u64,
    request: u64,
    right: u64,
}

struct Active {
    key: Key,
    path: PathBuf,
    latest: Arc<String>,
    basis: Option<CachedBasis>,
    job: Option<Job>,
    staged: Option<Computed>,
    shown: Option<(u64, Shown)>,
    failed_right: Option<u64>,
    reopen: bool,
    callback: Option<VcsDiffCallback>,
}

struct Closing {
    key: Key,
    latest: Arc<String>,
    delivery: Option<Delivery>,
}

#[derive(Clone)]
struct Shown {
    semantic: Arc<diff::Document>,
    snapshot: Arc<Snapshot>,
}

struct Basis {
    semantic: diff::Document,
    rendered: Arc<RenderedMarkdown>,
}

type CachedBasis = Arc<Result<Basis, VcsDiffError>>;

pub(super) struct Work {
    path: PathBuf,
    right: Arc<String>,
    basis: Option<CachedBasis>,
    previous: Option<Shown>,
}

pub(super) struct Computed {
    basis: CachedBasis,
    shown: Option<Shown>,
    navigation: Vec<Option<usize>>,
}

impl Work {
    pub(super) fn compute(
        self,
        read_checkout: impl FnOnce(&Path) -> Result<Option<String>, vcs::ReadError>,
        cancelled: &AtomicBool,
    ) -> Option<Computed> {
        let live = || !cancelled.load(Ordering::Relaxed);
        if !live() {
            return None;
        }
        let basis = if let Some(basis) = self.basis {
            basis
        } else {
            let text = read_checkout(&self.path);
            if !live() {
                return None;
            }
            Arc::new(match text {
                Ok(Some(text)) => Ok(Basis {
                    semantic: diff::Document::parse(&text),
                    rendered: Snapshot::render_base(&text),
                }),
                Ok(None) => Err(VcsDiffError::BasePathMissing),
                Err(error) => Err(VcsDiffError::Failed(error.to_string())),
            })
        };
        if !live() {
            return None;
        }
        let shown = basis.as_ref().as_ref().ok().map(|basis| {
            let semantic = Arc::new(diff::Document::parse(&self.right));
            let difference = basis.semantic.compare(&semantic);
            Shown {
                semantic,
                snapshot: Arc::new(Snapshot {
                    base: Arc::clone(&basis.rendered),
                    difference,
                }),
            }
        });
        let navigation = self
            .previous
            .zip(shown.as_ref())
            .filter(|_| live())
            .map_or_else(Vec::new, |(old, new)| surviving_hunks(&old, new));
        live().then_some(Computed {
            basis,
            shown,
            navigation,
        })
    }
}

fn surviving_hunks(old: &Shown, new: &Shown) -> Vec<Option<usize>> {
    let previous = &old.snapshot.difference;
    let latest = &new.snapshot.difference;
    if previous.hunks.is_empty() || latest.hunks.is_empty() {
        return Vec::new();
    }
    // The unchanged semantic correspondence survives new markup and shifted byte offsets.
    let same: BTreeMap<_, _> = old
        .semantic
        .compare(&new.semantic)
        .blocks
        .into_iter()
        .filter_map(|block| {
            let (base, work) = block.base.zip(block.work)?;
            (base.changes.is_empty() && work.changes.is_empty())
                .then_some((base.source, work.source))
        })
        .collect();
    let source = |block: &diff::AlignedBlock| {
        (
            block.base.as_ref().map(|b| b.source),
            block.work.as_ref().map(|w| w.source),
        )
    };
    let starts: BTreeMap<_, _> = latest
        .hunks
        .iter()
        .enumerate()
        .map(|(i, hunk)| (source(&latest.blocks[hunk.start]), i))
        .collect();
    previous
        .hunks
        .iter()
        .map(|hunk| {
            let translate = |block: &diff::AlignedBlock| {
                let (base, work) = source(block);
                Some((
                    base,
                    match work {
                        Some(work) => Some(*same.get(&work)?),
                        None => None,
                    },
                ))
            };
            let next = *starts.get(&translate(&previous.blocks[hunk.start])?)?;
            let dst = &latest.hunks[next];
            (hunk.len() == dst.len()
                && previous.blocks[hunk.clone()]
                    .iter()
                    .zip(&latest.blocks[dst.clone()])
                    .all(|(old, new)| translate(old) == Some(source(new))))
            .then_some(next)
        })
        .collect()
}

struct Job {
    key: Key,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Computed>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

struct Delivery {
    key: Key,
    callback: VcsDiffCallback,
    result: VcsDiffResult,
}

impl Comparison {
    fn start(&self, active: &mut Active) -> io::Result<()> {
        let work = Work {
            path: active.path.clone(),
            right: Arc::clone(&active.latest),
            basis: active.basis.clone(),
            previous: active.shown.as_ref().map(|(_, shown)| shown.clone()),
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let launch = self.launch.as_deref().unwrap_or(&spawn);
        #[cfg(not(test))]
        let launch = spawn;
        let result = launch(work, Arc::clone(&cancelled))?;
        active.job = Some(Job {
            key: active.key,
            cancelled,
            result,
        });
        Ok(())
    }

    pub(super) fn depart(&mut self, epoch: u64) {
        if self.source_origin.is_some_and(|(owner, _)| owner != epoch) {
            self.source_origin = None;
        }
        if self.active.as_ref().is_some_and(|a| a.key.epoch != epoch) {
            self.active = None;
        }
        if self.delivery.as_ref().is_some_and(|d| d.key.epoch != epoch) {
            self.delivery = None;
        }
        if self
            .closing
            .as_ref()
            .is_some_and(|close| close.key.epoch != epoch)
        {
            self.closing = None;
        }
        if self.frame_epoch.is_some_and(|owner| owner != epoch) {
            self.frame_epoch = None;
            self.presentation.set_frame(None);
        }
        if self
            .presentation
            .job
            .as_ref()
            .is_some_and(|job| match job.purpose {
                Purpose::Compare(key) | Purpose::Close(key) => key.epoch != epoch,
                Purpose::Diagrams(_, target) => target.epoch != epoch,
                Purpose::Resize(_) => self.presentation.current.is_none(),
            })
        {
            self.presentation.job = None;
        }
    }

    pub(super) fn frame(&self) -> Option<&Rc<Frame>> {
        self.presentation.current.as_ref()
    }

    pub(super) fn retired_images(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.presentation.retired_images)
    }

    pub(super) fn retire(&mut self) {
        self.frame_epoch = None;
        self.presentation.set_frame(None);
        self.presentation.job = None;
    }

    pub(super) fn staged_outcomes(&mut self, id: u64) -> Option<mermaid::RecordedOutcomes> {
        let job = self.presentation.job.as_mut()?;
        matches!(job.purpose, Purpose::Diagrams(doc, _) if doc == id)
            .then(|| job.outcomes.take())
            .flatten()
    }

    pub(super) fn accepting_saved_right(&self) -> bool {
        self.active.is_some() || self.closing.is_some()
    }

    pub(super) fn can_navigate(&self) -> bool {
        self.closing.is_none()
            && self
                .active
                .as_ref()
                .is_none_or(|active| active.shown.is_some())
    }

    pub(super) fn awaiting_frame(&self) -> bool {
        self.delivery.is_some()
    }

    pub(super) fn after_frame(&mut self, epoch: u64) -> Option<(VcsDiffCallback, VcsDiffResult)> {
        self.depart(epoch);
        self.delivery
            .take()
            .filter(|d| d.key.request == self.serial)
            .map(|d| (d.callback, d.result))
    }

    #[cfg(test)]
    pub(super) fn set_launcher(&mut self, launch: Launch) {
        self.launch = Some(launch);
    }

    #[cfg(test)]
    pub(super) fn draw_inline_for_test(&mut self) {
        self.presentation.set_launcher(|work, cancelled| {
            let (send, receive) = mpsc::channel();
            if let Some(result) = work.prepare(&cancelled) {
                assert!(send.send(result).is_ok());
            }
            Ok(receive)
        });
    }

    #[cfg(test)]
    pub(super) fn set_presentation_launcher(
        &mut self,
        launch: impl Fn(presentation::Work, Arc<AtomicBool>) -> io::Result<Receiver<ResultFrame>>
        + 'static,
    ) {
        self.presentation.set_launcher(launch);
    }
}

fn spawn(work: Work, cancelled: Arc<AtomicBool>) -> io::Result<Receiver<Computed>> {
    spawn_with(work, cancelled, vcs::read_checkout)
}

pub(super) fn spawn_with(
    work: Work,
    cancelled: Arc<AtomicBool>,
    read_checkout: impl FnOnce(&Path) -> Result<Option<String>, vcs::ReadError> + Send + 'static,
) -> io::Result<Receiver<Computed>> {
    let (send, receive) = mpsc::channel();
    thread::Builder::new()
        .name("tvi-vcs-diff".into())
        .spawn(move || {
            if let Some(computed) = work.compute(read_checkout, &cancelled) {
                let _ = send.send(computed);
            }
        })?;
    Ok(receive)
}

fn worker_failure() -> VcsDiffError {
    VcsDiffError::Failed("The comparison could not be prepared.".into())
}

impl Session {
    pub(super) fn open_vcs_diff(
        &mut self,
        callback: Result<Option<VcsDiffCallback>, String>,
    ) -> Result<bool, String> {
        if self.app.markdown_dirty() {
            return Err(super::edit_files::SAVE_BEFORE_DIFF.into());
        }
        self.enforce_confirmation()?;
        if self.app.mode() == Mode::Insert {
            return Ok(false);
        }
        let epoch = self.app.display_epoch();
        self.vcs_diff.depart(epoch);
        if self.vcs_diff.active.is_some()
            || (self.app.comparison().is_some() && self.vcs_diff.closing.is_none())
        {
            return Ok(false);
        }
        let callback = callback?;
        let markdown = self
            .app
            .document()
            .markdown()
            .ok_or("no Markdown document is displayed")?;
        let path = self.app.document_path();
        if path.file_name().is_none() {
            return Err("document path is unavailable".into());
        }
        let closing = self.vcs_diff.closing.as_ref();
        self.vcs_diff.serial += 1;
        let mut active = Active {
            key: Key {
                epoch,
                request: self.vcs_diff.serial,
                right: 0,
            },
            path: path.to_owned(),
            latest: Arc::clone(closing.map_or(markdown.shared_text(), |close| &close.latest)),
            basis: None,
            job: None,
            staged: None,
            shown: None,
            failed_right: None,
            reopen: closing.is_some() && self.app.comparison().is_some(),
            callback,
        };
        self.vcs_diff
            .start(&mut active)
            .map_err(|_| "The comparison worker could not be started.")?;
        self.vcs_diff.closing = None;
        self.vcs_diff.active = Some(active);
        Ok(true)
    }

    pub(super) fn close_vcs_diff(&mut self) {
        self.vcs_diff.depart(self.app.display_epoch());
        self.vcs_diff.delivery = None;
        if let Some(active) = self.vcs_diff.active.take() {
            if self
                .vcs_diff
                .presentation
                .job
                .as_ref()
                .is_some_and(|job| matches!(job.purpose, Purpose::Compare(_)))
            {
                self.vcs_diff.presentation.job = None;
            }
            if self.app.comparison().is_some() || self.working_text_changed(&active.latest) {
                self.vcs_diff.closing = Some(Closing {
                    key: active.key,
                    latest: active.latest,
                    delivery: None,
                });
            }
        } else if let Some(close) = &mut self.vcs_diff.closing {
            close.delivery = None;
        } else {
            self.app.close_comparison();
        }
    }

    pub(super) fn accept_watched_markdown(&mut self, text: String) -> bool {
        self.vcs_diff.depart(self.app.display_epoch());
        let markdown = self
            .app
            .document()
            .markdown()
            .expect("watch only reads Markdown");
        let shared = |text: String| {
            if text == markdown.text() {
                markdown.shared_text().clone()
            } else {
                Arc::new(text)
            }
        };
        if let Some(active) = &mut self.vcs_diff.active {
            if text != *active.latest {
                if self
                    .vcs_diff
                    .delivery
                    .as_ref()
                    .is_some_and(|d| d.key == active.key)
                {
                    active.callback = self.vcs_diff.delivery.take().map(|d| d.callback);
                }
                active.key.right += 1;
                active.latest = shared(text);
                active.staged = None;
            }
            return false;
        }
        if let Some(close) = &mut self.vcs_diff.closing {
            if text != *close.latest {
                close.key.right += 1;
                close.latest = shared(text);
            }
            return false;
        }
        if text == markdown.text() {
            return false;
        }
        self.install_reloaded_markdown(text);
        true
    }

    /// Install bytes after an ordinary Markdown reload succeeds. This also
    /// resets edit history when the reloaded bytes happen to equal the buffer.
    pub(super) fn install_reloaded_markdown(&mut self, text: String) {
        let replacement = document_from_markdown(self.app.document_path(), text);
        let position = self
            .app
            .showing_markdown_source()
            .then(|| self.markdown_position());
        self.vcs_diff.retire();
        self.replace_watched_markdown(replacement, false);
        if let Some(position) = position {
            self.app.stage_markdown_position(position);
        }
    }

    fn working_text_changed(&self, text: &Arc<String>) -> bool {
        !Arc::ptr_eq(
            self.app
                .document()
                .markdown()
                .expect("working Markdown")
                .shared_text(),
            text,
        )
    }

    fn receive_comparison(&mut self) {
        let Some(mut active) = self.vcs_diff.active.take() else {
            return;
        };
        let completed = active
            .job
            .as_ref()
            .and_then(|job| match job.result.try_recv() {
                Ok(result) => Some((job.key, result)),
                Err(TryRecvError::Disconnected) => Some((
                    job.key,
                    Computed {
                        basis: Arc::new(Err(worker_failure())),
                        shown: None,
                        navigation: Vec::new(),
                    },
                )),
                Err(TryRecvError::Empty) => None,
            });
        if let Some((key, computed)) = completed {
            active.job = None;
            if (key.epoch, key.request) == (active.key.epoch, active.key.request) {
                // An obsolete right cannot publish, but its checkout belongs to this opening.
                active.basis = Some(computed.basis.clone());
                if key == active.key {
                    active.staged = Some(computed);
                }
            }
        }
        let dirty = active
            .shown
            .as_ref()
            .is_none_or(|(right, _)| *right != active.key.right);
        if dirty
            && active.failed_right != Some(active.key.right)
            && active.job.is_none()
            && active.staged.is_none()
            && self.vcs_diff.start(&mut active).is_err()
        {
            active.staged = Some(Computed {
                basis: Arc::new(Err(worker_failure())),
                shown: None,
                navigation: Vec::new(),
            });
        }
        self.vcs_diff.active = Some(active);
    }

    /// The production handoff runs after input and watched reads. Preparing is
    /// independent of modality; the UI decides only when to publish a frame.
    pub(super) fn advance_vcs_diff(&mut self, geometry: Geometry, can_publish: bool) -> bool {
        self.vcs_diff.depart(self.app.display_epoch());
        self.receive_comparison();
        let can_publish = can_publish && !self.app.comparison_move_pending();
        if let Some(mut job) = self.vcs_diff.presentation.job.take() {
            let status = job.status();
            if self.presentation_is_current(job.purpose) {
                match status {
                    Status::Working => {
                        self.vcs_diff.presentation.job = Some(job);
                        return false;
                    }
                    Status::Ready if !can_publish => {
                        self.vcs_diff.presentation.job = Some(job);
                        return false;
                    }
                    Status::Ready => {
                        let result = job.take();
                        if let Install::Current(source) = &result.install
                            && !self.prepared.as_ref().is_some_and(|(id, display)| {
                                *id == self.app.document_id() && source.still_matches(display)
                            })
                        {
                            // The ordinary frame may have adopted a Mermaid
                            // handoff while the first split layout was in flight.
                            return false;
                        }
                        if result.frame.geometry != geometry
                            || result.search.as_ref().is_some_and(|search| {
                                !Document::search_matches_frame(&self.app, search)
                            })
                        {
                            let work = presentation::Work {
                                content: Content::Ready(Box::new(result.install)),
                                geometry,
                                snapshot: job.snapshot.clone(),
                                query: Document::search_query_for_frame(&self.app),
                                reuse: Some(result.frame),
                            };
                            let outcomes = job.outcomes.take();
                            return !self.start_presentation(job.purpose, work, outcomes)
                                && self.presentation_failed(job.purpose);
                        }
                        if matches!(result.install, Install::Fresh(..))
                            && (self.app.mode() != Mode::Normal || self.app.help_open())
                        {
                            job.put_back(result);
                            self.vcs_diff.presentation.job = Some(job);
                            return false;
                        }
                        self.publish_presentation(job.purpose, Some(result));
                        return true;
                    }
                    Status::Failed => {
                        return self.presentation_failed(job.purpose);
                    }
                }
            } else if matches!(status, Status::Working) {
                // Coalesce revisions instead of starting one worker per saved file.
                job.cancel();
                self.vcs_diff.presentation.job = Some(job);
                return false;
            }
        }

        if let Some((purpose, work, outcomes)) = self.next_presentation(geometry) {
            if let Some(work) = work {
                if self.start_presentation(purpose, work, outcomes) {
                    // Real workers normally finish on a later idle/input poll.
                    #[cfg(test)]
                    if self
                        .vcs_diff
                        .presentation
                        .job
                        .as_mut()
                        .is_some_and(|job| matches!(job.status(), Status::Ready))
                    {
                        return self.advance_vcs_diff(geometry, can_publish);
                    }
                    false
                } else {
                    self.presentation_failed(purpose)
                }
            } else if can_publish {
                // Failed checkout with no new body, or cancellation while still ordinary.
                self.publish_presentation(purpose, None);
                true
            } else {
                false
            }
        } else {
            false
        }
    }

    fn presentation_is_current(&self, purpose: Purpose) -> bool {
        match purpose {
            Purpose::Compare(key) => self
                .vcs_diff
                .active
                .as_ref()
                .is_some_and(|active| active.key == key),
            Purpose::Close(key) => self
                .vcs_diff
                .closing
                .as_ref()
                .is_some_and(|close| close.key == key),
            Purpose::Resize(id) => {
                self.app.document_id() == id && self.vcs_diff.presentation.current.is_some()
            }
            Purpose::Diagrams(id, target) => {
                self.app.document_id() == id && self.mermaid_target == Some(target)
            }
        }
    }

    fn next_presentation(
        &mut self,
        geometry: Geometry,
    ) -> Option<(
        Purpose,
        Option<presentation::Work>,
        Option<mermaid::RecordedOutcomes>,
    )> {
        let frame_work = |snapshot, content| presentation::Work {
            geometry,
            snapshot,
            content,
            query: Document::search_query_for_frame(&self.app),
            reuse: None,
        };
        let source_selected = self.app.markdown_source_selected();
        let display = self
            .prepared
            .as_ref()
            .filter(|(id, _)| *id == self.app.document_id())
            .map(|(_, display)| display);
        let content = |text: &Arc<String>| {
            if !self.working_text_changed(text)
                && let Some(display) = display
            {
                Content::Current(display.as_ref().into())
            } else {
                Content::Fresh {
                    path: self.app.document_path().to_owned(),
                    text: text.clone(),
                    mode: self.image_mode,
                    render_mermaid: self.renderer.is_some(),
                    state: (!self.working_text_changed(text))
                        .then(|| self.app.document().diagram_state()),
                }
            }
        };
        if let Some(close) = &self.vcs_diff.closing {
            if source_selected {
                let changed = self.working_text_changed(&close.latest);
                return (!changed || (self.app.mode() == Mode::Normal && !self.app.help_open()))
                    .then_some((Purpose::Close(close.key), None, None));
            }
            let work = (self.app.comparison().is_some()
                || self.working_text_changed(&close.latest))
            .then(|| frame_work(None, content(&close.latest)));
            return Some((Purpose::Close(close.key), work, None));
        }
        if let Some(active) = &self.vcs_diff.active
            && let Some(computed) = &active.staged
        {
            let snapshot = computed.shown.as_ref().map(|shown| shown.snapshot.clone());
            if source_selected && snapshot.is_none() {
                let changed = self.working_text_changed(&active.latest);
                return (!changed || (self.app.mode() == Mode::Normal && !self.app.help_open()))
                    .then_some((Purpose::Compare(active.key), None, None));
            }
            let work =
                (snapshot.is_some() || self.working_text_changed(&active.latest) || active.reopen)
                    .then(|| frame_work(snapshot, content(&active.latest)));
            return Some((Purpose::Compare(active.key), work, None));
        }
        let current = self.vcs_diff.presentation.current.as_ref()?;
        let display = display.expect("managed layout has prepared Markdown");
        let id = self.app.document_id();
        let snapshot = self.app.comparison().cloned();
        if let Some(updates) = self.mermaid_received.take()
            && self.mermaid_target == Some(updates.target)
        {
            let outcomes = mermaid::RecordedOutcomes::of(&updates);
            let content = Content::Diagrams {
                path: self.app.document_path().to_owned(),
                text: self
                    .app
                    .document()
                    .markdown()
                    .expect("working Markdown")
                    .shared_text()
                    .clone(),
                state: self.app.document().diagram_state(),
                display: Box::new(display.fork_for_updates()),
                updates,
            };
            return Some((
                Purpose::Diagrams(id, outcomes.target),
                Some(frame_work(snapshot, content)),
                Some(outcomes),
            ));
        }
        (current.geometry != geometry).then(|| {
            (
                Purpose::Resize(id),
                Some(frame_work(
                    snapshot,
                    Content::Current(display.as_ref().into()),
                )),
                None,
            )
        })
    }

    fn start_presentation(
        &mut self,
        purpose: Purpose,
        work: presentation::Work,
        outcomes: Option<mermaid::RecordedOutcomes>,
    ) -> bool {
        self.vcs_diff
            .presentation
            .start(purpose, work, outcomes)
            .is_ok()
    }

    fn presentation_failed(&mut self, purpose: Purpose) -> bool {
        if let Purpose::Compare(key) = purpose {
            let mut active = self.vcs_diff.active.take().expect("failed presentation");
            if active.shown.is_some() {
                // A failed frame cannot change a visible snapshot. A new
                // right revision may try again; don't spin on this one.
                active.failed_right = Some(key.right);
                active.staged = None;
                self.vcs_diff.active = Some(active);
            } else {
                let delivery = active.callback.take().map(|callback| Delivery {
                    key,
                    callback,
                    result: Err(worker_failure()),
                });
                if active.reopen || self.working_text_changed(&active.latest) {
                    self.vcs_diff.closing = Some(Closing {
                        key,
                        latest: active.latest,
                        delivery,
                    });
                } else {
                    self.vcs_diff.delivery = delivery;
                    return self.vcs_diff.delivery.is_some();
                }
            }
        }
        if matches!(purpose, Purpose::Diagrams(..)) {
            self.sync_mermaid_viewport(None);
            return true;
        }
        false
    }

    fn publish_presentation(&mut self, purpose: Purpose, ready: Option<ResultFrame>) {
        let source_selected = self.app.markdown_source_selected();
        let from_source = source_selected && self.app.comparison().is_none() && ready.is_some();
        let origin = from_source.then(|| self.markdown_position());
        let mut source_return = None;
        let mut comparison = None;
        if let Purpose::Compare(key) = purpose {
            let mut active = self.vcs_diff.active.take().expect("matched comparison");
            let computed = active.staged.take().expect("prepared comparison");
            if source_selected && computed.shown.is_none() {
                source_return = Some(active.latest.clone());
            } else if active.reopen || computed.shown.is_none() {
                self.app.close_comparison();
                active.reopen = false;
            }
            let outcome = if let Some(shown) = computed.shown {
                let count = shown.snapshot.difference.hunks.len();
                comparison = Some((shown.snapshot.clone(), computed.navigation));
                active.shown = Some((key.right, shown));
                Ok(count)
            } else {
                Err(computed
                    .basis
                    .as_ref()
                    .as_ref()
                    .err()
                    .cloned()
                    .unwrap_or_else(worker_failure))
            };
            if let Some(callback) = active.callback.take() {
                self.vcs_diff.delivery = Some(Delivery {
                    key,
                    callback,
                    result: outcome,
                });
            }
            if comparison.is_some() {
                self.vcs_diff.active = Some(active);
            }
        } else if matches!(purpose, Purpose::Close(_)) {
            let close = self.vcs_diff.closing.take().expect("matched close");
            if source_selected {
                source_return = Some(close.latest);
            } else {
                self.app.close_comparison();
            }
            self.vcs_diff.delivery = close.delivery.map(|mut delivery| {
                delivery.key = close.key;
                delivery
            });
        }
        if let Some(text) = source_return {
            self.restore_source_after_comparison(text);
            return;
        }
        if let Some(ready) = ready {
            self.install_presentation(ready, comparison.is_some());
        }
        if let Some((snapshot, navigation)) = comparison {
            let installed = self.app.install_comparison_with_navigation(
                (self.app.document_id(), self.app.display_epoch()),
                snapshot,
                &navigation,
            );
            debug_assert!(installed);
            if let Some(origin) = origin {
                self.vcs_diff.source_origin = Some((self.app.display_epoch(), origin));
                self.app.stage_markdown_position(origin);
                self.drawn_cursor = None;
            }
        }
    }

    fn restore_source_after_comparison(&mut self, text: Arc<String>) {
        let current = self.markdown_position();
        let origin = self.vcs_diff.source_origin.take().map(|(_, origin)| origin);
        let closed = self.app.close_comparison();
        let changed = self.working_text_changed(&text);
        if changed {
            let document = document_from_shared_markdown(self.app.document_path(), text);
            self.replace_watched_markdown(document, false);
        }
        if closed || changed {
            self.vcs_diff.retire();
            self.clear_markdown();
            self.app.stage_markdown_position(
                origin.map_or(current, |origin| origin.with_search_from(current)),
            );
            self.drawn_cursor = None;
        }
    }

    fn install_presentation(&mut self, ready: ResultFrame, with_comparison: bool) {
        match ready.install {
            Install::Current(_) => {}
            Install::Fresh(document, display, expansion) => {
                self.replace_watched_markdown(document, with_comparison);
                expansion.apply_prepared(
                    &mut self.app,
                    display.document.search_text().len(),
                    ready.search.expect("prepared replacement search"),
                );
                self.reload_positions = None;
                self.prepared = Some((self.app.document_id(), Rc::new(display)));
            }
            Install::SameDocument(state, display, expansion) => {
                Document::install_diagram_state(&mut self.app, state);
                expansion.apply_prepared(
                    &mut self.app,
                    display.document.search_text().len(),
                    ready.search.expect("prepared frame search"),
                );
                self.prepared = Some((self.app.document_id(), Rc::new(display)));
            }
            Install::Diagrams(state, display, effects) => {
                Document::install_diagram_state(&mut self.app, state);
                effects.apply_prepared(&mut self.app, ready.search);
                if let Some((_, old)) = &self.prepared {
                    display.inherit_notices(old);
                }
                self.prepared = Some((self.app.document_id(), Rc::new(display)));
            }
        }
        self.vcs_diff.frame_epoch = Some(self.app.display_epoch());
        self.vcs_diff.presentation.set_frame(Some(ready.frame));
    }

    fn replace_watched_markdown(&mut self, document: Document, with_comparison: bool) {
        let old = self.app.document_id();
        self.clear_markdown();
        if with_comparison {
            self.app.replace_comparison_document(document);
        } else {
            self.app.replace_document(document);
        }
        let id = self.app.document_id();
        self.reload_positions = (!self.app.showing_markdown_source()).then_some(id);
        if let Some((request, _)) = &mut self.source_scroll
            && *request == old
        {
            *request = id;
        }
    }
}
