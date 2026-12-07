use std::{
    cell::{OnceCell, RefCell},
    collections::VecDeque,
    fs, io,
    path::{self, Path, PathBuf},
    rc::Rc,
    string::FromUtf8Error,
    sync::Arc,
    time::{Duration, Instant},
};

use crossterm::event::{Event, KeyEvent, KeyEventKind};
use ratatui::layout::{Position, Size};

use crate::{
    app::{Action, App, CommandRequest, Direction, Document, MarkdownPosition, Mode, ViewRows},
    files,
    logging::{self, Level},
    lua::{DocumentInfo, DocumentKind, FileOpen, Host, LuaLink, Runtime, VcsDiffCallback},
    markdown::{MarkdownRenderer, SourceSpan, tui_markdown::TuiMarkdown},
    pdf::{self as pdf_format, Failure as PdfFailure},
    terminal::{self, BufferedInput, CellSizeStatus, ImageMode, InputRead, Screen},
    ui::{
        self,
        float::{FloatOptions, Floats},
        input::{Input, InputAction, is_escape, plugin_key},
        layout::{Layout, PdfGeometry},
    },
};

#[cfg(test)]
use crate::app::vcs_diff::Snapshot as DiffSnapshot;
#[cfg(test)]
use crate::images;

mod clipboard;
#[cfg(test)]
#[path = "ui/tests/diff_view.rs"]
mod diff_view;
mod edit_files;
mod mermaid;
mod pdf;
mod vcs_diff;
mod watch;

const BODY_VIEW: u64 = 1;

struct Session {
    app: App,
    clipboard: Box<dyn clipboard::ClipboardWriter>,
    copy_error: Option<String>,
    floats: Floats,
    image_mode: ImageMode,
    renderer: Option<crate::mermaid::Mermaid>,
    mermaid_jobs: mermaid::Jobs,
    mermaid_target: Option<mermaid::Target>,
    mermaid_revision: u64,
    mermaid_received: Option<mermaid::Updates>,
    prepared: Option<(u64, Rc<mermaid::PreparedDisplay>)>,
    reload_positions: Option<u64>,
    vcs_diff: vcs_diff::Comparison,
    markdown_view_revision: u64,
    drawn_markdown: Option<(u64, Rc<Layout<'static>>)>,
    source_scroll: Option<(u64, usize)>,
    drawn_cursor: Option<DrawnCursor>,
    editor_top: usize,
    edit_files: edit_files::EditFiles,
    pdf: pdf::Jobs,
    pdf_geometry: Result<PdfGeometry, PdfFailure>,
    pdf_normal_height: u16,
}

struct DrawnCursor {
    document: u64,
    epoch: u64,
    source: SourceSpan,
    position: Position,
}

#[derive(Default)]
struct InputQueue {
    input: Input,
    replay: VecDeque<KeyEvent>,
    resize_paste: Option<String>,
    undecided_key: Option<Instant>,
}

impl Session {
    #[cfg(test)]
    fn new(document: Document) -> Self {
        Self::with_images(document, ImageMode::Text, None)
    }

    #[cfg(test)]
    fn with_images(
        document: Document,
        image_mode: ImageMode,
        renderer: Option<crate::mermaid::Mermaid>,
    ) -> Self {
        Self::with_app(App::from_document(document), image_mode, renderer)
    }

    fn with_app(
        app: App,
        image_mode: ImageMode,
        renderer: Option<crate::mermaid::Mermaid>,
    ) -> Self {
        Self {
            app,
            clipboard: Box::new(clipboard::SystemClipboard::default()),
            copy_error: None,
            floats: Floats::default(),
            image_mode,
            renderer,
            mermaid_jobs: mermaid::Jobs::default(),
            mermaid_target: None,
            mermaid_revision: 0,
            mermaid_received: None,
            prepared: None,
            reload_positions: None,
            vcs_diff: vcs_diff::Comparison::default(),
            markdown_view_revision: 0,
            drawn_markdown: None,
            source_scroll: None,
            drawn_cursor: None,
            editor_top: 0,
            edit_files: edit_files::EditFiles::default(),
            pdf: pdf::Jobs::default(),
            pdf_geometry: pdf::geometry(80, image_mode),
            pdf_normal_height: 24,
        }
    }

    fn apply(&mut self, action: Action, rows: &impl ViewRows, text: &str) {
        if self.edit_files.ready() {
            return;
        }
        if action == Action::Submit && self.app.mode() == Mode::Command && !self.app.help_open() {
            if self.submit_command().is_some() {
                self.app.unknown_command();
            }
            return;
        }
        if action == Action::JumpBack && self.app.mode() == Mode::Normal && !self.app.help_open() {
            if self.app.check_document_departure().is_err() {
                return;
            }
            if let Err(notice) = self.enforce_confirmation() {
                self.app.set_notice(notice);
                return;
            }
        }
        if matches!(
            action,
            Action::StartInsert(_) | Action::DeleteSource | Action::UndoEdit
        ) && self.vcs_diff.accepting_saved_right()
        {
            self.app.refuse_read_only_edit();
            return;
        }
        if action == Action::CopyVisual {
            if self.app.mode() == Mode::Visual && !self.app.help_open() {
                self.copy_visual(rows);
            }
            return;
        }
        if self.app.document().as_pdf().is_some() && !self.app.help_open() {
            match (self.app.mode(), action) {
                (Mode::Search(direction), Action::Submit) => {
                    let input = self.app.finish_search_input();
                    self.pdf.start_search(&mut self.app, input, direction);
                    // The origin was the prompt viewport, but the jump uses the
                    // normal body height, even if results arrive before redraw.
                    self.app.reflow(rows, usize::from(self.pdf_normal_height));
                    return;
                }
                (Mode::Normal, Action::RepeatSearch { reverse }) => {
                    self.pdf
                        .repeat_search(&mut self.app, self.pdf_geometry, reverse);
                    return;
                }
                (
                    Mode::Normal,
                    Action::Move(_)
                    | Action::StartSearch(_)
                    | Action::StartCommand
                    | Action::JumpBack
                    | Action::Help
                    | Action::Cancel,
                ) => {
                    self.pdf.cancel_search(&mut self.app);
                }
                _ => {}
            }
        }
        if action == Action::JumpBack && self.body_uninterrupted() && self.pdf.restore(&self.app) {
            return;
        }
        if let Action::Move(motion) = action
            && self.pdf.move_pdf(&mut self.app, motion, self.pdf_geometry)
        {
            return;
        }
        let epoch = self.app.display_epoch();
        let revision = self.app.edit_revision();
        let mode = self.app.mode();
        let was_dirty = self.app.markdown_dirty();
        self.app.apply(action, rows, text);
        if !was_dirty && self.app.markdown_dirty() {
            // A navigation queued while clean must not publish after an edit,
            // even if the user later saves or undoes it before the worker returns.
            self.pdf.depart(self.app.document_id());
        }
        if self.app.edit_revision() != revision {
            // Closing a comparison can leave a managed ordinary frame. It
            // and any pending layout work still refer to the previous text.
            self.vcs_diff.retire();
            self.clear_markdown();
            self.drawn_cursor = None;
        }
        if mode != Mode::Insert && self.app.mode() == Mode::Insert {
            self.editor_top = 0;
            self.sync_mermaid_viewport(None);
        }
        if self.app.display_epoch() != epoch {
            self.clear_markdown();
            self.vcs_diff.depart(self.app.display_epoch());
        }
    }

    fn submit_command(&mut self) -> Option<(String, DocumentKind)> {
        match self.app.submit_command()? {
            CommandRequest::Lua(input) => Some((input, self.document_kind())),
            CommandRequest::File(command) => {
                self.run_builtin_file_command(command);
                None
            }
        }
    }

    fn shown_confirmation(&self) -> Option<ui::EditPrompt> {
        if self.app.help_open() {
            return None;
        }
        self.edit_files.visible_prompt(
            self.confirmation_target()?,
            self.app.mode(),
            self.app.markdown_dirty(),
        )
    }

    fn paste_text(&mut self, text: &str, rows: &impl ViewRows) -> bool {
        if self.app.help_open() || self.floats.active().is_some() || text.is_empty() {
            return false;
        }
        match self.app.mode() {
            Mode::Search(_) | Mode::Command => {
                // Prompt input is single-line. No pasted control character is an action.
                for ch in text.chars().filter(|ch| !ch.is_control()) {
                    self.app.apply(Action::Insert(ch), rows, "");
                }
                return true;
            }
            Mode::Insert => {}
            _ => return false,
        }
        let was_dirty = self.app.markdown_dirty();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            let action = match ch {
                '\r' | '\n' => {
                    if ch == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    Action::Submit
                }
                _ => Action::Insert(ch),
            };
            // Paste is source-only text, never a confirmation or a sequence of commands.
            self.app.apply(action, rows, "");
        }
        if !was_dirty && self.app.markdown_dirty() {
            self.pdf.depart(self.app.document_id());
        }
        true
    }

    fn copy_visual(&mut self, rows: &impl ViewRows) {
        let Some(markdown) = self.app.document().markdown() else {
            return;
        };
        let linewise = self.app.visual_line();
        let text = self.app.visual_source().map_or_else(String::new, |span| {
            let trailing_newline =
                linewise && markdown.text().as_bytes()[..span.end].ends_with(b"\n");
            rows.visual_copy_text(span, linewise, trailing_newline)
        });
        let result = if text.is_empty() {
            Err("コピーできる本文がありません".into())
        } else {
            self.clipboard.write_text(&text)
        };
        match result {
            Ok(()) => {
                if let Some(error) = self.copy_error.take() {
                    self.app.clear_notice_if(&error);
                }
                self.app.leave_visual();
            }
            Err(reason) => {
                self.copy_error = Some(reason.clone());
                self.app.set_notice(reason);
            }
        }
    }

    fn clear_markdown(&mut self) {
        self.mermaid_jobs.cancel();
        self.mermaid_target = None;
        self.mermaid_received = None;
        self.prepared = None;
        self.drawn_markdown = None;
    }

    fn archive_markdown(&mut self, id: u64) {
        let ordinary = self.drawn_markdown.take();
        if let Some(layout) = self
            .vcs_diff
            .frame()
            .map(|frame| &frame.layout)
            .or_else(|| {
                ordinary
                    .as_ref()
                    .filter(|(doc, _)| *doc == id)
                    .map(|(_, layout)| layout.as_ref())
            })
        {
            self.app
                .capture_history_source(id, |anchor| layout.source_at_anchor(anchor));
        }
        let staged = self.vcs_diff.staged_outcomes(id);
        self.vcs_diff.depart(self.app.display_epoch());
        let received = self.mermaid_received.take();
        let completed = self.mermaid_jobs.cancel_for_history();
        let target = self.mermaid_target.take();
        if let Some(resources) = Document::departing_markdown_resources(&mut self.app, id) {
            // Preserve the order: staging, received handoff, then worker queue.
            mermaid::archive_completed(
                resources,
                staged.filter(|outcomes| Some(outcomes.target) == target),
                received
                    .into_iter()
                    .chain(completed)
                    .filter(|updates| Some(updates.target) == target),
            );
        }
        self.prepared = None;
    }

    fn markdown_position(&self) -> MarkdownPosition {
        let layout = self
            .vcs_diff
            .frame()
            .map(|frame| &frame.layout)
            .or_else(|| {
                self.drawn_markdown
                    .as_ref()
                    .filter(|(doc, _)| *doc == self.app.document_id())
                    .map(|(_, layout)| layout.as_ref())
            });
        self.app
            .markdown_position(|anchor| layout.and_then(|layout| layout.source_at_anchor(anchor)))
    }

    fn toggle_markdown_view(&mut self) -> Result<(), String> {
        if self.app.document().markdown().is_none() {
            return Err("No Markdown document is displayed.".into());
        }
        if !self.body_uninterrupted() {
            return Err("Markdown view can only be toggled in the normal body view.".into());
        }
        if self.app.comparison().is_some() || self.vcs_diff.accepting_saved_right() {
            return Err("Close the Markdown comparison before toggling the view.".into());
        }
        self.app
            .switch_markdown_projection(self.markdown_position());
        self.markdown_view_revision += 1;
        self.vcs_diff.retire();
        self.clear_markdown();
        self.drawn_cursor = None;
        Ok(())
    }

    /// Selects the ordinary layout used by both rendering and input. A source
    /// frame never asks the formatted renderer for images or Mermaid work.
    fn markdown_layout(
        &self,
        display: Option<&mermaid::PreparedDisplay>,
        width: u16,
        mode: ImageMode,
    ) -> Option<Layout<'static>> {
        if self.app.showing_markdown_source() {
            let text = self.app.document().markdown()?.shared_text().clone();
            Some(Layout::from_source(text, width))
        } else {
            let display = display?;
            Some(Layout::prepare(
                &display.document,
                self.app.comparison().map(Arc::as_ref),
                width,
                &display.images,
                mode,
            ))
        }
    }

    fn sync_mermaid_viewport(&mut self, viewport: Option<mermaid::Viewport>) {
        let epoch = self.app.display_epoch();
        if self
            .mermaid_target
            .map(|target| (target.epoch, target.viewport))
            == viewport.map(|viewport| (epoch, viewport))
        {
            return;
        }
        self.mermaid_jobs.cancel();
        self.mermaid_target = None;
        self.mermaid_received = None;
        if let Some(viewport) = viewport
            && let Some((id, prepared)) = &self.prepared
            && *id == self.app.document_id()
            && prepared.watches_mermaid_viewport()
            && let Some(renderer) = &self.renderer
        {
            self.mermaid_revision += 1;
            let target = mermaid::Target {
                epoch,
                revision: self.mermaid_revision,
                viewport,
            };
            mermaid::queue(
                &mut self.app,
                prepared,
                renderer,
                &mut self.mermaid_jobs,
                target,
            );
            self.mermaid_target = Some(target);
        }
    }

    fn receive_mermaid(&mut self, updates: mermaid::Updates) {
        if Some(updates.target) == self.mermaid_target
            && updates.target.epoch == self.app.display_epoch()
            && self
                .prepared
                .as_ref()
                .is_some_and(|(id, _)| *id == self.app.document_id())
        {
            // Polling hands off at most once before building the next frame.
            debug_assert!(self.mermaid_received.is_none());
            self.mermaid_received = Some(updates);
        }
    }

    fn publish_mermaid_for_frame(&mut self, viewport: Option<mermaid::Viewport>) {
        let Some(updates) = self.mermaid_received.take() else {
            return;
        };
        if Some(updates.target) != self.mermaid_target
            || updates.target.epoch != self.app.display_epoch()
        {
            return;
        }
        if Some(updates.target.viewport) != viewport {
            // No slots, budget, positions or completed IDs have changed yet.
            // The next confirmed viewport can requeue all unpresented diagrams.
            self.sync_mermaid_viewport(None);
        } else if let Some((id, prepared)) = &mut self.prepared
            && *id == self.app.document_id()
            && let Some(prepared) = Rc::get_mut(prepared)
        {
            mermaid::publish(&mut self.app, prepared, updates);
        }
    }

    fn prepare_markdown_frame(
        &mut self,
        area: Size,
        mode: ImageMode,
        cell_size: CellSizeStatus,
    ) -> Rc<mermaid::PreparedDisplay> {
        let viewport = if cell_size == CellSizeStatus::Ready {
            mermaid::Viewport::new(area.width, mode)
        } else {
            None
        };
        self.publish_mermaid_for_frame(viewport);
        self.display()
    }

    fn display(&mut self) -> Rc<mermaid::PreparedDisplay> {
        let id = self.app.document_id();
        if let Some((current, prepared)) = &self.prepared
            && *current == id
        {
            return Rc::clone(prepared);
        }
        self.clear_markdown();
        let prepared = Rc::new(mermaid::prepare(
            &mut self.app,
            self.image_mode,
            self.renderer.is_some(),
        ));
        if self.reload_positions.take() == Some(id) {
            Document::refresh_reloaded_positions(&mut self.app, prepared.document.search_text());
        }
        self.prepared = Some((id, Rc::clone(&prepared)));
        prepared
    }

    fn draw(&mut self, frame: &mut ratatui::Frame<'_>, layout: &Layout<'_>, runtime: &Runtime) {
        self.draw_with_images(frame, layout, runtime, true);
    }

    fn draw_with_images(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        layout: &Layout<'_>,
        runtime: &Runtime,
        images_match: bool,
    ) {
        let area = frame.area();
        let body = ui::body_area(area, self.app.mode());
        if self.app.mode() == Mode::Insert {
            let scheme = runtime.colorscheme();
            self.drawn_cursor = None;
            ui::editor::draw(
                frame,
                &self.app,
                &mut self.editor_top,
                self.floats.active().is_some() || self.edit_files.modal(),
                &scheme,
            );
            if let Some(overlay) = runtime.overlay() {
                overlay.draw(frame, body, &scheme);
            }
            self.floats.draw(frame, body, &scheme);
            if let Some(prompt) = self.shown_confirmation() {
                ui::draw_edit_confirmation(frame, prompt, &scheme);
            }
            return;
        }
        self.app
            .project_markdown_position(layout, |byte| layout.anchor_for_source(byte));
        self.app.reflow(layout, usize::from(body.height));
        if let Some((id, line)) = self.source_scroll.take()
            && id == self.app.document_id()
            && let Some(row) = layout.row_for_source_line(line)
        {
            self.app.center_row(layout, row);
            self.app
                .place_line_cursor(layout.cursor_for_source_line(line));
        }
        let scheme = runtime.colorscheme();
        let float_active = self.floats.active().is_some() || self.edit_files.modal();
        self.drawn_cursor = ui::body_cursor(&self.app, body, layout, float_active)
            .zip(self.app.cursor_source())
            .map(|(position, source)| DrawnCursor {
                document: self.app.document_id(),
                epoch: self.app.display_epoch(),
                source,
                position: Position::new(position.x - area.x, position.y - area.y),
            });
        let overlay = runtime.overlay();
        let overlay_area = overlay.as_ref().map(|overlay| overlay.area(body));
        ui::draw_with_images(
            frame,
            &self.app,
            layout,
            float_active,
            overlay_area,
            &scheme,
            images_match,
        );
        if let Some(overlay) = overlay {
            overlay.draw(frame, body, &scheme);
        }
        self.floats.draw(frame, body, &scheme);
        if let Some(prompt) = self.shown_confirmation() {
            ui::draw_edit_confirmation(frame, prompt, &scheme);
        }
    }

    fn sync_pdf_layout(
        &mut self,
        size: Size,
        mode: ImageMode,
        active: &mut Option<pdf::PlacedPage>,
        retired: &mut Vec<u32>,
    ) {
        self.pdf_geometry = pdf::geometry(size.width, mode);
        self.pdf_normal_height = pdf::normal_body_height(size);
        let latest = self.pdf.placed(&self.app);
        if active
            .as_ref()
            .zip(latest.as_ref())
            .is_some_and(|(old, new)| Rc::ptr_eq(old, new))
        {
            return;
        }
        if let Some(old) = std::mem::replace(active, latest) {
            retired.extend(old.transmitted_ids());
        }
    }

    fn show_display_notice(&mut self, markdown: Option<&mermaid::PreparedDisplay>) {
        if self.app.mode() == Mode::Normal && self.app.notice().is_none() {
            if let Some(markdown) = markdown {
                mermaid::show_notice(&mut self.app, markdown);
            }
            if self.app.notice().is_none() && logging::take_failure_notice() {
                self.app.set_notice("ログを保存できません".into());
            }
        }
    }

    fn body_uninterrupted(&self) -> bool {
        self.app.mode() == Mode::Normal
            && !self.app.help_open()
            && self.floats.active().is_none()
            && !self.edit_files.modal()
    }

    fn document_kind(&self) -> DocumentKind {
        if self.app.document().as_pdf().is_some() {
            DocumentKind::Pdf
        } else {
            DocumentKind::Markdown
        }
    }

    fn restore_after_init_error(&mut self, error: &str) {
        self.close_vcs_diff();
        self.clear_markdown();
        self.source_scroll = None;
        self.pdf.reset();
        self.app.reset_to_initial_document();
        self.floats = Floats::default();
        self.show_lua_error(error);
    }

    fn show_lua_error(&mut self, error: &str) {
        let message = error.lines().next().unwrap_or_default();
        self.app.set_notice(message.replace(char::is_control, "�"));
    }
}

enum ReadDocumentError {
    Read(io::Error),
    Decode(FromUtf8Error),
}

pub fn read_document(path: &Path) -> io::Result<Document> {
    load_document(path).map_err(|error| {
        error.log(path, "startup");
        let label = path.to_string_lossy();
        let label = label.escape_debug();
        match error {
            ReadDocumentError::Read(error) => {
                io::Error::new(error.kind(), format!("cannot read {label}: {error}"))
            }
            ReadDocumentError::Decode(error) => io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{label} is not valid UTF-8: {error}"),
            ),
        }
    })
}

impl ReadDocumentError {
    fn log(&self, path: &Path, trigger: &'static str) {
        match self {
            Self::Read(error) => log_document_failure(
                path,
                trigger,
                "read",
                logging::io_reason(error),
                error.raw_os_error(),
            ),
            Self::Decode(_) => log_document_failure(path, trigger, "decode", "invalid_utf8", None),
        }
    }
}

pub(crate) fn log_document_failure(
    path: &Path,
    trigger: &'static str,
    stage: &'static str,
    reason: &'static str,
    os_code: Option<i32>,
) {
    let mut fields = serde_json::json!({
        "document":logging::basename(path), "trigger":trigger, "stage":stage, "reason":reason,
    });
    if let Some(code) = os_code {
        fields["os_code"] = code.into();
    }
    logging::emit(
        if trigger == "startup" {
            Level::Error
        } else {
            Level::Warn
        },
        "document.open_failed",
        fields,
    );
}

fn load_document(path: &Path) -> Result<Document, ReadDocumentError> {
    let bytes = fs::read(path).map_err(ReadDocumentError::Read)?;
    let markdown = String::from_utf8(bytes).map_err(ReadDocumentError::Decode)?;
    Ok(document_from_markdown(path, markdown))
}

fn document_from_markdown(path: &Path, markdown: String) -> Document {
    document_from_shared_markdown(path, Arc::new(markdown))
}

fn document_from_shared_markdown(path: &Path, markdown: Arc<String>) -> Document {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .replace(char::is_control, "�");
    let mut resources = TuiMarkdown.resources(&markdown);
    let links = std::mem::take(&mut resources.links)
        .into_iter()
        .map(|link| (link.label, link.target))
        .collect();
    Document::with_markdown_text(name, markdown, path.to_owned(), links).with_resources(resources)
}

fn require_regular_file(path: &Path) -> io::Result<()> {
    if fs::metadata(path)?.is_file() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target is not a regular file",
        ))
    }
}

impl Host for RefCell<Session> {
    fn leave_visual(&self, view: u64) -> Result<bool, String> {
        validate_view(view)?;
        let mut session = self.borrow_mut();
        session.enforce_confirmation()?;
        Ok(session.app.leave_visual())
    }

    fn cursor_position(&self, view: u64) -> Result<Option<Position>, String> {
        validate_view(view)?;
        let session = self.borrow();
        let app = &session.app;
        Ok(session
            .drawn_cursor
            .as_ref()
            .filter(|cursor| {
                cursor.document == app.document_id()
                    && cursor.epoch == app.display_epoch()
                    && Some(cursor.source) == app.cursor_source()
                    && matches!(app.mode(), Mode::Normal | Mode::Visual)
                    && !app.help_open()
                    && session.floats.active().is_none()
                    && !session.edit_files.modal()
            })
            .map(|cursor| cursor.position))
    }

    fn current_view(&self) -> Result<u64, String> {
        Ok(BODY_VIEW)
    }

    fn notify(&self, message: &str) {
        self.borrow_mut()
            .app
            .set_notice(message.replace(char::is_control, "�"));
    }

    fn document(&self, view: u64) -> Result<Option<DocumentInfo>, String> {
        validate_view(view)?;
        let session = self.borrow();
        Ok(Some(DocumentInfo {
            epoch: session.app.display_epoch(),
            kind: session.document_kind(),
        }))
    }

    fn document_path(&self, view: u64) -> Result<PathBuf, String> {
        validate_view(view)?;
        let session = self.borrow();
        let path = session.app.document_path();
        if path.as_os_str().is_empty() {
            return Err("document path is unavailable".into());
        }
        if path.is_absolute() {
            return Ok(path.to_owned());
        }
        let absolute = std::env::current_dir()
            .map_err(|error| format!("cannot determine working directory: {error}"))?
            .join(path);
        if absolute.is_absolute() {
            Ok(absolute)
        } else {
            // Windows drive-relative paths may refer to a different working directory.
            path::absolute(path)
                .map_err(|error| format!("cannot make document path absolute: {error}"))
        }
    }

    fn project_root(&self, view: u64, markers: &[String]) -> Result<PathBuf, String> {
        validate_view(view)?;
        files::project_root(self.borrow().app.document_path(), markers)
    }

    fn links(&self, view: u64) -> Result<Vec<LuaLink>, String> {
        validate_view(view)?;
        Ok(self
            .borrow()
            .app
            .links()
            .iter()
            .map(|link| LuaLink {
                id: link.id,
                label: link.label.clone(),
                target: link.target.clone(),
            })
            .collect())
    }

    fn resolve_link(&self, view: u64, id: u64) -> Result<PathBuf, String> {
        validate_view(view)?;
        let session = self.borrow();
        let path = session.app.resolve_link(id).inspect_err(|_| {
            log_document_failure(
                session.app.document_path(),
                "link",
                "resolve",
                "invalid_link",
                None,
            );
        })?;
        if path.is_absolute() {
            return Ok(path);
        }
        path::absolute(path).map_err(|error| {
            log_document_failure(
                session.app.document_path(),
                "link",
                "resolve",
                logging::io_reason(&error),
                error.raw_os_error(),
            );
            format!("cannot resolve link path: {error}")
        })
    }

    fn supports_pdf(&self) -> bool {
        self.borrow().pdf_geometry.is_ok()
    }

    fn pdf_zoom(&self, view: u64) -> Result<f64, String> {
        validate_view(view)?;
        let session = self.borrow();
        session
            .app
            .document()
            .as_pdf()
            .map(crate::app::PdfDocument::scale)
            .ok_or_else(|| "no PDF document is displayed".into())
    }

    fn set_pdf_zoom(&self, view: u64, scale: f64) -> Result<(), String> {
        validate_view(view)?;
        let Session {
            app,
            pdf,
            pdf_geometry,
            ..
        } = &mut *self.borrow_mut();
        pdf.set_zoom(app, *pdf_geometry, scale)
    }

    fn pan_pdf_x(&self, view: u64, columns: i64) -> Result<(), String> {
        validate_view(view)?;
        let Session {
            app,
            pdf,
            pdf_geometry,
            ..
        } = &mut *self.borrow_mut();
        pdf.pan_x(app, *pdf_geometry, columns)
    }

    fn open_file(&self, view: u64, path: &Path) -> Result<FileOpen, String> {
        validate_view(view)?;
        let mut session = self.borrow_mut();
        session.app.check_document_departure()?;
        session.enforce_confirmation()?;
        if !path.is_absolute() {
            log_document_failure(path, "open_file", "path", "relative_path", None);
            return Err("file path must be an absolute path".into());
        }
        if pdf_format::is_pdf(path) {
            if let Err(failure) = session.pdf_geometry {
                pdf::log_open_failure(path, "open_file", failure);
                return Err(failure.message.into());
            }
            let Session {
                pdf, app, floats, ..
            } = &mut *session;
            pdf.cancel_search(app);
            pdf.open(app, path, floats.active());
            return Ok(FileOpen::Pending);
        }
        require_regular_file(path).map_err(|error| {
            log_document_failure(
                path,
                "open_file",
                "metadata",
                logging::io_reason(&error),
                error.raw_os_error(),
            );
            format!("cannot read: {error}")
        })?;
        let document = load_document(path).map_err(|error| {
            error.log(path, "open_file");
            match error {
                ReadDocumentError::Read(error) => format!("cannot read: {error}"),
                ReadDocumentError::Decode(error) => format!("not valid UTF-8: {error}"),
            }
        })?;
        session.source_scroll = None;
        let Session { app, pdf, .. } = &mut *session;
        let id = app.document_id();
        pdf.cancel_search(app);
        app.open_document(document);
        session.archive_markdown(id);
        Ok(FileOpen::Opened)
    }

    fn scroll_to_line(&self, view: u64, line: i64) -> Result<(), String> {
        validate_view(view)?;
        let mut session = self.borrow_mut();
        session.enforce_confirmation()?;
        if session
            .app
            .document()
            .markdown()
            .is_some_and(|markdown| !markdown.text().is_empty())
        {
            let line = usize::try_from(line.max(1)).unwrap_or(usize::MAX);
            session.source_scroll = Some((session.app.document_id(), line - 1));
        }
        Ok(())
    }

    fn toggle_markdown_view(&self, view: u64) -> Result<(), String> {
        validate_view(view)?;
        self.borrow_mut().toggle_markdown_view()
    }

    fn open_vcs_diff(
        &self,
        view: u64,
        callback: Result<Option<VcsDiffCallback>, String>,
    ) -> Result<bool, String> {
        validate_view(view)?;
        self.borrow_mut().open_vcs_diff(callback)
    }

    fn close_vcs_diff(&self, view: u64) -> Result<(), String> {
        validate_view(view)?;
        let mut state = self.borrow_mut();
        state.enforce_confirmation()?;
        state.close_vcs_diff();
        Ok(())
    }

    fn step_vcs_diff(&self, view: u64, reverse: bool) -> Result<bool, String> {
        validate_view(view)?;
        let direction = if reverse {
            Direction::Backward
        } else {
            Direction::Forward
        };
        let mut state = self.borrow_mut();
        state.enforce_confirmation()?;
        Ok(state.vcs_diff.can_navigate() && state.app.step_comparison(direction))
    }

    fn open_float(&self, view: u64, options: FloatOptions) -> Result<u64, String> {
        validate_view(view)?;
        let mut state = self.borrow_mut();
        state.enforce_confirmation()?;
        let Session {
            app, floats, pdf, ..
        } = &mut *state;
        let float = floats.open(view, options)?;
        pdf.cancel_search(app);
        Ok(float)
    }

    fn update_float(&self, view: u64, float: u64, options: FloatOptions) -> Result<(), String> {
        self.borrow_mut().floats.update(view, float, options)
    }

    fn close_float(&self, view: u64, float: u64) -> Result<(), String> {
        self.borrow_mut().floats.close(view, float)
    }
}

fn validate_view(view: u64) -> Result<(), String> {
    if view == BODY_VIEW {
        Ok(())
    } else {
        Err("view is closed".into())
    }
}

pub fn start_pdf(path: PathBuf) -> io::Result<()> {
    if !cfg!(windows) {
        let failure = PdfFailure::platform();
        pdf::log_open_failure(&path, "startup", failure);
        return Err(failure.into());
    }
    pdf::Jobs::with_screen(|screen, input, jobs| {
        if let Some((app, jobs)) = pdf::startup(screen, input, path, jobs)? {
            run_app(screen, input, app, jobs)
        } else {
            Ok(())
        }
    })
}

pub fn run(document: Document) -> io::Result<()> {
    pdf::Jobs::with_screen(|screen, input, jobs| {
        run_app(screen, input, App::from_document(document), jobs)
    })
}

fn run_app(
    screen: &mut Screen,
    terminal_input: &mut terminal::Input,
    app: App,
    jobs: pdf::Jobs,
) -> io::Result<()> {
    let mode = terminal_input.image_mode();
    let size = terminal::check(screen.size(), "size", Some(mode), "exit")?;
    let mut initial = Session::with_app(
        app,
        mode,
        (mode != ImageMode::Text).then(crate::mermaid::Mermaid::default),
    );
    initial.pdf = jobs;
    initial.pdf_geometry = pdf::geometry(size.width, mode);
    initial.pdf_normal_height = pdf::normal_body_height(size);
    if initial.app.document().as_pdf().is_none() {
        drop(initial.display());
    }
    let session = Rc::new(RefCell::new(initial));
    if terminal_input.exit_requested() {
        return Ok(());
    }
    let (runtime, error) = Runtime::load(session.clone());
    if let Some(error) = error {
        session.borrow_mut().restore_after_init_error(&error);
    }

    let mut keys = InputQueue::default();
    let mut reload = watch::Reload::default();
    let mut previous_size = size;
    while !terminal_input.exit_requested() && !session.borrow().app.should_quit() {
        let now = Instant::now();
        // A result polled after the watcher gets its first frame before the next
        // reload or input round, so re-entrant Lua sees its matching layout.
        if !session.borrow().vcs_diff.awaiting_frame() {
            reload.poll(&mut session.borrow_mut(), now, keys.busy(now));
        }
        run_document(
            screen,
            terminal_input,
            &session,
            &runtime,
            &mut keys,
            &mut reload,
            &mut previous_size,
        )?;
    }
    Ok(())
}

fn run_document(
    screen: &mut Screen,
    terminal_input: &mut terminal::Input,
    session: &RefCell<Session>,
    runtime: &Runtime,
    keys: &mut InputQueue,
    reload: &mut watch::Reload,
    previous_size: &mut Size,
) -> io::Result<()> {
    let size = terminal::check(
        screen.size(),
        "size",
        Some(terminal_input.image_mode()),
        "exit",
    )?;
    let mut image_mode = terminal_input.image_mode();
    let mut width = size.width;
    let (
        document_id,
        epoch,
        edit_revision,
        view_revision,
        insert,
        markdown,
        formatted,
        wants_mermaid,
        comparison,
        owned,
    ) = {
        let mut state = session.borrow_mut();
        let insert = state.app.mode() == Mode::Insert;
        let markdown = state.app.document().as_pdf().is_none() && !insert;
        let formatted = markdown && !state.app.showing_markdown_source();
        let wants_mermaid = formatted && state.display().watches_mermaid_viewport();
        (
            state.app.document_id(),
            state.app.display_epoch(),
            state.app.edit_revision(),
            state.markdown_view_revision,
            insert,
            markdown,
            formatted,
            wants_mermaid,
            state.app.comparison().cloned(),
            state.vcs_diff.frame().cloned(),
        )
    };
    let work_width = |width| {
        if comparison.is_some() {
            ui::comparison_work_width(width)
        } else {
            width
        }
    };
    if wants_mermaid {
        observe_terminal_size(terminal_input, previous_size, size);
    }
    let viewport = wants_mermaid
        .then(|| confirmed_mermaid_viewport(terminal_input, work_width(width)))
        .flatten();
    session.borrow_mut().sync_mermaid_viewport(viewport);
    let mut viewport_changed = false;
    let mut mermaid_stale = |input: &mut terminal::Input, columns| {
        // Once the request lost its confirmed geometry, do not accept its handoff
        // even if the terminal reports the same dimensions again immediately.
        viewport_changed |=
            wants_mermaid && confirmed_mermaid_viewport(input, work_width(columns)) != viewport;
        viewport_changed
    };
    // Keep the rendered document alive for layout/input, but don't borrow it
    // until the actual frame (possibly autoresized) has checked the handoff.
    let prepared = OnceCell::new();
    let mut markdown_layout: Option<Rc<Layout<'static>>> = None;
    let mut pdf_layout: Option<pdf::PlacedPage> = None;
    let blank = Layout::empty_pdf();
    let mut updates = None;
    let departed = |state: &Session| {
        state.app.should_quit()
            || state.app.document_id() != document_id
            || state.app.display_epoch() != epoch
            || state.app.edit_revision() != edit_revision
            || state.markdown_view_revision != view_revision
            || (state.app.mode() == Mode::Insert) != insert
    };
    let presentation_changed = |state: &Session| match (&owned, state.vcs_diff.frame()) {
        (Some(old), Some(new)) => !Rc::ptr_eq(old, new),
        (None, None) => false,
        _ => true,
    };
    let result = (|| loop {
        if terminal_input.exit_requested() {
            return Ok(());
        }
        let size = terminal::check(screen.size(), "size", Some(image_mode), "exit")?;
        observe_terminal_size(terminal_input, previous_size, size);
        if mermaid_stale(terminal_input, size.width) {
            return Ok(());
        }
        let mode = terminal_input.image_mode();
        let mut drawn_size = Size::default();
        let mut more_tiles = false;
        let mut confirmation_drawn = false;
        draw_frame(screen, mode, |frame, retired| {
            let area = frame.area();
            drawn_size = area.as_size();
            let mut session = session.borrow_mut();
            let target = session.confirmation_target();
            let dirty = session.app.markdown_dirty();
            session.edit_files.invalidate_unless_current(target, dirty);
            confirmation_drawn = session
                .shown_confirmation()
                .is_some_and(|prompt| ui::confirmation_fits(area, prompt));
            if !confirmation_drawn {
                session.edit_files.hide();
            }
            retired.extend(session.vcs_diff.retired_images());
            let md = (formatted && owned.is_none()).then(|| {
                prepared.get_or_init(|| {
                    let cells = if session.mermaid_received.is_some() {
                        observe_terminal_size(terminal_input, previous_size, drawn_size);
                        terminal_input.confirmed_cell_size()
                    } else {
                        CellSizeStatus::Ready
                    };
                    session.prepare_markdown_frame(
                        Size::new(work_width(drawn_size.width), drawn_size.height),
                        mode,
                        cells,
                    )
                })
            });
            if width != area.width
                || image_mode != mode
                || (markdown_layout.is_none() && markdown && owned.is_none())
            {
                width = area.width;
                image_mode = mode;
                if let Some(layout) = &markdown_layout {
                    retired.extend(layout.transmitted_ids());
                }
                if markdown && owned.is_none() {
                    markdown_layout = session
                        .markdown_layout(md.map(Rc::as_ref), width, mode)
                        .map(Rc::new);
                }
            }
            session.drawn_markdown = markdown_layout
                .as_ref()
                .map(|layout| (document_id, layout.clone()));
            session.sync_pdf_layout(drawn_size, mode, &mut pdf_layout, retired);
            let layout = owned
                .as_ref()
                .map(|owned| &owned.layout)
                .or(markdown_layout.as_deref())
                .or_else(|| {
                    session.pdf_geometry.ok()?;
                    pdf_layout.as_deref()
                })
                .unwrap_or(&blank);
            let image_fit = owned.as_ref().is_none_or(|owned| {
                observe_terminal_size(terminal_input, previous_size, drawn_size);
                Some(owned.geometry) == markdown_geometry(terminal_input, area.width)
            });
            if owned.is_some() {
                let display = session
                    .prepared
                    .as_ref()
                    .map(|(_, display)| display.clone());
                session.show_display_notice(display.as_deref());
                session.draw_with_images(frame, layout, runtime, image_fit);
            } else {
                session.show_display_notice(md.map(Rc::as_ref));
                session.draw(frame, layout, runtime);
            }
            let body = ui::body_area(area, session.app.mode());
            more_tiles = !session.app.help_open()
                && session.floats.active().is_none()
                && !session.edit_files.modal()
                && layout.pdf_transfer_pending_with_overlay(
                    body,
                    session.app.top_row(),
                    session
                        .app
                        .document()
                        .as_pdf()
                        .map_or(0.5, crate::app::PdfDocument::center_x),
                    runtime.overlay().map(|overlay| overlay.area(body)),
                );
        })?;
        if terminal_input.exit_requested() {
            return Ok(());
        }
        // The frame can autoresize after the size read at the top of the loop.
        observe_terminal_size(terminal_input, previous_size, drawn_size);
        let awaiting_completion = session.borrow().vcs_diff.awaiting_frame();
        if awaiting_completion
            && !frame_stale(screen, terminal_input, previous_size, drawn_size, mode)?
            && owned.as_ref().is_none_or(|owned| {
                Some(owned.geometry) == markdown_geometry(terminal_input, drawn_size.width)
            })
            && deliver_vcs_diff(session, runtime)
        {
            // Lua can change the current document, comparison, or position.
            let state = session.borrow();
            if departed(&state) || presentation_changed(&state) {
                return Ok(());
            }
            continue;
        }
        if mermaid_stale(terminal_input, drawn_size.width)
            || (viewport.is_some() && session.borrow().mermaid_target.is_none())
        {
            return Ok(());
        }
        let layout = owned
            .as_ref()
            .map(|owned| &owned.layout)
            .or(markdown_layout.as_deref())
            .or(pdf_layout
                .as_deref()
                .filter(|_| session.borrow().pdf_geometry.is_ok()))
            .unwrap_or(&blank);
        let search_text = layout.body_search_text();
        loop {
            if terminal_input.exit_requested() {
                return Ok(());
            }
            let timeout = Duration::from_millis(if more_tiles { 8 } else { 100 });
            let (event, fresh) =
                keys.next_event(session, confirmation_drawn, timeout, |request| {
                    terminal_input.read_input(request)
                })?;
            if terminal_input.exit_requested() {
                return Ok(());
            }
            let resized = frame_stale(
                screen,
                terminal_input,
                previous_size,
                drawn_size,
                image_mode,
            )?;
            let stale_mermaid = mermaid_stale(terminal_input, previous_size.width);
            if resized || stale_mermaid {
                if let Some(event) = event {
                    keys.requeue(event);
                }
                if stale_mermaid {
                    return Ok(());
                }
                break;
            }
            let before = session.borrow().body_uninterrupted();
            let redraw = keys.dispatch_event(event, fresh, session, runtime, layout, search_text);
            if terminal_input.exit_requested() || session.borrow().app.should_quit() {
                return Ok(());
            }
            let process_redraw = runtime.poll_processes();
            let now = Instant::now();
            let net_redraw = poll_net(session, runtime, now, before);
            let frame_outdated = {
                let state = session.borrow();
                departed(&state) || presentation_changed(&state)
            };
            if frame_outdated {
                return Ok(());
            }
            // A resize can occur during dispatch (including a Lua callback). Check
            // again before publishing any asynchronous completion.
            let resized = frame_stale(
                screen,
                terminal_input,
                previous_size,
                drawn_size,
                image_mode,
            )?;
            if mermaid_stale(terminal_input, previous_size.width) {
                return Ok(());
            }
            let pdf_redraw = !resized && {
                let cell_size = if session.borrow().pdf.needs_cell_size_check() {
                    terminal_input.confirmed_cell_size()
                } else {
                    CellSizeStatus::Ready
                };
                poll_pdf_with_cell_size(session, runtime, cell_size)
            };
            let mut resized_after_watch = resized;
            let (reload_redraw, installed) = poll_markdown_handoff(
                &mut session.borrow_mut(),
                reload,
                now,
                keys.busy(now),
                |state| {
                    if !resized && (owned.is_some() || state.vcs_diff.accepting_saved_right()) {
                        // A read may span a resize. Validate again after
                        // reading and before committing the prepared frame.
                        resized_after_watch = frame_stale(
                            screen,
                            terminal_input,
                            previous_size,
                            drawn_size,
                            image_mode,
                        )?;
                        if !resized_after_watch {
                            return Ok(markdown_geometry(terminal_input, previous_size.width));
                        }
                    }
                    Ok(None)
                },
            )?;
            if departed(&session.borrow()) || (installed && presentation_changed(&session.borrow()))
            {
                // The next frame uses the matching prepared right and navigation.
                return Ok(());
            }
            if installed && deliver_vcs_diff(session, runtime) {
                // A failed opening may leave the frame entirely unchanged.
                // Deliver from that already drawn frame without reflowing it.
                let state = session.borrow();
                if departed(&state) || presentation_changed(&state) {
                    return Ok(());
                }
                break;
            }
            if !resized_after_watch
                && viewport.is_some()
                && session.borrow().mermaid_received.is_none()
            {
                updates = session.borrow_mut().mermaid_jobs.poll();
                if updates.is_some() {
                    return Ok(());
                }
            }
            if redraw
                || reload_redraw
                || net_redraw
                || process_redraw
                || pdf_redraw
                || resized_after_watch
                || more_tiles
                || session.borrow().app.comparison_move_pending()
            {
                break;
            }
        }
    })();
    let result = result.and(terminal::check(
        terminal::delete_images(
            markdown_layout
                .as_deref()
                .or(pdf_layout.as_deref())
                .into_iter()
                .flat_map(Layout::transmitted_ids),
        ),
        "delete_images",
        Some(image_mode),
        "exit",
    ));
    drop(markdown_layout);
    drop(prepared);
    // Cleanup/output can also span a resize. Do not retain handoffs from a
    // snapshot that is already obsolete. Publication still waits for a frame.
    let result = if updates.is_some() && result.is_ok() && !terminal_input.exit_requested() {
        terminal::check(screen.size(), "size", Some(image_mode), "exit").map(|size| {
            observe_terminal_size(terminal_input, previous_size, size);
            mermaid_stale(terminal_input, size.width);
        })
    } else {
        result
    };
    let mut state = session.borrow_mut();
    let stopped = terminal_input.exit_requested() || result.is_err() || state.app.should_quit();
    if stopped || departed(&state) {
        if stopped
            || state.app.document_id() != document_id
            || state.app.display_epoch() != epoch
            || state.app.edit_revision() != edit_revision
            || (state.app.mode() == Mode::Insert) != insert
        {
            state.pdf.depart(document_id);
        }
        // Same-activation replacement already retired the old display. Do
        // not clear the document and resources prepared for the next frame.
        if stopped || state.app.display_epoch() != epoch {
            if state.app.display_epoch() == epoch || stopped {
                state.clear_markdown();
            }
            let current_epoch = state.app.display_epoch();
            state.vcs_diff.depart(current_epoch);
        }
    } else if viewport_changed {
        state.sync_mermaid_viewport(None);
    } else if let Some(updates) = updates {
        state.receive_mermaid(updates);
    }
    if stopped {
        state.vcs_diff.retire();
        let retired = state.vcs_diff.retired_images();
        result.and(terminal::check(
            terminal::delete_images(retired),
            "delete_images",
            Some(image_mode),
            "exit",
        ))
    } else {
        result
    }
}

fn markdown_geometry(input: &mut terminal::Input, width: u16) -> Option<vcs_diff::Geometry> {
    if width == 0 {
        return None;
    }
    let mode = input.image_mode();
    // While a newer Kitty cell size is outstanding, retain the old layout.
    // If confirmation times out, use the terminal's existing cached geometry.
    (mode == ImageMode::Text || input.confirmed_cell_size() != CellSizeStatus::Pending)
        .then_some(vcs_diff::Geometry { width, mode })
}

fn poll_markdown_handoff(
    state: &mut Session,
    reload: &mut watch::Reload,
    now: Instant,
    input_busy: bool,
    geometry: impl FnOnce(&Session) -> io::Result<Option<vcs_diff::Geometry>>,
) -> io::Result<(bool, bool)> {
    let redraw = reload.poll(state, now, input_busy);
    // A modal body will not consume a watch signal yet. Its last accepted
    // text can still finish opening without changing that mode or its input.
    let reading = reload.waiting_for_read()
        && state.app.mode() == Mode::Normal
        && !state.app.help_open()
        && !state.app.markdown_dirty();
    let installed = geometry(state)?
        .is_some_and(|geometry| state.advance_vcs_diff(geometry, !input_busy && !reading));
    Ok((redraw, installed))
}

#[cfg(test)]
fn markdown_frame_layout<'a>(
    prepared: &'a mermaid::PreparedDisplay,
    comparison: Option<&'a DiffSnapshot>,
    width: u16,
    mode: ImageMode,
) -> Layout<'a> {
    if let Some(comparison) = comparison {
        Layout::with_shared_comparison(
            comparison,
            &prepared.document,
            width,
            &prepared.images,
            mode,
        )
    } else {
        Layout::with_shared_images(&prepared.document, width, &prepared.images, mode)
    }
}

fn confirmed_mermaid_viewport(
    input: &mut terminal::Input,
    width: u16,
) -> Option<mermaid::Viewport> {
    let viewport = mermaid::Viewport::new(width, input.image_mode())?;
    (input.confirmed_cell_size() == CellSizeStatus::Ready).then_some(viewport)
}

fn observe_terminal_size(input: &mut terminal::Input, previous_size: &mut Size, size: Size) {
    if std::mem::replace(previous_size, size) != size {
        input.refresh_cell_size();
    }
}

fn frame_stale(
    screen: &Screen,
    input: &mut terminal::Input,
    previous_size: &mut Size,
    drawn_size: Size,
    drawn_mode: ImageMode,
) -> io::Result<bool> {
    let size = terminal::check(screen.size(), "size", Some(input.image_mode()), "exit")?;
    observe_terminal_size(input, previous_size, size);
    Ok(size != drawn_size || input.image_mode() != drawn_mode)
}

fn draw_frame(
    screen: &mut Screen,
    mode: ImageMode,
    draw: impl FnOnce(&mut ratatui::Frame<'_>, &mut Vec<u32>),
) -> io::Result<()> {
    let mut retired = Vec::new();
    let result = terminal::check(
        screen.draw(|frame| draw(frame, &mut retired)),
        "draw",
        Some(mode),
        "exit",
    );
    result.and(terminal::check(
        terminal::delete_images(retired),
        "delete_images",
        Some(mode),
        "exit",
    ))
}

#[cfg(test)]
fn poll_pdf(session: &RefCell<Session>, runtime: &Runtime) -> bool {
    poll_pdf_with_cell_size(session, runtime, CellSizeStatus::Ready)
}

fn poll_pdf_with_cell_size(
    session: &RefCell<Session>,
    runtime: &Runtime,
    cell_size: CellSizeStatus,
) -> bool {
    let update = {
        let mut state = session.borrow_mut();
        if state.app.markdown_dirty() || state.edit_files.modal() {
            let id = state.app.document_id();
            state.pdf.depart(id);
            return false;
        }
        let Session {
            pdf,
            app,
            floats,
            pdf_geometry,
            pdf_normal_height,
            ..
        } = &mut *state;
        let id = app.document_id();
        let update = pdf.poll(app, floats, *pdf_geometry, *pdf_normal_height, cell_size);
        if app.document_id() != id {
            // Markdown history must re-read images even if a PDF was the only intervening view.
            state.archive_markdown(id);
            state.source_scroll = None;
        }
        update
    };
    if let Some((view, float)) = update.close_float {
        let closed = session.close_float(view, float);
        debug_assert!(
            closed.is_ok(),
            "only the active float can complete an open request"
        );
        runtime.forget_float(float);
    }
    update.redraw
}

fn poll_net(session: &RefCell<Session>, runtime: &Runtime, now: Instant, before: bool) -> bool {
    runtime.poll_net(now, || {
        let session = session.borrow();
        before && !session.app.should_quit() && session.body_uninterrupted()
    })
}

fn deliver_vcs_diff(session: &RefCell<Session>, runtime: &Runtime) -> bool {
    let completion = {
        let mut state = session.borrow_mut();
        let epoch = state.app.display_epoch();
        state.vcs_diff.after_frame(epoch)
    };
    if let Some((callback, result)) = completion {
        runtime.complete_vcs_diff(callback, result);
        true
    } else {
        false
    }
}

impl InputQueue {
    #[cfg(test)]
    fn pop_replayed(&mut self) -> Option<KeyEvent> {
        self.replay.pop_front()
    }

    fn requeue(&mut self, event: Event) {
        match event {
            Event::Key(key) => self.replay.push_front(key),
            Event::Paste(text) => self.resize_paste = Some(text),
            _ => {}
        }
    }

    fn next_event(
        &mut self,
        session: &RefCell<Session>,
        confirmation_drawn: bool,
        timeout: Duration,
        mut read: impl FnMut(InputRead) -> io::Result<BufferedInput>,
    ) -> io::Result<(Option<Event>, bool)> {
        if let Some(event) = self
            .resize_paste
            .take()
            .map(Event::Paste)
            .or_else(|| self.replay.pop_front().map(Event::Key))
        {
            return Ok((Some(event), false));
        }
        let needs_boundary = {
            let state = session.borrow();
            confirmation_drawn && !state.edit_files.ready() && state.shown_confirmation().is_some()
        };
        let mut fresh = true;
        if needs_boundary {
            // Only an empty terminal queue *after* drawing can arm the question.
            // Work already read by either queue still belongs to the preceding mode.
            match read(InputRead::Buffered)? {
                BufferedInput::Event(event) => return Ok((Some(event), false)),
                BufferedInput::Pending => fresh = false,
                BufferedInput::Empty if self.busy(Instant::now()) => fresh = false,
                BufferedInput::Empty => {
                    self.input.reset();
                    self.undecided_key = None;
                    session.borrow_mut().edit_files.after_drawing_and_draining();
                }
            }
        }
        Ok((
            match read(InputRead::Wait(timeout))? {
                BufferedInput::Event(event) => Some(event),
                _ => None,
            },
            fresh,
        ))
    }

    fn busy(&self, now: Instant) -> bool {
        // Let an ambiguous key sequence resolve before replacing the displayed document.
        // Pure prefixes have no input deadline and can survive a reload.
        self.resize_paste.is_some()
            || !self.replay.is_empty()
            || self
                .undecided_key
                .is_some_and(|key| now.duration_since(key) < Duration::from_millis(350))
    }

    #[cfg(test)]
    fn dispatch(
        &mut self,
        key: Option<KeyEvent>,
        session: &RefCell<Session>,
        runtime: &Runtime,
        rows: &impl ViewRows,
        search_text: &str,
    ) -> bool {
        self.dispatch_event(
            key.map(Event::Key),
            true,
            session,
            runtime,
            rows,
            search_text,
        )
    }

    fn dispatch_event(
        &mut self,
        event: Option<Event>,
        fresh: bool,
        session: &RefCell<Session>,
        runtime: &Runtime,
        rows: &impl ViewRows,
        search_text: &str,
    ) -> bool {
        let key = match event {
            Some(Event::Key(key)) => Some(key),
            Some(Event::Paste(text)) => return session.borrow_mut().paste_text(&text, rows),
            _ => None,
        };
        if session.borrow().edit_files.ready() {
            return fresh
                && key.is_some_and(|key| session.borrow_mut().handle_file_confirmation(key));
        }
        let active_float = session.borrow().floats.active();
        if let Some((view, float)) = active_float {
            self.input.reset();
            self.undecided_key = None;
            let Some(key) = key else { return false };
            if is_escape(key) {
                close_active_float(session, runtime);
            } else if let Some(key) = plugin_key(key) {
                if let Err(error) = runtime.run_float_key(view, float, key) {
                    recover_lua_error(session, runtime, &error);
                }
            } else {
                return false;
            }
            return true;
        }

        if key.is_some_and(is_escape) {
            let mut state = session.borrow_mut();
            if state.body_uninterrupted() && state.pdf.search_pending() {
                self.input.reset();
                self.undecided_key = None;
                state.apply(Action::Cancel, rows, search_text);
                return true;
            }
        }

        let dispatch = if let Some(key) = key {
            let app = &session.borrow().app;
            self.input.dispatch_body(
                key,
                app.mode(),
                app.help_open(),
                app.document().markdown().is_some(),
                &runtime.keymap(),
            )
        } else {
            self.input.expire()
        };
        let Some(dispatch) = dispatch else {
            if key.is_some_and(|key| key.kind == KeyEventKind::Press) {
                self.undecided_key = Some(Instant::now());
            }
            return false;
        };
        self.undecided_key = None;
        for key in dispatch.replay.into_iter().rev() {
            self.replay.push_front(key);
        }
        match dispatch.action {
            InputAction::Builtin(Action::Submit) => {
                let command = {
                    let mut state = session.borrow_mut();
                    if state.app.mode() != Mode::Command || state.app.help_open() {
                        state.apply(Action::Submit, rows, search_text);
                        return true;
                    }
                    state.submit_command()
                };
                if let Some((input, kind)) = command {
                    match runtime.run_command(input.trim(), kind) {
                        Ok(true) => {}
                        Ok(false) => session.borrow_mut().app.unknown_command(),
                        Err(error) => recover_lua_error(session, runtime, &error),
                    }
                }
            }
            InputAction::Builtin(action) => {
                session.borrow_mut().apply(action, rows, search_text);
            }
            InputAction::Lua(mapping) => {
                if let Err(error) = runtime.run_mapping(mapping) {
                    recover_lua_error(session, runtime, &error);
                }
            }
            InputAction::VisualLua(mapping) => {
                let range = {
                    let state = session.borrow();
                    state
                        .app
                        .visual_source()
                        .zip(state.app.document().markdown())
                        .map(|(span, markdown)| markdown.source_coordinates(span))
                };
                if let Some(range) = range
                    && let Err(error) = session
                        .document_path(BODY_VIEW)
                        .and_then(|path| runtime.run_visual_mapping(mapping, &path, range))
                {
                    recover_lua_error(session, runtime, &error);
                }
            }
        }
        true
    }
}

fn close_active_float(session: &RefCell<Session>, runtime: &Runtime) {
    let active_float = session.borrow().floats.active();
    if let Some((view, float)) = active_float {
        let closed = session.close_float(view, float);
        debug_assert!(closed.is_ok(), "the active float must be closable");
        runtime.forget_float(float);
    }
}

fn recover_lua_error(session: &RefCell<Session>, runtime: &Runtime, error: &str) {
    close_active_float(session, runtime);
    session.borrow_mut().show_lua_error(error);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::{
        env,
        error::Error,
        sync::atomic::{AtomicUsize, Ordering},
    };

    mod lua_commands;
    mod markdown_edit;
    mod process_fixture;
    mod vcs_diff;
    mod visual_copy;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> io::Result<Self> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let next = NEXT.fetch_add(1, Ordering::Relaxed);
                let path =
                    env::temp_dir().join(format!("tvi-session-{}-{next}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Ok(Self(path)),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
        }

        fn init(&self, source: &str) -> io::Result<PathBuf> {
            let path = self.0.join("init.lua");
            fs::write(&path, source)?;
            Ok(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn overlay_keeps_network_delivery_and_watched_reload_enabled() -> Result<(), Box<dyn Error>> {
        use std::{
            io::Write as _,
            net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
            thread,
        };

        let scratch = Scratch::new()?;
        let path = scratch.0.join("watch.md");
        fs::write(&path, "old")?;
        let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = reserved.local_addr()?;
        let init = scratch.init(&format!(
            r#"
            tvi.ui.open_overlay({{ lines = {{ "non-modal" }} }})
            assert(tvi.net.listen_local({}, function(line)
                tvi.ui.notify("received " .. line)
            end))
        "#,
            address.port()
        ))?;
        drop(reserved);
        let session = Rc::new(RefCell::new(Session::new(read_document(&path)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let mut reload = watch::Reload::default();
        assert!(!reload.poll(&mut session.borrow_mut(), Instant::now(), false));
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        stream.write_all(b"line\n")?;
        stream.shutdown(Shutdown::Write)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !poll_net(&session, &runtime, Instant::now(), true) {
            if Instant::now() >= deadline {
                return Err("network delivery was not observed".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(session.borrow().app.notice(), Some("received line"));
        fs::write(path, "new")?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            reload.poll(&mut session.borrow_mut(), Instant::now(), false);
            if session
                .borrow()
                .app
                .document()
                .markdown()
                .is_some_and(|doc| doc.text() == "new")
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err("watched reload was not observed".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(runtime.overlay().is_some());
        assert_eq!(session.borrow().app.mode(), Mode::Normal);
        Ok(())
    }

    #[test]
    fn lua_leave_visual_changes_only_selection_and_preserves_the_cursor()
    -> Result<(), Box<dyn Error>> {
        use KeyCode::{Char, Esc, F, Right};
        use ratatui::{Terminal, backend::TestBackend};

        let scratch = Scratch::new()?;
        let path = scratch.0.join("document.md");
        fs::write(&path, "あいう\n")?;
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            for _, mode in ipairs({ "normal", "command", "search" }) do
                tvi.keymap.set(mode, "<F7>", function()
                    assert(view:leave_visual() == false)
                    tvi.ui.notify("unchanged")
                end)
            end
            tvi.keymap.set("visual", "<F7>", function()
                view:open_float({
                    lines = {"selection"},
                    on_key = function(_, key)
                        if key.name == "Enter" then
                            assert(view:leave_visual() == true)
                            assert(view:leave_visual() == false)
                            tvi.ui.notify("left")
                        end
                    end,
                })
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&path)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let display = session.borrow_mut().display();
        let layout = Layout::at_width(&display.document, 30);
        let mut terminal = Terminal::new(TestBackend::new(30, 6))?;
        terminal.draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))?;
        let mut keys = InputQueue::default();
        let mut send = |code| {
            assert!(keys.dispatch(
                Some(KeyEvent::new(code, KeyModifiers::NONE)),
                &session,
                &runtime,
                &layout,
                display.document.search_text(),
            ));
        };
        send(F(7));
        assert_eq!(session.borrow().app.notice(), Some("unchanged"));
        for prefix in [':', '/'] {
            send(Char(prefix));
            send(Char('x'));
            let mode = session.borrow().app.mode();
            send(F(7));
            assert_eq!(session.borrow().app.mode(), mode);
            assert_eq!(session.borrow().app.prompt(), "x");
            assert_eq!(session.borrow().app.notice(), Some("unchanged"));
            send(Esc);
        }
        for visual_key in ['v', 'V'] {
            send(Char(visual_key));
            send(Right);
            assert_eq!(session.borrow().app.mode(), Mode::Visual);
            assert_eq!(session.borrow().app.visual_line(), visual_key == 'V');
            let cursor = session.borrow().app.cursor_source();
            assert!(cursor.is_some());
            send(F(7));
            send(KeyCode::Enter);
            assert_eq!(session.borrow().app.notice(), Some("left"));
            assert_eq!(session.borrow().app.mode(), Mode::Normal);
            assert_eq!(session.borrow().app.cursor_source(), cursor);
            assert!(session.borrow().app.visual_source().is_none());
            assert!(session.borrow().floats.active().is_some());
            send(Esc);
        }
        Ok(())
    }

    #[test]
    fn managed_stdout_preserves_search_input_and_visual_selection() -> Result<(), Box<dyn Error>> {
        use KeyCode::{Char, Enter, Esc, F, Right, Tab};
        use ratatui::{Terminal, backend::TestBackend};
        use std::thread;

        let scratch = Scratch::new()?;
        let program = process_fixture::compile(&scratch.0)?;
        fs::write(scratch.0.join("cwd-marker"), "correct cwd")?;
        let doc = scratch.0.join("document.md");
        fs::write(&doc, "太字x\n")?;
        let init = scratch.init(&format!(
            r#"
            local output = ""
            local child = assert(tvi.process.spawn([=[{}]=], {{
                cwd = [=[{}]=],
                args = {{ "echo", [=[日本語 a "quoted" & |]=] }},
                on_stdout = function(bytes)
                    output = output .. bytes
                    if output == "ready\0" then
                        tvi.ui.notify("child ready")
                    elseif output == "ready\0ping" then
                        tvi.ui.notify("child echoed ping")
                    end
                end,
                on_exit = function(result)
                    assert(result.code == 7 and not result.terminated)
                    tvi.ui.notify("child exited")
                end,
            }}))
            tvi.keymap.set("visual", "<F7>", function()
                tvi.ui.current_view():open_float({{
                    lines = {{ "Send to child" }},
                    on_key = function(_, key)
                        if key.name == "Enter" then
                            assert(child:write("ping"))
                        elseif key.name == "Tab" then
                            child:close_stdin()
                        end
                    end,
                }})
            end)
        "#,
            program.display(),
            scratch.0.display()
        ))?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&doc)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let display = session.borrow_mut().display();
        let layout = Layout::at_width(&display.document, 30);
        let mut terminal = Terminal::new(TestBackend::new(30, 6))?;
        terminal.draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))?;
        let mut keys = InputQueue::default();
        let mut send = |key| {
            assert!(keys.dispatch(
                Some(KeyEvent::new(key, KeyModifiers::NONE)),
                &session,
                &runtime,
                &layout,
                display.document.search_text(),
            ));
        };
        let await_notice = |expected: &str| -> Result<(), Box<dyn Error>> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                runtime.poll_processes();
                {
                    let session = session.borrow();
                    let notice = session.app.notice();
                    if notice == Some(expected) {
                        return Ok(());
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("expected notice {expected:?}, got {notice:?}").into());
                    }
                }
                thread::sleep(Duration::from_millis(5));
            }
        };

        send(Char('/'));
        send(Char('太'));
        await_notice("child ready")?;
        assert_eq!(
            session.borrow().app.mode(),
            Mode::Search(crate::app::Direction::Forward)
        );
        assert_eq!(session.borrow().app.prompt(), "太");
        send(Char('字'));
        assert_eq!(session.borrow().app.prompt(), "太字");
        send(Esc);

        send(Char('v'));
        send(Right);
        let selection = session.borrow().app.visual_source();
        assert!(selection.is_some());
        send(F(7));
        let active_float = session
            .borrow()
            .floats
            .active()
            .ok_or("float did not open")?;
        send(Enter);
        await_notice("child echoed ping")?;
        assert_eq!(session.borrow().app.mode(), Mode::Visual);
        assert_eq!(session.borrow().app.visual_source(), selection);
        assert_eq!(session.borrow().floats.active(), Some(active_float));

        send(Tab);
        await_notice("child exited")?;
        Ok(())
    }

    #[test]
    fn lua_init_error_stops_an_already_running_managed_tree() -> Result<(), Box<dyn Error>> {
        use std::thread;

        let scratch = Scratch::new()?;
        let program = process_fixture::compile(&scratch.0)?;
        let doc = scratch.0.join("init-error.md");
        fs::write(&doc, "initial")?;
        let ready = scratch.0.join("descendant.ready");
        let init = scratch.init(&format!(
            r#"
            local child = assert(tvi.process.spawn([=[{}]=], {{
              cwd = [=[{}]=], args = {{ "tree" }},
            }}))
            -- Fixture only: do not fail init until the tree has started.
            local deadline = os.clock() + 3
            repeat
                local file = io.open([=[{}]=], "r")
                if file then
                    file:close()
                    error("intentional init failure")
                end
            until os.clock() > deadline
            error("fixture did not start")
        "#,
            program.display(),
            scratch.0.display(),
            ready.display()
        ))?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&doc)?)));
        let (_fallback, diagnostic) = Runtime::load_from(session, Some(init));
        assert!(diagnostic.is_some_and(|message| message.contains("intentional init failure")));
        assert!(ready.is_file());
        let deadline = Instant::now() + Duration::from_secs(3);
        for name in ["root.lock", "descendant.lock"] {
            let file = fs::File::open(scratch.0.join(name))?;
            loop {
                match file.try_lock() {
                    Ok(()) => break,
                    Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    #[test]
    fn visual_lua_observes_source_order_and_the_drawn_cursor() -> Result<(), Box<dyn Error>> {
        use KeyCode::{Char, Down, Esc, F, Left, Right, Up};
        use ratatui::{
            Terminal,
            backend::{Backend, TestBackend},
            style::Modifier,
        };
        use std::cell::Cell;

        let scratch = Scratch::new()?;
        let path = scratch.0.join("visual.md");
        let empty = scratch.0.join("empty.md");
        fs::write(&path, "**太字**x\r\n\r\nnext\r\n\r\nlast")?;
        fs::write(&empty, "")?;
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            local function cursor()
                local p = view:cursor_position()
                return p and string.format("%d,%d", p.row, p.col) or "hidden"
            end
            tvi.keymap.set("visual", "yy", function(path, r)
                assert(path == assert(view:document():path()))
                tvi.ui.notify(string.format("%d:%d-%d:%d @ %s",
                    r.start_line, r.start_col, r.end_line, r.end_col, cursor()))
            end)
            for _, mode in ipairs({"normal", "command", "search"}) do
                tvi.keymap.set(mode, "<F2>", function(...)
                    assert(select('#', ...) == 0)
                    tvi.ui.notify(cursor())
                end)
            end
            tvi.keymap.set("visual", "<F3>", function()
                view:open_float({
                    lines = {"overlay"},
                    on_key = function()
                        assert(view:cursor_position() == nil)
                        tvi.ui.notify("float")
                    end,
                })
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&path)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let width = Cell::new(4);
        let mut terminal = Terminal::new(TestBackend::new(width.get(), 3))?;
        let mut keys = InputQueue::default();
        let mut send = |code| {
            let prepared = session.borrow_mut().display();
            let layout = Layout::at_width(&prepared.document, width.get());
            keys.dispatch(
                Some(KeyEvent::new(code, KeyModifiers::NONE)),
                &session,
                &runtime,
                &layout,
                prepared.document.search_text(),
            )
        };
        let draw = |terminal: &mut Terminal<TestBackend>| -> Result<(), std::convert::Infallible> {
            let prepared = session.borrow_mut().display();
            let layout = Layout::at_width(&prepared.document, width.get());
            terminal.draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))?;
            Ok(())
        };
        let expect_notice =
            |expected: &str| assert_eq!(session.borrow().app.notice(), Some(expected));
        let verify = |send: &mut dyn FnMut(KeyCode) -> bool, expected: &str| {
            assert!(!send(Char('y')));
            assert!(send(Char('y')));
            expect_notice(expected);
            assert_eq!(session.borrow().app.mode(), Mode::Visual);
        };

        draw(&mut terminal)?;
        assert!(send(F(2)));
        expect_notice("1,1");
        assert!(!send(Char('y')));
        assert!(!send(Char('y')));
        expect_notice("1,1");
        for prompt in [':', '/'] {
            assert!(send(Char(prompt)));
            assert!(send(Char('y')));
            assert!(send(Char('y')));
            assert!(send(F(2)));
            expect_notice("hidden");
            assert_eq!(session.borrow().app.prompt(), "yy");
            assert!(send(Esc));
        }
        assert!(send(Char('v')));
        draw(&mut terminal)?;
        verify(&mut send, "1:3-1:6 @ 1,1");
        assert_eq!(terminal.backend().buffer()[(0, 2)].symbol(), "V");
        assert!(
            terminal.backend().buffer()[(0, 0)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(send(Right));
        draw(&mut terminal)?;
        assert_eq!(
            terminal.backend_mut().get_cursor_position()?,
            Position::new(2, 0)
        );
        verify(&mut send, "1:3-1:9 @ 1,3");
        assert!(send(Char('l')));
        draw(&mut terminal)?;
        verify(&mut send, "1:3-1:12 @ 2,1");
        width.set(8);
        terminal.backend_mut().resize(width.get(), 3);
        draw(&mut terminal)?;
        verify(&mut send, "1:3-1:12 @ 1,5");
        width.set(4);
        terminal.backend_mut().resize(width.get(), 3);
        draw(&mut terminal)?;
        assert!(send(Down));
        draw(&mut terminal)?;
        assert_eq!(session.borrow().app.top_row(), 2);
        assert_eq!(
            terminal.backend_mut().get_cursor_position()?,
            Position::new(0, 1)
        );
        verify(&mut send, "1:3-3:2 @ 2,1");
        assert!(send(Esc));
        draw(&mut terminal)?;
        assert_eq!(session.borrow().app.mode(), Mode::Normal);
        assert!(session.borrow().app.visual_source().is_none());
        assert!(send(F(2)));
        expect_notice("2,1");

        assert!(send(Char('v')));
        assert!(send(Up));
        assert!(send(Left));
        assert!(send(Char('h')));
        draw(&mut terminal)?;
        verify(&mut send, "1:3-3:2 @ 1,1");
        assert!(send(F(3)));
        draw(&mut terminal)?;
        assert!(send(Char('y')));
        expect_notice("float");
        assert!(send(Esc));
        draw(&mut terminal)?;
        verify(&mut send, "1:3-3:2 @ 1,1");

        assert!(matches!(
            session.open_file(BODY_VIEW, &empty)?,
            FileOpen::Opened
        ));
        assert!(session.cursor_position(BODY_VIEW)?.is_none());
        draw(&mut terminal)?;
        assert!(send(Char('v')));
        assert_eq!(session.borrow().app.mode(), Mode::Normal);
        assert!(session.borrow().app.visual_source().is_none());
        assert!(send(F(2)));
        expect_notice("hidden");
        Ok(())
    }

    #[test]
    fn visual_line_keeps_source_range_across_resize_and_reports_exact_lua_endpoints()
    -> Result<(), Box<dyn Error>> {
        use KeyCode::{Char, Down, Esc, F, Up};
        use ratatui::{
            Terminal,
            backend::{Backend, TestBackend},
            style::Modifier,
        };

        let scratch = Scratch::new()?;
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            tvi.keymap.set("visual", "<F2>", function(path, range)
                assert(path == assert(view:document():path()))
                tvi.ui.notify(string.format("%d:%d-%d:%d",
                    range.start_line, range.start_col, range.end_line, range.end_col))
            end)
        "#,
        )?;

        for (i, (newline, eof, expected_last)) in [
            ("\n", "\n", "1:1-4:1"),
            ("\r\n", "\r\n", "1:1-4:1"),
            ("\n", "", "1:1-3:5"),
        ]
        .into_iter()
        .enumerate()
        {
            let path = scratch.0.join(format!("line-{i}.md"));
            fs::write(&path, format!("**太字熟語**x{newline}{newline}last{eof}"))?;
            let session = Rc::new(RefCell::new(Session::new(read_document(&path)?)));
            let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init.clone()));
            assert_eq!(diagnostic, None);
            let mut terminal = Terminal::new(TestBackend::new(8, 6))?;
            let mut keys = InputQueue::default();
            let mut send = |width, code| {
                let prepared = session.borrow_mut().display();
                let layout = Layout::at_width(&prepared.document, width);
                let modifiers = if code == Char('V') {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                };
                assert!(keys.dispatch(
                    Some(KeyEvent::new(code, modifiers)),
                    &session,
                    &runtime,
                    &layout,
                    prepared.document.search_text(),
                ));
            };
            let draw = |terminal: &mut Terminal<TestBackend>, width| {
                let prepared = session.borrow_mut().display();
                let layout = Layout::at_width(&prepared.document, width);
                terminal.draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))?;
                Ok::<_, std::convert::Infallible>(())
            };
            let expect_range = |expected| assert_eq!(session.borrow().app.notice(), Some(expected));

            draw(&mut terminal, 8)?;
            send(8, Char('V'));
            send(8, Char('$'));
            draw(&mut terminal, 8)?;
            let status = (0..6)
                .map(|x| terminal.backend().buffer()[(x, 5)].symbol())
                .collect::<String>();
            assert_eq!(status, "V-LINE");
            assert_eq!(
                terminal.backend_mut().get_cursor_position()?,
                Position::new(6, 0)
            );
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(0, 1)].symbol(), "x");
            assert!(buffer[(0, 1)].modifier.contains(Modifier::REVERSED));
            assert!(!buffer[(1, 1)].modifier.contains(Modifier::REVERSED));
            send(8, F(2));
            expect_range("1:1-2:1");
            send(8, Char('^'));
            draw(&mut terminal, 8)?;
            assert_eq!(
                terminal.backend_mut().get_cursor_position()?,
                Position::new(0, 0)
            );

            terminal.backend_mut().resize(20, 6);
            draw(&mut terminal, 20)?;
            send(20, F(2));
            expect_range("1:1-2:1");

            send(20, Down);
            send(20, F(2));
            expect_range(expected_last);
            send(20, Up);
            send(20, F(2));
            expect_range("1:1-2:1");
            send(20, Char('j'));
            draw(&mut terminal, 20)?;
            let moving_cursor = terminal.backend_mut().get_cursor_position()?;
            send(20, Esc);
            draw(&mut terminal, 20)?;
            assert_eq!(terminal.backend_mut().get_cursor_position()?, moving_cursor);
            assert_eq!(session.borrow().app.mode(), Mode::Normal);
            assert!(session.borrow().app.visual_source().is_none());
        }

        Ok(())
    }

    #[test]
    fn legacy_cursor_keys_keep_the_first_cell_of_an_expanded_tab() -> Result<(), Box<dyn Error>> {
        use KeyCode::{Char, F};
        use ratatui::{
            Terminal,
            backend::{Backend, TestBackend},
        };

        let scratch = Scratch::new()?;
        let path = scratch.0.join("tabs.md");
        fs::write(&path, "`a\tz`\n\n012345\n\n`a\t`")?;
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            tvi.keymap.set("normal", "<F2>", function()
                local p = assert(view:cursor_position())
                tvi.ui.notify(string.format("%d,%d", p.row, p.col))
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&path)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let prepared = session.borrow_mut().display();
        let layout = Layout::at_width(&prepared.document, 20);
        let mut terminal = Terminal::new(TestBackend::new(20, 7))?;
        let mut keys = InputQueue::default();
        let mut send = |code| {
            assert!(keys.dispatch(
                Some(KeyEvent::new(code, KeyModifiers::NONE)),
                &session,
                &runtime,
                &layout,
                prepared.document.search_text(),
            ));
        };
        let draw = |terminal: &mut Terminal<TestBackend>| {
            terminal.draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))?;
            Ok::<_, std::convert::Infallible>(())
        };
        draw(&mut terminal)?;
        for (sequence, row, notice) in [("llh", 0, "1,2"), ("j", 2, "3,2"), ("G", 4, "5,2")] {
            for ch in sequence.chars() {
                send(Char(ch));
            }
            draw(&mut terminal)?;
            assert_eq!(
                terminal.backend_mut().get_cursor_position()?,
                Position::new(1, row),
                "{sequence}",
            );
            send(F(2));
            assert_eq!(session.borrow().app.notice(), Some(notice), "{sequence}");
        }
        Ok(())
    }

    #[test]
    fn lua_document_path_preserves_relative_startup_spelling_and_tracks_document_switches()
    -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new()?;
        let next = scratch.0.join("next.md");
        fs::write(&next, "Next")?;
        let relative = Path::new("./docs/index.md");
        let absolute = env::current_dir()?.join(relative);
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            tvi.keymap.set('normal', '<F2>', function()
                tvi.ui.notify(assert(view:document():path()))
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(relative)?)));
        let (runtime, error) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(error, None);
        let mut keys = InputQueue::default();
        let mut show_path = || {
            keys.dispatch(
                Some(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)),
                &session,
                &runtime,
                &[],
                "",
            )
        };
        assert!(show_path());
        assert_eq!(session.borrow().app.notice(), absolute.to_str());
        session.open_file(BODY_VIEW, &next)?;
        assert!(show_path());
        assert_eq!(session.borrow().app.notice(), next.to_str());
        session.borrow_mut().app.apply(Action::JumpBack, &[], "");
        assert!(show_path());
        assert_eq!(session.borrow().app.notice(), absolute.to_str());
        Ok(())
    }

    #[test]
    fn lua_document_handle_does_not_revive_on_history_restore_or_reopen()
    -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new()?;
        let source = scratch.0.join("first.md");
        let second = scratch.0.join("second.md");
        fs::write(&source, "[Next](second.md)")?;
        fs::write(&second, "")?;
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            local original = view:document()
            local source = assert(original:path())
            local link = original:links()[1].id

            local function assert_stale(doc)
                for _, result in ipairs({
                    table.pack(doc:path()),
                    table.pack(doc:project_root()),
                    table.pack(doc:resolve_link(link)),
                }) do
                    assert(result[1] == nil and result[2] == "document is no longer displayed")
                end
                for _, method in ipairs({doc.type, doc.links, doc.scroll_to_line}) do
                    local ok, err = pcall(method, doc, 1)
                    assert(not ok and tostring(err):find("document is no longer displayed", 1, true))
                end
            end

            tvi.keymap.set("normal", "<F2>", function()
                assert_stale(original)
                assert(view:document():path())
            end)
            tvi.keymap.set("normal", "<F3>", function()
                local restored = view:document()
                assert(restored:path() == source)
                assert(restored:resolve_link(restored:links()[1].id))
                assert(view:open_file(source))
                assert_stale(restored)
                assert(view:document():path() == source)
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        session.open_file(BODY_VIEW, &second)?;
        runtime.run_mapping(1)?;
        session.borrow_mut().app.apply(Action::JumpBack, &[], "");
        runtime.run_mapping(1)?;
        runtime.run_mapping(2)?;
        Ok(())
    }

    fn start_follow(
        scratch: &Scratch,
        source: &Path,
        session: &Rc<RefCell<Session>>,
    ) -> Result<(Runtime, impl Fn(usize) -> io::Result<()> + use<>), Box<dyn Error>> {
        use std::{
            io::Write,
            net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
        };

        let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = reserved.local_addr()?;
        let init = scratch.init(&format!(
            r#"
            os.getenv = function(name)
                if name == 'HERDR_TAB_ID' then return 'w1:t1' end
                if name == 'TVI_FOLLOW_PORT' then return '{}' end
            end
            local follow = (function()
                {}
            end)()
            assert(follow.start())
        "#,
            address.port(),
            include_str!("../plugins/follow.lua")
        ))?;
        drop(reserved);
        let (runtime, error) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(error, None);
        let source = source.to_path_buf();
        let send = move |line: usize| -> io::Result<()> {
            let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
            stream.set_write_timeout(Some(Duration::from_secs(1)))?;
            writeln!(stream, "w1:t1\t{line}\t{}", source.display())?;
            stream.shutdown(Shutdown::Write)
        };
        Ok((runtime, send))
    }

    fn wait_for_follow_redraw(session: &RefCell<Session>, runtime: &Runtime) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while !poll_net(session, runtime, Instant::now(), true) {
            assert!(Instant::now() < deadline, "follow did not request a redraw");
            std::thread::yield_now();
        }
    }

    #[test]
    fn follow_scrolls_on_an_idle_poll_but_discards_modal_frames() -> Result<(), Box<dyn Error>> {
        use crate::app::Direction;
        use ratatui::{Terminal, backend::TestBackend};

        let scratch = Scratch::new()?;
        let source = scratch.0.join("source.md");
        let markup: String = (1..=30).map(|i| format!("item {i}\n\n")).collect();
        fs::write(&source, &markup)?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));
        let (runtime, send) = start_follow(&scratch, &source, &session)?;
        let id = session.borrow().app.document_id();
        let prepared = session.borrow_mut().display();
        let layout = Layout::at_width(&prepared.document, 30);
        let draw = |terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))
                .map(|_| ())
        };
        let mut terminal = Terminal::new(TestBackend::new(30, 10))?;
        draw(&mut terminal)?;
        for action in [
            Action::StartCommand,
            Action::StartSearch(Direction::Forward),
            Action::Help,
        ] {
            session.borrow_mut().app.apply(action, &layout, "");
            assert!(!session.borrow().body_uninterrupted());
            send(29)?;
            assert!(!poll_net(&session, &runtime, Instant::now(), false));
            session.borrow_mut().app.apply(Action::Cancel, &layout, "");
        }
        let float = session.open_float(BODY_VIEW, FloatOptions::default())?;
        assert!(!session.borrow().body_uninterrupted());
        send(29)?;
        // Escape dismisses the float before the tick, but must not deliver its backlog.
        session.close_float(BODY_VIEW, float)?;
        assert!(!poll_net(&session, &runtime, Instant::now(), false));
        assert!(!poll_net(&session, &runtime, Instant::now(), true));
        draw(&mut terminal)?;
        assert_eq!(session.borrow().app.top_row(), 0);

        send(20)?;
        wait_for_follow_redraw(&session, &runtime);
        draw(&mut terminal)?;
        assert!(session.borrow().app.top_row() > 0);
        assert_eq!(session.borrow().app.document_id(), id);
        assert!(session.borrow().app.search_query().is_empty());
        session
            .borrow_mut()
            .app
            .apply(Action::JumpBack, &layout, "");
        assert_eq!(session.borrow().app.document_id(), id);
        Ok(())
    }

    #[test]
    fn follow_centers_different_rows_of_a_mermaid_image() -> Result<(), Box<dyn Error>> {
        use ratatui::{Terminal, backend::TestBackend};

        let scratch = Scratch::new()?;
        let source = scratch.0.join("diagram.md");
        // Leave enough rows on either side for both positions to be centered.
        let padding = "Paragraph\n\n".repeat(12);
        let markup = format!("{padding}```mermaid\nflowchart TD\n A --> B\n```\n\n{padding}");
        fs::write(&source, &markup)?;
        let opening = padding.lines().count() + 1;
        let closing = opening + 3;
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));
        let (runtime, send) = start_follow(&scratch, &source, &session)?;
        let document = TuiMarkdown.render_with_diagrams(
            &markup,
            30,
            &TuiMarkdown.resources(&markup),
            &[(0, Some(0))],
        );
        let images = [Some(image::DynamicImage::new_rgb8(10, 140))];
        let layout = Layout::with_images(
            &document,
            30,
            &images,
            ImageMode::Kitty {
                cell_width: 10,
                cell_height: 20,
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(30, 10))?;
        let mut draw = || {
            terminal
                .draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))
                .map(|_| ())
        };
        draw()?;
        send(opening)?;
        wait_for_follow_redraw(&session, &runtime);
        draw()?;
        let first_top = session.borrow().app.top_row();
        assert!(first_top > 0, "following the opening fence did not scroll");

        send(closing)?;
        wait_for_follow_redraw(&session, &runtime);
        draw()?;
        assert_eq!(session.borrow().app.top_row(), first_top + 6);
        Ok(())
    }

    #[test]
    fn lua_scroll_centers_the_new_document_and_keeps_the_float_and_search()
    -> Result<(), Box<dyn Error>> {
        use KeyCode::{Char, Enter, Esc, F};
        use ratatui::{Terminal, backend::TestBackend};

        let scratch = Scratch::new()?;
        let source = scratch.0.join("source.md");
        let markup: String = (0..20).map(|i| format!("item {i}\r\n\r\n")).collect();
        fs::write(&source, &markup)?;
        fs::write(scratch.0.join("next.md"), &markup)?;
        fs::write(scratch.0.join("later.md"), &markup)?;
        fs::write(scratch.0.join("empty.md"), "")?;
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            local root = assert(view:document():project_root({ root_markers = {} }))
            local sep = root:find("\\", 1, true) and "\\" or "/"
            tvi.keymap.set("normal", "<F2>", function()
                assert(view:open_file(root .. sep .. "next.md"))
                local doc = view:document()
                doc:scroll_to_line(math.mininteger)
                doc:scroll_to_line(21)
                assert(not pcall(doc.scroll_to_line, doc, "5"))
            end)
            tvi.keymap.set("normal", "<F3>", function()
                local doc = view:document()
                assert(not pcall(doc.scroll_to_line, doc, 2.0))
                view:open_float({
                    lines = {"body scroll test"},
                    on_key = function(_, key)
                        doc:scroll_to_line(key.text == "b" and math.maxinteger or math.mininteger)
                    end,
                })
            end)
            tvi.keymap.set("normal", "<F4>", function()
                view:document():scroll_to_line(21)
                assert(view:open_file(root .. sep .. "empty.md"))
                view:document():scroll_to_line(500)
                assert(view:open_file(root .. sep .. "later.md"))
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let mut terminal = Terminal::new(TestBackend::new(30, 10))?;
        let mut keys = InputQueue::default();
        let mut send = |code| {
            let prepared = session.borrow_mut().display();
            let layout = Layout::at_width(&prepared.document, 30);
            assert!(keys.dispatch(
                Some(KeyEvent::new(code, KeyModifiers::NONE)),
                &session,
                &runtime,
                &layout,
                prepared.document.search_text(),
            ));
        };
        let draw =
            |terminal: &mut Terminal<TestBackend>| -> Result<usize, std::convert::Infallible> {
                let prepared = session.borrow_mut().display();
                let layout = Layout::at_width(&prepared.document, 30);
                terminal.draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))?;
                Ok(session.borrow().app.top_row())
            };

        send(F(2));
        assert!(
            session.borrow().app.document_path().ends_with("next.md"),
            "{:?}",
            session.borrow().app.notice()
        );
        assert_eq!(draw(&mut terminal)?, 16);
        assert_eq!(
            session.cursor_position(BODY_VIEW)?,
            Some(Position::new(0, 4))
        );
        terminal.backend_mut().resize(30, 8);
        assert_eq!(draw(&mut terminal)?, 16);
        terminal.backend_mut().resize(30, 10);

        for code in "/item 10".chars().map(Char).chain([Enter]) {
            send(code);
        }
        let before = draw(&mut terminal)?;
        let selected = session.borrow().app.search_selection();
        assert!(selected.is_some());
        send(F(3));
        assert_eq!(draw(&mut terminal)?, before);
        let float = session.borrow().floats.active();
        assert!(float.is_some());
        send(Char('b'));
        assert_eq!(draw(&mut terminal)?, 30);
        send(Char('a'));
        assert_eq!(draw(&mut terminal)?, 0);
        assert_eq!(session.borrow().floats.active(), float);
        assert_eq!(session.borrow().app.search_selection(), selected);
        send(Esc);
        send(F(4));
        assert!(session.borrow().app.document_path().ends_with("later.md"));
        assert_eq!(draw(&mut terminal)?, 0);
        assert_eq!(
            session.cursor_position(BODY_VIEW)?,
            Some(Position::new(0, 0))
        );
        Ok(())
    }

    #[test]
    fn colorscheme_changes_on_redraw_without_resetting_search_prompt_or_float()
    -> Result<(), Box<dyn Error>> {
        use KeyCode::{Char, Enter, Esc, F};
        use ratatui::{
            Terminal,
            backend::TestBackend,
            style::{Color, Modifier},
        };

        let scratch = Scratch::new()?;
        let source = scratch.0.join("source.md");
        fs::write(
            &source,
            (0..20).map(|i| format!("row {i}\n\n")).collect::<String>(),
        )?;
        let init = scratch.init(
            r#"
            tvi.colorscheme.set({ ["document.normal"] = { bg = "red" } })
            local view = tvi.ui.current_view()
            tvi.keymap.set("search", "<F2>", function()
                view:open_float({
                    title = "title", header = "head", lines = {"focus"}, focus_line = 1,
                    on_key = function()
                        tvi.colorscheme.set({
                            ["ui.status"] = { fg = "cyan", reverse = false },
                            ["ui.prompt"] = { bg = "magenta" },
                            ["float.normal"] = { bg = "blue", reverse = false },
                            ["float.border"] = { fg = "yellow" },
                        })
                        tvi.ui.notify("ready")
                    end,
                })
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let prepared = session.borrow_mut().display();
        let layout = Layout::at_width(&prepared.document, 30);
        let mut terminal = Terminal::new(TestBackend::new(30, 10))?;
        let mut keys = InputQueue::default();
        let mut send = |code| {
            assert!(keys.dispatch(
                Some(KeyEvent::new(code, KeyModifiers::NONE)),
                &session,
                &runtime,
                &layout,
                prepared.document.search_text(),
            ));
        };
        let mut draw = || {
            terminal.draw(|frame| session.borrow_mut().draw(frame, &layout, &runtime))?;
            Ok::<_, std::convert::Infallible>(terminal.backend().buffer().clone())
        };

        assert_eq!(draw()?[(29, 0)].bg, Color::Red);
        for code in "/row 15"
            .chars()
            .map(Char)
            .chain([Enter, Char('/'), Char('x'), F(2)])
        {
            send(code);
        }
        let before = draw()?;
        let (handle, top, selected) = {
            let session = session.borrow();
            (
                session.floats.active(),
                session.app.top_row(),
                session.app.search_selection(),
            )
        };
        assert!(top > 0 && selected.is_some());
        assert_eq!(before[(12, 4)].symbol(), "f");
        assert!(before[(12, 4)].modifier.contains(Modifier::REVERSED));

        send(Char('c'));
        let after = draw()?;
        assert_eq!(after[(12, 2)].symbol(), "t");
        assert_eq!(after[(12, 2)].fg, Color::Yellow);
        assert_eq!(after[(12, 3)].bg, Color::Blue);
        assert!(after[(12, 3)].modifier.contains(Modifier::BOLD));
        assert_eq!(after[(12, 4)].symbol(), "f");
        assert_eq!(after[(12, 4)].bg, Color::Blue);
        assert!(!after[(12, 4)].modifier.contains(Modifier::REVERSED));
        assert_eq!(after[(29, 0)].bg, Color::Reset);
        assert_eq!(after[(0, 8)].fg, Color::Cyan);
        assert!(!after[(0, 8)].modifier.contains(Modifier::REVERSED));
        assert_eq!(after[(1, 9)].symbol(), "x");
        assert_eq!(after[(29, 9)].bg, Color::Magenta);
        assert_eq!(session.borrow().floats.active(), handle);
        assert_eq!(session.borrow().app.top_row(), top);
        assert_eq!(session.borrow().app.search_selection(), selected);
        assert_eq!(session.borrow().app.notice(), Some("ready"));
        send(Esc);
        assert_eq!(session.borrow().app.prompt(), "x");
        Ok(())
    }

    #[test]
    fn lua_notify_changes_only_notice_and_user_ff_overrides_default() -> Result<(), Box<dyn Error>>
    {
        let scratch = Scratch::new()?;
        let source = scratch.0.join("source.md");
        fs::write(&source, "# Source")?;
        let init = scratch.init(
            r#"
            local view = tvi.ui.current_view()
            local doc = view:document()
            local root, err = doc:project_root({ root_markers = {} })
            assert(root and err == nil)
            local invalid, reason = doc:project_root({ root_markers = { "../bad" } })
            assert(invalid == nil and reason)
            tvi.keymap.set("normal", "ff", function()
                tvi.ui.notify("sample notice")
            end)
        "#,
        )?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));
        let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(diagnostic, None);
        let id = session.borrow().app.document_id();
        let mut keys = InputQueue::default();
        let f = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE);
        assert!(!keys.dispatch(Some(f), &session, &runtime, &[], ""));
        assert!(keys.dispatch(Some(f), &session, &runtime, &[], ""));
        let session = session.borrow();
        assert_eq!(session.app.notice(), Some("sample notice"));
        assert_eq!(session.app.mode(), Mode::Normal);
        assert_eq!(session.app.document_id(), id);
        assert_eq!(session.floats.active(), None);
        Ok(())
    }

    #[test]
    fn local_images_follow_document_jumps_without_becoming_links() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new()?;
        let docs = scratch.0.join("docs");
        fs::create_dir(&docs)?;
        let pixels = image::RgbImage::from_pixel(30, 60, image::Rgb([250, 0, 0]));
        pixels.save_with_format(scratch.0.join("first.data"), image::ImageFormat::Png)?;
        let pixels = image::RgbImage::from_pixel(30, 60, image::Rgb([0, 0, 250]));
        pixels.save_with_format(docs.join("second.data"), image::ImageFormat::Jpeg)?;
        fs::write(docs.join("broken.png"), b"not a PNG")?;
        fs::create_dir(docs.join("directory.png"))?;
        let root = scratch.0.join("root.md");
        fs::write(&root, "[Next](docs/next.md)\n\n![same](first.data)")?;
        fs::write(
            docs.join("next.md"),
            "![same](../first.data)\n\n![same](second.data)\n\n![same](broken.png)\n\n![same](directory.png)\n\n![same](missing.png)",
        )?;
        let session = RefCell::new(Session::new(read_document(&root)?));
        let read = || {
            let session = session.borrow();
            let app = &session.app;
            images::load(
                app.document_path(),
                &app.markdown_resources().images,
                &mut images::Budget::default(),
            )
        };
        assert_eq!(
            read().iter().map(Option::is_some).collect::<Vec<_>>(),
            [true]
        );
        let links = session.links(BODY_VIEW)?;
        assert_eq!(links.len(), 1);
        let path = session.resolve_link(BODY_VIEW, links[0].id)?;
        session.open_file(BODY_VIEW, &path)?;
        assert!(session.links(BODY_VIEW)?.is_empty());
        let loaded = read();
        assert_eq!(
            loaded.iter().map(Option::is_some).collect::<Vec<_>>(),
            [true, true, false, false, false]
        );
        let png = loaded[0].as_ref().ok_or("PNG missing")?.to_rgb8();
        let jpeg = loaded[1].as_ref().ok_or("JPEG missing")?.to_rgb8();
        assert_eq!(png.get_pixel(0, 0).0, [250, 0, 0]);
        assert!(jpeg.get_pixel(0, 0).0[2] > 240);
        session.borrow_mut().app.apply(Action::JumpBack, &[], "");
        assert_eq!(session.links(BODY_VIEW)?[0].id, links[0].id);
        assert_eq!(read().len(), 1);
        Ok(())
    }

    #[test]
    fn resolve_link_returns_an_absolute_path_without_requiring_the_target()
    -> Result<(), Box<dyn Error>> {
        let session = RefCell::new(Session::new(Document::new(
            "source.md".into(),
            "[Missing](missing.md)".into(),
            PathBuf::from("docs/source.md"),
            vec![("Missing".into(), "missing.md".into())],
        )));
        let id = session.links(BODY_VIEW)?[0].id;
        assert_eq!(
            session.resolve_link(BODY_VIEW, id)?,
            env::current_dir()?.join("docs").join("missing.md")
        );
        assert_eq!(session.borrow().app.name(), "source.md");
        Ok(())
    }

    #[test]
    fn open_file_failures_leave_the_original_document_and_history() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new()?;
        let invalid = scratch.0.join("invalid.md");
        let directory = scratch.0.join("directory.md");
        fs::write(&invalid, [0xff])?;
        fs::create_dir(&directory)?;
        let source = scratch.0.join("source.md");
        let next = scratch.0.join("next.md");
        fs::write(&source, "# Source")?;
        fs::write(&next, "# Next")?;
        let session = RefCell::new(Session::new(read_document(&source)?));
        let initial_id = session.borrow().app.document_id();
        session.open_file(BODY_VIEW, &next)?;
        assert_eq!(session.borrow().app.document_path(), next);
        let next_id = session.borrow().app.document_id();
        for (path, expected) in [
            (invalid.as_path(), "not valid UTF-8"),
            (directory.as_path(), "not a regular file"),
            (Path::new("relative.md"), "must be an absolute path"),
        ] {
            assert!(matches!(
                session.open_file(BODY_VIEW, path),
                Err(reason) if reason.contains(expected)
            ));
            assert_eq!(session.borrow().app.document_id(), next_id);
        }
        session.borrow_mut().app.apply(Action::JumpBack, &[], "");
        assert_eq!(session.borrow().app.document_id(), initial_id);
        Ok(())
    }

    #[test]
    fn failed_init_restores_the_original_document_after_opening_a_link()
    -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new()?;
        let docs = scratch.0.join("docs");
        fs::create_dir(&docs)?;
        fs::write(scratch.0.join("next.md"), "Next document")?;
        let source = docs.join("source.md");
        fs::write(&source, "[Next](../next.md)")?;
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));
        let initial_id = session.borrow().app.document_id();
        let link = session.links(BODY_VIEW)?[0].id;
        let init = scratch.init(
            r#"
local view = tvi.ui.current_view()
local doc = view:document()
local id = doc:links()[1].id
local target = assert(doc:resolve_link(id))
assert(view:open_file(target))
local path, err = doc:resolve_link(id)
assert(path == nil and err == "document is no longer displayed")
error("startup failed")
"#,
        )?;
        let (_runtime, error) = Runtime::load_from(session.clone(), Some(init));
        let error = error.ok_or("the config should have failed")?;
        assert!(error.contains("startup failed"), "{error}");
        let mut session = session.borrow_mut();
        assert_eq!(session.app.name(), "next.md");
        session.restore_after_init_error(&error);
        assert_eq!(session.app.document_id(), initial_id);
        assert_eq!(session.app.links()[0].id, link);
        assert!(session.app.notice().is_some_and(|notice| {
            notice.contains("init.lua") && notice.contains("startup failed")
        }));
        session.app.apply(Action::JumpBack, &[], "");
        assert_eq!(session.app.document_id(), initial_id);
        Ok(())
    }

    #[test]
    fn document_image_and_config_events_use_only_safe_fields() -> Result<(), Box<dyn Error>> {
        use serde_json::Value;

        let scratch = Scratch::new()?;
        let docs = scratch.0.join("private-directory");
        fs::create_dir(&docs)?;
        let source = docs.join("source.md");
        fs::write(
            &source,
            "[Missing](missing.md)\n\n![private-caption](private-target.png)",
        )?;
        let logs = scratch.0.join("logs");
        let session = Rc::new(RefCell::new(Session::new(read_document(&source)?)));

        logging::capture_for_test(&logs, || -> io::Result<()> {
            let init = scratch.0.join("init.lua");
            let (_, error) = Runtime::load_from(session.clone(), Some(init.clone()));
            assert!(error.is_none());
            assert!(!logs.exists());
            let id = session.borrow().app.links()[0].id;
            let path = session
                .resolve_link(BODY_VIEW, id)
                .map_err(io::Error::other)?;
            assert!(session.open_file(BODY_VIEW, &path).is_err());
            assert_eq!(session.borrow().app.name(), "source.md");

            let session_ref = session.borrow();
            let app = &session_ref.app;
            let images = images::load(
                app.document_path(),
                &app.markdown_resources().images,
                &mut images::Budget::default(),
            );
            assert_eq!(images.len(), 1);
            assert!(images[0].is_none());
            drop(session_ref);

            fs::write(&init, "error('private-lua-message')")?;
            let (_, error) = Runtime::load_from(session.clone(), Some(init));
            assert!(error.is_some_and(|error| error.contains("private-lua-message")));
            Ok(())
        })?;

        let output = fs::read_to_string(logs.join("tvi.log"))?;
        assert!(!output.contains("private-"));
        let records: Vec<Value> = output
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["event"], "document.open_failed");
        assert_eq!(records[0]["document"], "missing.md");
        assert_eq!(records[0]["trigger"], "open_file");
        assert_eq!(records[0]["level"], "WARN");
        assert_eq!(records[0]["reason"], "not_found");
        assert_eq!(records[1]["event"], "image.load_failed");
        assert_eq!(records[1]["document"], "source.md");
        assert_eq!(records[1]["image_index"], 1);
        assert_eq!(records[1]["reason"], "not_found");
        assert_eq!(records[2]["event"], "lua.failed");
        assert_eq!(records[2]["source"], "init.lua");
        assert_eq!(records[2]["stage"], "config");
        assert_eq!(records[2]["reason"], "runtime_error");
        assert_eq!(records[2]["action"], "use_defaults");
        Ok(())
    }

    #[test]
    fn search_reveals_the_later_column_and_keeps_the_reading_position_on_resize() {
        let source = "| L | R |\n| --- | --- |\n| abcdefgh | FIND |\n| abcdefgh | FIND |\n\nend";
        let session = Rc::new(RefCell::new(Session::new(Document::new(
            "source.md".into(),
            source.into(),
            PathBuf::from("source.md"),
            vec![],
        ))));
        let (runtime, _) = Runtime::load_from(session.clone(), None);
        let document = TuiMarkdown.render(source, 13);
        let wide = Layout::at_width(&document, 19);
        let narrow = Layout::new(&document);
        let mut keys = InputQueue::default();
        session.borrow_mut().app.reflow(&wide, 1);
        for code in "/FIND".chars().map(KeyCode::Char).chain([KeyCode::Enter]) {
            assert!(keys.dispatch(
                Some(KeyEvent::new(code, KeyModifiers::NONE)),
                &session,
                &runtime,
                &wide,
                document.search_text()
            ));
        }
        assert_eq!(session.borrow().app.top_row(), 3);
        let locations = narrow;
        session.borrow_mut().app.reflow(&locations, 1);
        assert_eq!(session.borrow().app.top_row(), 3);
        assert_eq!(locations.text().lines[3].to_string(), "│ abc │ FIN │");
        for (key, row, selection) in [('N', 6, (2, 2)), ('n', 3, (1, 2))] {
            assert!(keys.dispatch(
                Some(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE)),
                &session,
                &runtime,
                &locations,
                document.search_text()
            ));
            assert_eq!(session.borrow().app.top_row(), row);
            assert_eq!(session.borrow().app.search_selection(), Some(selection));
        }
        assert!(keys.dispatch(
            Some(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            &session,
            &runtime,
            &locations,
            document.search_text()
        ));
        assert_eq!(session.borrow().app.top_row(), 4);
        session.borrow_mut().app.reflow(&wide, 1);
        assert_eq!(session.borrow().app.top_row(), 3);
        session.borrow_mut().app.reflow(&locations, 1);
        assert_eq!(session.borrow().app.top_row(), 4);
    }

    #[test]
    fn replayed_keys_stay_with_the_float_and_errors_return_to_the_prompt()
    -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new()?;
        let root = Document::new("source.md".into(), String::new(), PathBuf::new(), vec![]);
        let session = Rc::new(RefCell::new(Session::new(root)));
        let init = scratch.init(
            r#"
local function open()
  local view = tvi.ui.current_view()
  assert(view:open_float({
    lines = {"modal"},
    on_key = function(float, key)
      if key.name == "Esc" then error("Escape reached Lua") end
      if key.name == "x" then
        float:close()
        assert(view:open_float({lines = {"replacement"}, on_key = function() end}))
        error("callback failed")
      end
    end,
  }))
end
tvi.keymap.set("search", "<F2>", open, { desc = "open" })
tvi.keymap.set("search", "<F2><F3>", function() end, { desc = "longer" })
"#,
        )?;
        let (runtime, error) = Runtime::load_from(session.clone(), Some(init));
        assert!(error.is_none(), "{error:?}");
        let mut keys = InputQueue::default();
        let send = |keys: &mut InputQueue, code| {
            keys.dispatch(
                Some(KeyEvent::new(code, KeyModifiers::NONE)),
                &session,
                &runtime,
                &[],
                "",
            )
        };
        assert!(send(&mut keys, KeyCode::Char('/')));
        assert!(send(&mut keys, KeyCode::Char('z')));

        for key in ['q', 'x'] {
            assert!(!send(&mut keys, KeyCode::F(2)));
            assert!(send(&mut keys, KeyCode::Char(key)));
            assert!(session.borrow().floats.active().is_some());
            let replayed = keys.pop_replayed();
            assert_eq!(
                replayed,
                Some(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE))
            );
            assert!(keys.dispatch(replayed, &session, &runtime, &[], ""));
            assert_eq!(session.borrow().app.prompt(), "z");
            if key == 'q' {
                assert!(send(&mut keys, KeyCode::Esc));
                assert!(session.borrow().app.notice().is_none());
            } else {
                assert!(
                    session
                        .borrow()
                        .app
                        .notice()
                        .is_some_and(|notice| notice.contains("callback failed"))
                );
            }
            assert!(session.borrow().floats.active().is_none());
            assert!(matches!(session.borrow().app.mode(), Mode::Search(_)));
        }
        assert!(send(&mut keys, KeyCode::Char('q')));
        assert_eq!(session.borrow().app.prompt(), "zq");
        assert!(send(&mut keys, KeyCode::Esc));
        assert_eq!(session.borrow().app.mode(), Mode::Normal);
        Ok(())
    }
}
