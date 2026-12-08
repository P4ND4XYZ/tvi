use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use super::{
    Action, App, Mode, ViewRows,
    edit::{InsertKind, LineDelete},
};

const READ_ONLY: &str = "このビューは編集できません";
const UNSAFE: &str = "編集位置を原稿に安全に対応付けられません";
const UNSAVED_LEAVE: &str =
    "Cannot leave this file: unsaved changes. Use :w to save or :e! to discard them.";

fn boundary(text: &str, at: usize) -> bool {
    text.is_char_boundary(at)
        && GraphemeCursor::new(at, text.len(), true).is_boundary(text, 0) == Ok(true)
}

impl App {
    pub(crate) fn check_document_departure(&mut self) -> Result<(), &'static str> {
        if self.markdown_dirty() {
            self.set_notice(UNSAVED_LEAVE.into());
            Err(UNSAVED_LEAVE)
        } else {
            Ok(())
        }
    }

    pub(crate) fn markdown_dirty(&self) -> bool {
        self.document
            .markdown()
            .is_some_and(|md| md.edit.is_dirty())
    }

    pub(crate) fn markdown_saved_text(&self) -> Option<&str> {
        self.document.markdown().map(|md| md.edit.saved_text())
    }

    /// After saving the current bytes successfully, keep undo but move the saved point.
    pub(crate) fn mark_markdown_saved(&mut self) {
        if let Some(md) = self.document.markdown_mut() {
            md.edit.mark_saved();
        }
    }

    pub(crate) fn edit_revision(&self) -> u64 {
        self.edit_revision
    }

    pub(crate) fn source_insert(&self) -> Option<(&str, usize)> {
        let md = self.document.markdown()?;
        (self.mode == Mode::Insert).then(|| (md.text(), md.edit.caret()))
    }

    pub(super) fn apply_source_action(&mut self, action: Action, rows: &impl ViewRows) -> bool {
        if self.mode == Mode::Insert {
            if action == Action::Cancel {
                self.finish_source_insert();
            } else {
                let edit = &mut self.document.markdown_mut().expect("source insert").edit;
                match action {
                    Action::Insert(ch) => {
                        edit.insert_char(ch);
                    }
                    Action::Submit => {
                        edit.enter();
                    }
                    Action::Backspace => {
                        edit.backspace();
                    }
                    Action::InsertMove(motion) => {
                        edit.move_caret(motion);
                    }
                    _ => {}
                }
            }
            return true;
        }
        if !action.is_source_edit() {
            return false;
        }
        if self.comparison.is_some() || self.document.markdown().is_none() {
            self.refuse_read_only_edit();
            return true;
        }
        match (self.mode, action) {
            (Mode::Normal, Action::StartInsert(kind)) => self.begin_source_insert(rows, kind),
            (Mode::Normal | Mode::Visual, Action::DeleteSource) => self.delete_source(rows),
            (Mode::Normal, Action::DeleteSourceLine(kind)) => self.delete_source_line(rows, kind),
            (Mode::Normal, Action::UndoEdit) => {
                if self.document.markdown_mut().unwrap().edit.undo() {
                    self.source_changed();
                } else {
                    self.set_notice("元に戻せる編集がありません".into());
                }
            }
            _ => {}
        }
        true
    }

    pub(crate) fn refuse_read_only_edit(&mut self) {
        self.set_notice(READ_ONLY.into());
    }

    fn deletable_grapheme(&self, rows: &impl ViewRows) -> Option<Range<usize>> {
        let cell = self.cursor_cell(rows.cursor_grid()?)?;
        let span = cell.source.start..cell.source.end;
        let text = self.document.markdown()?.text();
        (cell.editable
            && boundary(text, span.start)
            && boundary(text, span.end)
            && text.get(span.clone())?.graphemes(true).count() == 1)
            .then_some(span)
    }

    fn begin_source_insert(&mut self, rows: &impl ViewRows, kind: InsertKind) {
        let on_grapheme = matches!(kind, InsertKind::Before | InsertKind::After);
        // An explicitly focused generated row (e.g. a rule) may have no
        // cursor. Don't replace that destination with a nearby body cell.
        let line_target = self
            .viewport
            .line_target
            .filter(|_| !on_grapheme && self.cursor_source().is_none())
            .and_then(|anchor| rows.source_line_anchor_at(rows.row_at(anchor)));
        if line_target.is_none() {
            self.sync_cursor(rows);
        }
        let md = self.document.markdown().unwrap();
        let cell = rows.cursor_grid().and_then(|grid| self.cursor_cell(grid));
        let at = if cell.is_none() && md.text().trim().is_empty() {
            Some(0)
        } else if on_grapheme {
            cell.filter(|cell| cell.contiguous).and_then(|cell| {
                let span = cell.source;
                if !boundary(md.text(), span.start) || !boundary(md.text(), span.end) {
                    return None;
                }
                if kind == InsertKind::After && !cell.is_line_anchor() {
                    // An entity can occupy one rendered cell but several source
                    // graphemes. Append after the last source grapheme it owns.
                    md.text()[span.start..span.end]
                        .grapheme_indices(true)
                        .next_back()
                        .map(|(last, _)| span.start + last)
                } else {
                    Some(span.start)
                }
            })
        } else {
            cell.map(|cell| cell.source.start)
                .filter(|&at| boundary(md.text(), at))
                .or_else(|| {
                    let top = self.viewport.top;
                    let anchor =
                        cell.map(|cell| cell.source.start)
                            .or(line_target)
                            .or_else(|| {
                                (top..(top + self.viewport.height).min(rows.len()))
                                    .find_map(|row| rows.source_line_anchor_at(row))
                            })?;
                    (anchor <= md.text().len()).then(|| md.source_line(anchor).start)
                })
        };
        if at.is_some_and(|at| {
            self.document
                .markdown_mut()
                .unwrap()
                .edit
                .begin_insert(at, kind)
        }) {
            self.clear_notice();
            self.mode = Mode::Insert;
        } else {
            self.set_notice(UNSAFE.into());
        }
    }

    pub(crate) fn finish_source_insert(&mut self) {
        if self.mode != Mode::Insert {
            return;
        }
        self.mode = Mode::Normal;
        if self.document.markdown_mut().unwrap().edit.finish_insert() {
            self.source_changed();
        } else {
            self.revisit_edit_position();
        }
    }

    fn delete_source(&mut self, rows: &impl ViewRows) {
        self.sync_cursor(rows);
        let deleted = if self.mode == Mode::Visual {
            let ranges = self.visual_source().and_then(|span| {
                if self.visual_line() {
                    Some(vec![span.start..span.end])
                } else {
                    rows.cursor_grid()?.selected_edit_ranges(span)
                }
            });
            let at = self.cursor_source().map(|span| span.start);
            let at = if self.visual_line() {
                at.and_then(|at| {
                    self.document.markdown().map(|md| {
                        if boundary(md.text(), at) {
                            at
                        } else {
                            md.source_line(at).start
                        }
                    })
                })
            } else {
                at
            };
            at.zip(ranges).is_some_and(|(at, ranges)| {
                self.document
                    .markdown_mut()
                    .unwrap()
                    .edit
                    .delete_ranges(at, &ranges)
            })
        } else {
            self.deletable_grapheme(rows).is_some_and(|span| {
                self.document
                    .markdown_mut()
                    .unwrap()
                    .edit
                    .delete_grapheme(span.start)
            })
        };
        if deleted {
            self.leave_visual();
            self.source_changed();
        } else {
            self.set_notice(UNSAFE.into());
        }
    }

    fn delete_source_line(&mut self, rows: &impl ViewRows, kind: LineDelete) {
        let top = self.viewport.top;
        // Don't snap an absent or hidden cursor to a nearby line for a deletion.
        let target = rows
            .cursor_grid()
            .and_then(|grid| self.cursor_cell(grid))
            .filter(|cell| (top..top + self.viewport.height).contains(&cell.row))
            .filter(|cell| kind == LineDelete::Whole || cell.editable)
            .map(|cell| cell.source.start..cell.source.end);
        let deleted = target
            .zip(self.document.markdown_mut())
            .is_some_and(|(target, md)| md.edit.delete_line(target, kind));
        if deleted {
            self.source_changed();
        } else {
            self.set_notice(UNSAFE.into());
        }
    }

    fn source_changed(&mut self) {
        self.edit_revision += 1;
        self.document.refresh_edited_markdown();
        self.clear_notice();
        self.revisit_edit_position();
    }

    fn revisit_edit_position(&mut self) {
        self.edited_position = self.document.markdown().map(|md| md.edit.caret());
        self.viewport.line_target = None;
        self.cursor = super::cursor::Cursor::default();
    }
}
