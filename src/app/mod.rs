mod command;
mod cursor;
mod document;
pub(crate) mod edit;
mod editing;
mod register;
mod search;
#[cfg(test)]
mod test_support;
pub(crate) mod vcs_diff;

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use command::Command;
pub(crate) use command::is_builtin_command;
pub(crate) use cursor::CursorCell;
pub use cursor::CursorGrid;
pub use document::{Document, DocumentLink};
pub use search::{Direction, TextHit};
pub(crate) use search::{PreparedSearch, SearchQuery};

const UNSAVED_QUIT: &str = "Unsaved changes. Use :w to save or :q! to quit without saving.";

pub(crate) enum FileCommand {
    Write,
    Reload,
}

pub(crate) enum CommandRequest {
    File(FileCommand),
    Lua(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Visual,
    Insert,
    Command,
    Search(Direction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    CharacterLeft,
    CharacterRight,
    WordForward,
    WordBackward,
    ChunkForward,
    ChunkBackward,
    RowStart,
    RowEnd,
    LineDown,
    LineUp,
    HalfDown,
    HalfUp,
    PageDown,
    PageUp,
    Start,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Move(Motion),
    GoToSourceLine(usize),
    FindCharacter { direction: Direction, target: char },
    StartVisual,
    StartVisualLine,
    YankVisual,
    YankLine,
    PutSource,
    StartInsert(edit::InsertKind),
    InsertMove(edit::CaretMotion),
    DeleteSource,
    DeleteSourceLine(edit::LineDelete),
    UndoEdit,
    StartCommand,
    StartSearch(Direction),
    SearchAtCursor(Direction),
    Insert(char),
    Backspace,
    Cancel,
    Submit,
    RepeatSearch { reverse: bool },
    JumpBack,
    Help,
}

impl Action {
    pub(crate) fn is_source_edit(self) -> bool {
        matches!(
            self,
            Self::StartInsert(_)
                | Self::DeleteSource
                | Self::DeleteSourceLine(_)
                | Self::UndoEdit
                | Self::PutSource
        )
    }
}

pub struct App {
    document: Document,
    markdown_source: bool,
    // A history entry can keep its native formatted anchor until the first
    // draw, while still offering a source fallback to an intervening toggle.
    source_position: Option<(MarkdownPosition, bool)>,
    // Unlike Document::id, this changes on history restore, not on reload.
    display_epoch: u64,
    edit_revision: u64,
    register: Option<register::Register>,
    edited_position: Option<EditedPosition>,
    history: Vec<HistoryEntry>,
    mode: Mode,
    prompt: String,
    notice: Option<String>,
    viewport: Viewport,
    comparison: Option<vcs_diff::Active>,
    cursor: cursor::Cursor,
    help: bool,
    quit: bool,
}

struct EditedPosition {
    byte: usize,
    prefer_source_line: bool,
}

struct HistoryEntry {
    document: Document,
    anchor: ViewAnchor,
    source_position: Option<MarkdownPosition>,
    source_offsets: bool,
}

/// Positions in the original Markdown, independent of the displayed projection.
#[derive(Clone, Copy)]
pub(crate) struct MarkdownPosition {
    anchor: usize,
    line_target: Option<usize>,
    cursor: Option<usize>,
    search: Option<usize>,
}

impl MarkdownPosition {
    pub(crate) fn with_search_from(mut self, other: Self) -> Self {
        self.search = other.search.or(self.search);
        self
    }
}

/// 画像の行番号も記憶する。同じバイト位置では画像がキャプションより前に並ぶ。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ViewAnchor {
    pub byte: usize,
    pub image_row: u16,
}

impl ViewAnchor {
    pub const fn text(byte: usize) -> Self {
        Self {
            byte,
            image_row: u16::MAX,
        }
    }
}

/// 表示行と、幅に依存しない文書内位置の対応。
pub trait ViewRows {
    fn len(&self) -> usize;
    fn anchor_at(&self, row: usize) -> Option<ViewAnchor>;

    fn row_at(&self, position: ViewAnchor) -> usize;

    fn diff_anchor_at(&self, _row: usize) -> Option<vcs_diff::Anchor> {
        None
    }

    fn diff_row_at(&self, _anchor: vcs_diff::Anchor, _work: ViewAnchor) -> Option<usize> {
        None
    }

    fn diff_block_focus(&self, _block: usize) -> Option<Range<usize>> {
        None
    }

    fn cursor_grid(&self) -> Option<&CursorGrid> {
        None
    }

    /// A displayed row's original line anchor, independent of any text cell.
    fn source_line_anchor_at(&self, _row: usize) -> Option<usize> {
        None
    }

    fn body_search_text(&self) -> &str {
        ""
    }

    fn selection_query(
        &self,
        _span: crate::markdown::SourceSpan,
        _linewise: bool,
    ) -> Option<(String, Range<usize>)> {
        None
    }

    fn selection_matches(&self, _query: &str) -> Vec<TextHit> {
        Vec::new()
    }

    fn row_at_ordered(&self, position: ViewAnchor) -> usize {
        let (mut start, mut end) = (0, self.len());
        while start < end {
            let mid = usize::midpoint(start, end);
            if self.anchor_at(mid).is_some_and(|anchor| anchor <= position) {
                start = mid + 1;
            } else {
                end = mid;
            }
        }
        // 画像の表示方式が変わっても、同じ論理行の先頭を優先する。
        if self
            .anchor_at(start)
            .is_some_and(|anchor| anchor.byte == position.byte)
            && start
                .checked_sub(1)
                .and_then(|row| self.anchor_at(row))
                .is_none_or(|anchor| anchor.byte != position.byte)
        {
            start
        } else {
            start.saturating_sub(1)
        }
    }
}

#[cfg(test)]
impl<const N: usize> ViewRows for [ViewAnchor; N] {
    fn len(&self) -> usize {
        N
    }

    fn anchor_at(&self, row: usize) -> Option<ViewAnchor> {
        self.get(row).copied()
    }

    fn row_at(&self, position: ViewAnchor) -> usize {
        self.row_at_ordered(position)
    }
}

#[derive(Default)]
struct Viewport {
    top: usize,
    anchor: ViewAnchor,
    height: usize,
    diff_anchor: Option<vcs_diff::Anchor>,
    diff_block: Option<usize>,
    // An explicit working-side destination may not be the clamped top row.
    diff_target: Option<usize>,
    // Retain an explicitly centered line when entering or leaving the comparison.
    line_target: Option<ViewAnchor>,
}

impl Viewport {
    fn last_top(&self, rows: &impl ViewRows) -> usize {
        rows.len().saturating_sub(self.height.max(1))
    }

    fn reflow(&mut self, rows: &impl ViewRows, height: usize) {
        self.height = height;
        let position = self
            .diff_anchor
            .and_then(|anchor| rows.diff_row_at(anchor, self.anchor))
            .unwrap_or_else(|| rows.row_at(self.anchor));
        self.top = position.min(self.last_top(rows));
        self.diff_block = rows.diff_anchor_at(position).map(|anchor| anchor.block);
        if self.follows_diff_change()
            && let Some(work) = rows.anchor_at(position)
        {
            self.anchor = work;
        }
    }

    fn follows_diff_change(&self) -> bool {
        self.diff_anchor
            .is_some_and(|at| at.target == vcs_diff::AnchorTarget::Change)
    }

    fn logical_diff_block(&self) -> Option<usize> {
        self.diff_target.or(self.diff_block)
    }

    fn show(&mut self, row: usize, rows: &impl ViewRows) {
        self.top = row.min(self.last_top(rows));
        self.line_target = None;
        self.diff_anchor = rows.diff_anchor_at(self.top);
        self.diff_block = self.diff_anchor.map(|anchor| anchor.block);
        if let Some(anchor) = rows.anchor_at(self.top) {
            self.anchor = anchor;
        }
    }

    fn navigate(&mut self, motion: Motion, rows: &impl ViewRows) {
        if self.height == 0 || rows.len() == 0 {
            return;
        }
        let half = (self.height / 2).max(1);
        let next = match motion {
            Motion::CharacterLeft
            | Motion::CharacterRight
            | Motion::WordForward
            | Motion::WordBackward
            | Motion::ChunkForward
            | Motion::ChunkBackward
            | Motion::RowStart
            | Motion::RowEnd => {
                return;
            }
            Motion::LineDown => self.top.saturating_add(1),
            Motion::LineUp => self.top.saturating_sub(1),
            Motion::HalfDown => self.top.saturating_add(half),
            Motion::HalfUp => self.top.saturating_sub(half),
            Motion::PageDown => self.top.saturating_add(self.height),
            Motion::PageUp => self.top.saturating_sub(self.height),
            Motion::Start => 0,
            Motion::End => self.last_top(rows),
        };
        self.show(next, rows);
    }

    fn search_target(&mut self, offset: usize, rows: &impl ViewRows) {
        // 実表示が末尾でクランプしても、リサイズでは一致の開始位置を維持する。
        self.anchor = ViewAnchor::text(offset);
        self.diff_anchor = None;
        self.diff_target = None;
        self.line_target = None;
        self.reflow(rows, self.height);
    }
}

impl App {
    pub fn from_document(document: Document) -> Self {
        Self {
            document,
            markdown_source: false,
            source_position: None,
            display_epoch: 0,
            edit_revision: 0,
            register: None,
            edited_position: None,
            history: Vec::new(),
            mode: Mode::Normal,
            prompt: String::new(),
            notice: None,
            viewport: Viewport::default(),
            comparison: None,
            cursor: cursor::Cursor::default(),
            help: false,
            quit: false,
        }
    }

    pub fn name(&self) -> &str {
        &self.document.name
    }

    pub(crate) fn document(&self) -> &Document {
        &self.document
    }

    pub fn document_path(&self) -> &Path {
        &self.document.path
    }

    pub fn document_id(&self) -> u64 {
        self.document.id
    }

    pub(crate) fn display_epoch(&self) -> u64 {
        self.display_epoch
    }

    pub(crate) fn markdown_source_selected(&self) -> bool {
        self.markdown_source
    }

    pub(crate) fn showing_markdown_source(&self) -> bool {
        self.markdown_source && self.comparison.is_none() && self.document.markdown().is_some()
    }

    pub(crate) fn switch_markdown_projection(&mut self, position: MarkdownPosition) {
        self.markdown_source = !self.markdown_source;
        self.stage_markdown_position(position);
    }

    pub(crate) fn markdown_position(
        &self,
        source_at: impl Fn(ViewAnchor) -> Option<usize>,
    ) -> MarkdownPosition {
        self.source_position
            .map(|(position, _)| position)
            .unwrap_or_else(|| MarkdownPosition {
                anchor: source_at(self.viewport.anchor).unwrap_or(0),
                line_target: self.viewport.line_target.and_then(&source_at),
                cursor: self
                    .edited_position
                    .as_ref()
                    .map(|position| position.byte)
                    .or_else(|| self.cursor_source().map(|span| span.start)),
                search: self
                    .document
                    .markdown()
                    .and_then(|md| source_at(ViewAnchor::text(md.search().target()?))),
            })
    }

    pub(crate) fn stage_markdown_position(&mut self, position: MarkdownPosition) {
        self.source_position = Some((position, true));
        self.viewport.anchor = ViewAnchor::default();
        self.viewport.line_target = None;
        if let Some(md) = self.document.markdown_mut() {
            md.search_mut().change_projection(None);
        }
    }

    pub(crate) fn project_markdown_position(
        &mut self,
        rows: &impl ViewRows,
        anchor_for: impl Fn(usize) -> Option<ViewAnchor>,
    ) {
        if let Some((position, true)) = self.source_position.take() {
            self.viewport.anchor = anchor_for(position.anchor).unwrap_or_default();
            self.viewport.line_target = position.line_target.and_then(&anchor_for);
            let cursor = position
                .cursor
                .and_then(|byte| rows.cursor_grid()?.nearest_source(byte));
            self.project_cursor(cursor);
            if let Some(md) = self.document.markdown_mut() {
                let target = position
                    .search
                    .and_then(anchor_for)
                    .unwrap_or(self.viewport.anchor);
                md.search_mut().change_projection(Some(target.byte));
            }
        }
    }

    pub(crate) fn capture_history_source(
        &mut self,
        id: u64,
        source_at: impl Fn(ViewAnchor) -> Option<usize>,
    ) {
        if let Some(entry) = self.history.last_mut()
            && entry.document.id == id
            && entry.source_position.is_none()
            && let Some(md) = entry.document.markdown()
        {
            entry.source_position = Some(MarkdownPosition {
                anchor: source_at(entry.anchor).unwrap_or(0),
                line_target: None,
                cursor: None,
                search: md
                    .search()
                    .target()
                    .and_then(|byte| source_at(ViewAnchor::text(byte))),
            });
        }
    }

    pub fn links(&self) -> &[DocumentLink] {
        self.document.links()
    }

    pub fn resolve_link(&self, id: u64) -> Result<PathBuf, String> {
        self.document.resolve_link(id)
    }

    pub(crate) fn replace_document(&mut self, document: Document) {
        self.close_comparison();
        self.replace_document_content(document);
    }

    fn replace_document_content(&mut self, mut document: Document) {
        document.inherit_search(&mut self.document);
        self.document = document;
        self.edited_position = None;
        self.source_position = None;
        self.cursor = cursor::Cursor::default();
    }

    pub fn open_document(&mut self, document: Document) {
        if self.check_document_departure().is_err() {
            return;
        }
        self.finish_source_insert();
        self.edited_position = None;
        let showing_source = self.showing_markdown_source();
        let source_offsets =
            showing_source || self.source_position.is_some_and(|(_, project)| project);
        self.detach_comparison();
        self.display_epoch += 1;
        if !showing_source {
            self.document.freeze_for_history();
        }
        self.history.push(HistoryEntry {
            document: std::mem::replace(&mut self.document, document),
            anchor: self.viewport.anchor,
            source_position: self.source_position.take().map(|(position, _)| position),
            source_offsets,
        });
        self.viewport = Viewport::default();
        self.cursor = cursor::Cursor::default();
        self.mode = Mode::Normal;
        self.prompt.clear();
        self.notice = None;
    }

    pub fn reset_to_initial_document(&mut self) {
        if self.check_document_departure().is_err() {
            return;
        }
        let initial = self.history.drain(..).next();
        if let Some(mut entry) = initial {
            entry.document.reset_search();
            *self = Self {
                display_epoch: self.display_epoch + 1,
                markdown_source: self.markdown_source,
                ..Self::from_document(entry.document)
            };
        }
    }

    pub(crate) fn jump_back(&mut self) {
        if self.check_document_departure().is_err() {
            return;
        }
        if let Some(entry) = self.history.pop() {
            self.detach_comparison();
            self.display_epoch += 1;
            self.document = entry.document;
            self.edited_position = None;
            self.viewport = Viewport {
                anchor: entry.anchor,
                ..Viewport::default()
            };
            self.cursor = cursor::Cursor::default();
            self.source_position = None;
            if let Some(position) = entry.source_position {
                if entry.source_offsets || self.showing_markdown_source() {
                    self.stage_markdown_position(position);
                } else {
                    self.source_position = Some((position, false));
                }
            }
            self.notice = None;
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn set_notice(&mut self, message: String) {
        self.notice = Some(message);
    }

    pub(crate) fn clear_notice(&mut self) {
        self.notice = None;
    }

    pub(crate) fn clear_notice_if(&mut self, message: &str) -> bool {
        if self.notice() != Some(message) {
            return false;
        }
        self.notice = None;
        true
    }

    pub fn help_open(&self) -> bool {
        self.help
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    pub fn top_row(&self) -> usize {
        self.viewport.top
    }

    pub fn search_query(&self) -> &str {
        self.document.search_query()
    }

    pub fn search_selection(&self) -> Option<(usize, usize)> {
        self.document.search_selection()
    }

    pub(crate) fn search_highlights_enabled(&self) -> bool {
        self.document.search_highlights_enabled()
    }

    pub fn highlights(&self) -> (&[TextHit], Option<&TextHit>) {
        self.document.text_highlights()
    }

    pub fn reflow(&mut self, rows: &impl ViewRows, height: usize) {
        if self.mode == Mode::Insert {
            return;
        }
        if let Some(md) = self.document.markdown_mut() {
            md.search_mut().refresh_layout(rows);
        }
        self.viewport.reflow(rows, height);
        if height != 0
            && let Some(grid) = rows.cursor_grid()
            && let Some(position) = self.edited_position.take()
            && let Some(cell) = self.edited_cursor(grid, position)
        {
            self.place_edited_cursor(rows, cell);
        }
        self.resolve_diff_origin(rows);
        self.apply_diff_navigation(rows);
        if !self.viewport.follows_diff_change() && !self.diff_cursor_detached() {
            self.sync_cursor(rows);
        }
    }

    fn edited_cursor(&self, grid: &CursorGrid, position: EditedPosition) -> Option<CursorCell> {
        let nearest = grid.nearest_source(position.byte)?;
        if position.prefer_source_line {
            // Markdown can hide the inserted byte (e.g. the opening **).
            // Prefer a cell on the inserted line over a closer previous line.
            let line = self.document.markdown()?.source_line(position.byte);
            if !(line.start..line.end).contains(&nearest.source.start)
                && let Some(cell) = grid.on_source_line(line.start, line.end)
            {
                return Some(cell);
            }
        }
        Some(nearest)
    }

    #[cfg(test)]
    pub(crate) fn show_top_row(&mut self, rows: &impl ViewRows, row: usize) {
        self.viewport.show(row, rows);
        self.viewport.diff_target = None;
    }

    pub(crate) fn center_row(&mut self, rows: &impl ViewRows, row: usize) {
        let top = row.saturating_sub(self.viewport.height / 2);
        self.viewport.show(top, rows);
        self.viewport.line_target = rows.anchor_at(row);
        self.viewport.diff_target = rows.diff_anchor_at(row).map(|anchor| anchor.block);
        self.check_diff_navigation();
    }

    pub fn apply(&mut self, action: Action, rows: &impl ViewRows, text: &str) {
        if self.help {
            if action == Action::Cancel {
                self.help = false;
            }
            return;
        }
        if self.apply_source_action(action, rows) {
            return;
        }
        let previous = (self.viewport.anchor, self.viewport.diff_anchor);
        let previous_block = self.viewport.logical_diff_block();
        let cursor = self.cursor_source();
        match (self.mode, action) {
            (Mode::Normal, Action::StartVisual | Action::StartVisualLine)
                if self.document.markdown().is_some() =>
            {
                self.begin_visual(rows, action == Action::StartVisualLine);
            }
            (Mode::Normal, Action::YankLine) => self.yank_line(rows),
            (Mode::Visual, Action::YankVisual) => self.yank_visual(),
            (Mode::Visual, Action::Cancel) => {
                self.leave_visual();
            }
            (
                Mode::Normal | Mode::Visual,
                Action::Move(
                    motion @ (Motion::CharacterLeft
                    | Motion::CharacterRight
                    | Motion::WordForward
                    | Motion::WordBackward
                    | Motion::ChunkForward
                    | Motion::ChunkBackward
                    | Motion::RowStart
                    | Motion::RowEnd
                    | Motion::LineDown
                    | Motion::LineUp),
                ),
            ) if self.document.markdown().is_some() && self.move_cursor(motion, rows) => {}
            (Mode::Normal, Action::Move(motion)) => {
                let old_top = self.viewport.top;
                self.viewport.navigate(motion, rows);
                if let Some(grid) = rows.cursor_grid()
                    && (self.viewport.top != old_top
                        || matches!(motion, Motion::Start | Motion::End))
                {
                    self.place_visible_cursor(grid, motion == Motion::End);
                }
            }
            (Mode::Normal, Action::FindCharacter { direction, target })
                if self.comparison.is_none() && self.document.markdown().is_some() =>
            {
                self.find_row_character(direction, target, rows);
            }
            (Mode::Normal | Mode::Visual, Action::SearchAtCursor(direction))
                if self.document.markdown().is_some() =>
            {
                self.search_at_cursor(rows, direction);
            }
            (Mode::Normal, Action::StartCommand) => self.start_input(Mode::Command),
            (Mode::Normal, Action::StartSearch(direction)) => {
                self.start_input(Mode::Search(direction));
            }
            (Mode::Normal, Action::RepeatSearch { reverse }) => {
                self.notice = self
                    .document
                    .repeat_search(&mut self.viewport, rows, reverse);
                if self.notice.is_none()
                    && let Some(grid) = rows.cursor_grid()
                {
                    self.place_search_cursor(grid);
                }
            }
            (Mode::Normal, Action::JumpBack) => self.jump_back(),
            (Mode::Normal, Action::Help) => self.help = true,
            (Mode::Command | Mode::Search(_), Action::Insert(ch)) if !ch.is_control() => {
                self.prompt.push(ch);
            }
            (Mode::Command | Mode::Search(_), Action::Backspace) => {
                if let Some((offset, _)) = self.prompt.char_indices().next_back() {
                    self.prompt.truncate(offset);
                }
            }
            (Mode::Command | Mode::Search(_), Action::Cancel) => {
                self.prompt.clear();
                self.mode = Mode::Normal;
            }
            (Mode::Command, Action::Submit) => match self.submit_command() {
                Some(CommandRequest::Lua(_)) => self.unknown_command(),
                Some(CommandRequest::File(_)) => {
                    self.refuse_read_only_edit();
                }
                None => {}
            },
            (Mode::Search(direction), Action::Submit) => {
                let query = self.finish_search_input();
                self.notice =
                    self.document
                        .submit_search(&mut self.viewport, rows, text, query, direction);
                if self.notice.is_none()
                    && let Some(grid) = rows.cursor_grid()
                {
                    self.place_search_cursor(grid);
                }
            }
            _ => {}
        }
        let moved_view = previous != (self.viewport.anchor, self.viewport.diff_anchor);
        if let Action::Move(_) = action
            && (moved_view || cursor != self.cursor_source())
        {
            self.viewport.line_target = None;
        }
        if self.comparison.is_some()
            && let Action::Move(motion) = action
        {
            let scroll = matches!(
                motion,
                Motion::HalfDown | Motion::HalfUp | Motion::PageDown | Motion::PageUp
            );
            if !scroll && cursor != self.cursor_source() {
                if self.viewport.follows_diff_change() {
                    self.viewport.show(self.viewport.top, rows);
                }
                self.viewport.diff_target = rows
                    .cursor_grid()
                    .and_then(|grid| self.cursor_cell(grid))
                    .and_then(|cell| rows.diff_anchor_at(cell.row))
                    .map(|anchor| anchor.block);
            } else if moved_view {
                self.viewport.diff_target = None;
            }
        }
        if moved_view || previous_block != self.viewport.logical_diff_block() {
            self.check_diff_navigation();
        }
    }

    fn search_at_cursor(&mut self, rows: &impl ViewRows, direction: Direction) {
        let Some(grid) = rows.cursor_grid() else {
            return;
        };
        let (kind, query, origin) = if self.mode == Mode::Visual {
            let Some(span) = self.visual_source() else {
                return;
            };
            let Some((query, origin)) = rows.selection_query(span, self.visual_line()) else {
                return;
            };
            (search::MatchKind::Selection, query, origin)
        } else {
            let Some(origin) = self
                .cursor_cell(grid)
                .and_then(|cell| grid.word_at(cell.search_start))
            else {
                return;
            };
            let Some(query) = rows.body_search_text().get(origin.clone()) else {
                return;
            };
            (search::MatchKind::Word, query.to_owned(), origin)
        };
        let Some(md) = self.document.markdown_mut() else {
            return;
        };
        let search = md.search_mut();
        let target = search.submit_body(query, kind, origin, direction, rows);
        self.notice = search.current().is_none().then(|| "No matches".to_owned());
        self.leave_visual();
        if let Some(offset) = target {
            self.viewport.search_target(offset, rows);
            self.place_search_cursor(grid);
        }
    }

    fn finish_search_input(&mut self) -> String {
        self.mode = Mode::Normal;
        std::mem::take(&mut self.prompt)
    }

    fn start_input(&mut self, mode: Mode) {
        self.mode = mode;
        self.prompt.clear();
        self.notice = None;
    }

    /// Execute an app command, or return a request for the session.
    pub(crate) fn submit_command(&mut self) -> Option<CommandRequest> {
        debug_assert_eq!(self.mode, Mode::Command);
        self.mode = Mode::Normal;
        let input = std::mem::take(&mut self.prompt);
        match command::parse(&input) {
            Some(Command::Quit) if self.markdown_dirty() => self.set_notice(UNSAVED_QUIT.into()),
            Some(Command::Quit | Command::ForceQuit) => self.quit = true,
            Some(Command::Write) => return Some(CommandRequest::File(FileCommand::Write)),
            Some(Command::Reload) => return Some(CommandRequest::File(FileCommand::Reload)),
            Some(Command::Help) => self.help = true,
            Some(Command::HideHighlights) => self.document.hide_highlights(),
            None => return Some(CommandRequest::Lua(input)),
        }
        None
    }

    pub(crate) fn unknown_command(&mut self) {
        self.notice = Some("Unknown command".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motions_clamp_to_a_full_final_viewport_and_anchor_reflows() {
        let mut app = App::from_test_markdown("test.md".into(), String::new());
        let anchors = [0, 3, 6, 9, 12, 15, 18, 21, 24, 27].map(ViewAnchor::text);
        app.reflow(&anchors, 4);
        for (motion, row) in [
            (Motion::LineUp, 0),
            (Motion::LineDown, 1),
            (Motion::HalfDown, 3),
            (Motion::HalfUp, 1),
            (Motion::PageDown, 5),
            (Motion::PageDown, 6),
            (Motion::LineDown, 6),
            (Motion::PageUp, 2),
            (Motion::End, 6),
        ] {
            app.apply(Action::Move(motion), &anchors, "");
            assert_eq!(app.top_row(), row, "{motion:?}");
        }
        app.reflow(&[0, 9, 18, 27].map(ViewAnchor::text), 3);
        assert_eq!(app.top_row(), 1);
        app.reflow(&anchors, 4);
        assert_eq!(app.top_row(), 6);
        app.apply(Action::Move(Motion::Start), &anchors, "");
        assert_eq!(app.top_row(), 0);
    }

    #[test]
    fn missing_or_empty_search_does_not_move_the_view() {
        let mut app = App::from_test_markdown("test.md".into(), "猫\n犬".into());
        let anchors = [0, 4].map(ViewAnchor::text);
        let text = "猫\n犬";
        app.reflow(&anchors, 1);
        app.apply(Action::Move(Motion::End), &anchors, text);
        for query in ["", "犬q"] {
            app.apply(Action::StartSearch(Direction::Forward), &anchors, text);
            for ch in query.chars() {
                app.apply(Action::Insert(ch), &anchors, text);
            }
            app.apply(Action::Submit, &anchors, text);
            assert_eq!(app.mode(), Mode::Normal);
            assert_eq!(app.top_row(), 1);
            assert!(app.highlights().0.is_empty());
            assert!(!app.should_quit());
            assert_eq!(
                app.notice(),
                Some(if query.is_empty() {
                    "No previous search"
                } else {
                    "No matches"
                })
            );
        }
    }

    #[test]
    fn command_backspace_cancel_and_errors_keep_normal_interaction() {
        let mut app = App::from_test_markdown("test.md".into(), String::new());
        let mut apply = |action| {
            app.apply(action, &[], "");
            (app.mode(), app.should_quit(), app.notice().is_some())
        };
        apply(Action::StartCommand);
        apply(Action::Insert('q'));
        assert_eq!(apply(Action::Cancel), (Mode::Normal, false, false));
        apply(Action::StartCommand);
        apply(Action::Insert('z'));
        assert_eq!(apply(Action::Submit), (Mode::Normal, false, true));
        apply(Action::StartCommand);
        apply(Action::Insert('q'));
        apply(Action::Insert('猫'));
        apply(Action::Backspace);
        assert_eq!(apply(Action::Submit), (Mode::Normal, true, false));
    }

    #[test]
    fn link_ids_are_document_bound_and_paths_resolve_relatively() -> Result<(), String> {
        let make_document = || {
            Document::new(
                "index.md".into(),
                String::new(),
                PathBuf::from("docs/index.md"),
                vec![("Read me".into(), "../README.md".into())],
            )
        };
        let mut app = App::from_document(make_document());
        let original = app.document_id();
        let id = app.links()[0].id;
        assert_eq!(app.links()[0].label, "Read me");
        assert_eq!(app.resolve_link(id)?, PathBuf::from("docs/../README.md"));

        app.open_document(make_document());
        let second = app.document_id();
        let second_link = app.links()[0].id;
        assert_ne!(second, original);
        assert!(app.resolve_link(id).is_err());

        app.open_document(make_document());
        assert!(app.resolve_link(second_link).is_err());
        app.apply(Action::JumpBack, &[], "");
        assert_eq!(app.document_id(), second);
        assert_eq!(app.links()[0].id, second_link);
        app.apply(Action::JumpBack, &[], "");
        assert_eq!(app.document_id(), original);
        assert_eq!(app.links()[0].id, id);
        assert!(app.resolve_link(second_link).is_err());
        app.apply(Action::JumpBack, &[], "");
        assert_eq!(app.document_id(), original);
        Ok(())
    }

    #[test]
    fn resetting_startup_discards_document_jumps() {
        let mut app = App::from_test_markdown("initial.md".into(), String::new());
        let original = app.document_id();
        for path in ["first.md", "second.md"] {
            app.open_document(Document::new(
                path.into(),
                String::new(),
                PathBuf::from(path),
                vec![],
            ));
        }
        app.reset_to_initial_document();
        assert_eq!(app.document_id(), original);
        app.apply(Action::JumpBack, &[], "");
        assert_eq!(app.document_id(), original);
    }

    #[test]
    fn jump_back_restores_the_logical_position_and_hidden_search() {
        let text = "hit\none\nhit\ntwo\nhit\nend";
        let anchors = [0, 4, 8, 12, 16, 20].map(ViewAnchor::text);
        let mut app = App::from_test_markdown("test.md".into(), text.into());
        app.reflow(&anchors, 1);
        for action in [
            Action::Move(Motion::End),
            Action::StartSearch(Direction::Backward),
            Action::Insert('h'),
            Action::Insert('i'),
            Action::Insert('t'),
            Action::Submit,
            Action::StartCommand,
            Action::Insert('n'),
            Action::Insert('o'),
            Action::Insert('h'),
            Action::Submit,
            Action::Move(Motion::LineUp),
        ] {
            app.apply(action, &anchors, text);
        }
        assert_eq!(app.top_row(), 3);
        assert_eq!(app.search_selection(), Some((3, 3)));
        assert_eq!(app.highlights(), (&[][..], None));

        app.open_document(Document::new(
            "next.md".into(),
            "next".into(),
            PathBuf::from("next.md"),
            vec![],
        ));
        app.reflow(&[ViewAnchor::text(0)], 1);
        assert_eq!(app.top_row(), 0);
        assert_eq!(app.search_query(), "");
        assert_eq!(app.search_selection(), None);

        app.apply(Action::JumpBack, &[ViewAnchor::text(0)], "next");
        app.reflow(&[0, 8, 16, 20].map(ViewAnchor::text), 2);
        assert_eq!(app.top_row(), 1);
        app.reflow(&anchors, 1);
        assert_eq!(app.top_row(), 3);
        assert_eq!(app.search_query(), "hit");
        assert_eq!(app.search_selection(), Some((3, 3)));
        assert_eq!(app.highlights(), (&[][..], None));
        app.apply(Action::RepeatSearch { reverse: false }, &anchors, text);
        assert_eq!(app.top_row(), 2);
        assert_eq!(app.search_selection(), Some((2, 3)));
        assert_eq!(app.highlights().1.map(|h| &h.bounds), Some(&(8..11)));
    }
}
