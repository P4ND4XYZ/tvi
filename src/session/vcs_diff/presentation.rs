use std::{
    io,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use image::DynamicImage;

use crate::{
    app::{Document, PreparedSearch, SearchQuery, vcs_diff::Snapshot},
    markdown::{DiagramState, RenderedMarkdown},
    terminal::ImageMode,
    ui::layout::Layout,
};

use super::{
    super::{document_from_shared_markdown, mermaid},
    Key,
};

/// Height affects the viewport, not the layout. Image mode contains the
/// confirmed cell dimensions used for both image preparation and placement.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::session) struct Geometry {
    pub width: u16,
    pub mode: ImageMode,
}

pub(in crate::session) struct Frame {
    pub geometry: Geometry,
    pub layout: Layout<'static>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Purpose {
    Compare(Key),
    Close(Key),
    Resize(u64),
    Diagrams(u64, mermaid::Target),
}

pub(super) struct Source {
    document: Arc<RenderedMarkdown>,
    images: Vec<Option<Arc<DynamicImage>>>,
}

impl From<&mermaid::PreparedDisplay> for Source {
    fn from(display: &mermaid::PreparedDisplay) -> Self {
        Self {
            document: display.document.clone(),
            images: display.images.clone(),
        }
    }
}

impl Source {
    pub(super) fn still_matches(&self, display: &mermaid::PreparedDisplay) -> bool {
        Arc::ptr_eq(&self.document, &display.document)
            && self.images.len() == display.images.len()
            && self
                .images
                .iter()
                .zip(&display.images)
                .all(|(old, new)| match (old, new) {
                    (Some(old), Some(new)) => Arc::ptr_eq(old, new),
                    (None, None) => true,
                    _ => false,
                })
    }
}

pub(super) enum Content {
    Current(Source),
    Fresh {
        path: PathBuf,
        text: Arc<String>,
        mode: ImageMode,
        render_mermaid: bool,
        state: Option<DiagramState>,
    },
    Diagrams {
        path: PathBuf,
        text: Arc<String>,
        state: DiagramState,
        display: Box<mermaid::PreparedDisplay>,
        updates: mermaid::Updates,
    },
    Ready(Box<Install>),
}

pub(super) enum Install {
    Current(Source),
    Fresh(Document, mermaid::PreparedDisplay, mermaid::Expansion),
    SameDocument(DiagramState, mermaid::PreparedDisplay, mermaid::Expansion),
    Diagrams(
        DiagramState,
        mermaid::PreparedDisplay,
        mermaid::DiagramEffects,
    ),
}

impl Install {
    fn layout(&self, snapshot: Option<&Snapshot>, geometry: Geometry) -> Layout<'static> {
        let (document, images) = match self {
            Self::Current(source) => (&source.document, &source.images),
            Self::Fresh(_, display, _)
            | Self::Diagrams(_, display, _)
            | Self::SameDocument(_, display, _) => (&display.document, &display.images),
        };
        Layout::prepare(document, snapshot, geometry.width, images, geometry.mode)
    }

    fn needs_search(&self) -> bool {
        match self {
            Self::Current(_) => false,
            Self::Fresh(..) | Self::SameDocument(..) => true,
            Self::Diagrams(_, _, effects) => effects.changes_text(),
        }
    }
}

impl Content {
    fn prepare(self) -> Install {
        match self {
            Self::Current(source) => Install::Current(source),
            Self::Fresh {
                path,
                text,
                mode,
                render_mermaid,
                state,
            } => {
                let mut document = document_from_shared_markdown(&path, text);
                let same = state.is_some();
                if let Some(state) = state {
                    document
                        .display_input()
                        .expect("Markdown draft")
                        .2
                        .set_diagram_state(state);
                }
                let (display, expansion) =
                    mermaid::prepare_document(&mut document, mode, render_mermaid);
                if same {
                    Install::SameDocument(document.diagram_state(), display, expansion)
                } else {
                    Install::Fresh(document, display, expansion)
                }
            }
            Self::Diagrams {
                path,
                text,
                state,
                mut display,
                updates,
            } => {
                let mut draft = document_from_shared_markdown(&path, text);
                draft
                    .display_input()
                    .expect("Markdown draft")
                    .2
                    .set_diagram_state(state);
                let effects = mermaid::publish_document(&mut draft, &mut display, updates);
                Install::Diagrams(draft.diagram_state(), *display, effects)
            }
            Self::Ready(install) => *install,
        }
    }
}

pub(in crate::session) struct ResultFrame {
    pub(super) frame: Frame,
    pub(super) install: Install,
    pub(super) search: Option<PreparedSearch>,
}

pub(in crate::session) struct Work {
    pub(super) content: Content,
    pub(super) geometry: Geometry,
    pub(super) snapshot: Option<Arc<Snapshot>>,
    pub(super) query: SearchQuery,
    pub(super) reuse: Option<Frame>,
}

impl Work {
    pub(in crate::session) fn prepare(self, cancelled: &AtomicBool) -> Option<ResultFrame> {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let install = self.content.prepare();
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let layout = self
            .reuse
            .filter(|frame| frame.geometry == self.geometry)
            .map_or_else(
                || install.layout(self.snapshot.as_deref(), self.geometry),
                |frame| frame.layout,
            );
        let search = install.needs_search().then(|| self.query.prepare(&layout));
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        Some(ResultFrame {
            frame: Frame {
                geometry: self.geometry,
                layout,
            },
            install,
            search,
        })
    }
}

pub(super) enum Status {
    Working,
    Ready,
    Failed,
}

pub(super) struct Job {
    pub purpose: Purpose,
    pub snapshot: Option<Arc<Snapshot>>,
    pub outcomes: Option<mermaid::RecordedOutcomes>,
    cancelled: Arc<AtomicBool>,
    receive: Receiver<ResultFrame>,
    ready: Option<ResultFrame>,
}

impl Job {
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub(super) fn status(&mut self) -> Status {
        if self.ready.is_none() {
            match self.receive.try_recv() {
                Ok(result) => self.ready = Some(result),
                Err(TryRecvError::Empty) => return Status::Working,
                Err(TryRecvError::Disconnected) => return Status::Failed,
            }
        }
        Status::Ready
    }

    pub(super) fn take(&mut self) -> ResultFrame {
        self.ready.take().expect("ready presentation")
    }

    pub(super) fn put_back(&mut self, result: ResultFrame) {
        self.ready = Some(result);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Default)]
pub(super) struct Presentation {
    pub current: Option<Rc<Frame>>,
    pub job: Option<Job>,
    pub retired_images: Vec<u32>,
    #[cfg(test)]
    launch: Option<Box<dyn Fn(Work, Arc<AtomicBool>) -> io::Result<Receiver<ResultFrame>>>>,
}

impl Presentation {
    pub(super) fn set_frame(&mut self, next: Option<Frame>) {
        if let Some(old) = self.current.take() {
            self.retired_images.extend(old.layout.transmitted_ids());
        }
        self.current = next.map(Rc::new);
    }

    pub(super) fn start(
        &mut self,
        purpose: Purpose,
        work: Work,
        outcomes: Option<mermaid::RecordedOutcomes>,
    ) -> io::Result<()> {
        let snapshot = work.snapshot.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let launch = self.launch.as_deref().unwrap_or(&spawn);
        #[cfg(not(test))]
        let launch = spawn;
        let receive = launch(work, cancelled.clone())?;
        self.job = Some(Job {
            purpose,
            snapshot,
            outcomes,
            cancelled,
            receive,
            ready: None,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn set_launcher(
        &mut self,
        launch: impl Fn(Work, Arc<AtomicBool>) -> io::Result<Receiver<ResultFrame>> + 'static,
    ) {
        self.launch = Some(Box::new(launch));
    }
}

pub(in crate::session) fn spawn(
    work: Work,
    cancelled: Arc<AtomicBool>,
) -> io::Result<Receiver<ResultFrame>> {
    let (send, receive) = mpsc::channel();
    thread::Builder::new()
        .name("tvi-vcs-frame".into())
        .spawn(move || {
            if let Some(frame) = work.prepare(&cancelled) {
                let _ = send.send(frame);
            }
        })?;
    Ok(receive)
}
