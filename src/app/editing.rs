use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use super::{
    Action, App, CursorCell, EditedPosition, Mode, ViewRows,
    edit::{InsertKind, LineDelete},
    register::Register,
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
            (Mode::Normal, Action::PutSource) => self.put_source(rows),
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

    // No snapping: a generated row or a hidden cursor is not an edit target.
    fn visible_source_cell(&self, rows: &impl ViewRows) -> Option<CursorCell> {
        let cell = self.cursor_cell(rows.cursor_grid()?)?;
        let top = self.viewport.top;
        (top..top + self.viewport.height)
            .contains(&cell.row)
            .then_some(cell)
    }

    pub(super) fn yank_line(&mut self, rows: &impl ViewRows) {
        let text = self.visible_source_cell(rows).and_then(|cell| {
            self.document
                .markdown()?
                .edit
                .line_text(cell.source.start..cell.source.end)
        });
        if let Some(text) = text {
            self.register = Some(Register::Line(text.to_owned()));
            self.clear_notice_if(UNSAFE);
        } else if self.document.markdown().is_some() {
            self.set_notice(UNSAFE.into());
        }
    }

    pub(super) fn yank_visual(&mut self) {
        let text = self.visual_source().and_then(|span| {
            let text = self.document.markdown()?.text();
            if !boundary(text, span.start) || !boundary(text, span.end) {
                return None;
            }
            text.get(span.start..span.end)
                .filter(|text| !text.is_empty())
        });
        if let Some(text) = text {
            self.register = Some(Register::new(text.to_owned(), self.visual_line()));
            self.leave_visual();
            self.clear_notice_if(UNSAFE);
        } else {
            self.set_notice(UNSAFE.into());
        }
    }

    #[cfg(test)]
    pub(crate) fn register_contents(&self) -> Option<(&str, bool)> {
        let register = self.register.as_ref()?;
        Some((register.text(), matches!(register, Register::Line(_))))
    }

    fn put_source(&mut self, rows: &impl ViewRows) {
        let Some(register) = self.register.as_ref() else {
            return;
        };
        let target = self
            .visible_source_cell(rows)
            .filter(|cell| {
                matches!(register, Register::Line(_)) || cell.editable || cell.is_line_anchor()
            })
            .map(|cell| cell.source.start..cell.source.end);
        if self
            .document
            .markdown_mut()
            .unwrap()
            .edit
            .put(target, register)
        {
            self.source_changed();
            if let Some(position) = &mut self.edited_position {
                position.prefer_source_line = true;
            }
        } else {
            self.set_notice(UNSAFE.into());
        }
    }

    fn delete_source(&mut self, rows: &impl ViewRows) {
        self.sync_cursor(rows);
        let linewise = self.visual_line();
        let deleted = if self.mode == Mode::Visual {
            let ranges = self.visual_source().and_then(|span| {
                if linewise {
                    Some(vec![span.start..span.end])
                } else {
                    rows.cursor_grid()?.selected_edit_ranges(span)
                }
            });
            let at = self.cursor_source().map(|span| span.start);
            let at = if linewise {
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
            at.zip(ranges).and_then(|(at, ranges)| {
                self.document
                    .markdown_mut()
                    .unwrap()
                    .edit
                    .delete_ranges(at, &ranges)
            })
        } else {
            self.deletable_grapheme(rows).and_then(|span| {
                self.document
                    .markdown_mut()
                    .unwrap()
                    .edit
                    .delete_grapheme(span.start)
            })
        };
        if let Some(text) = deleted {
            self.register = Some(Register::new(text, linewise));
            self.leave_visual();
            self.source_changed();
        } else {
            self.set_notice(UNSAFE.into());
        }
    }

    fn delete_source_line(&mut self, rows: &impl ViewRows, kind: LineDelete) {
        let target = self
            .visible_source_cell(rows)
            .filter(|cell| kind == LineDelete::Whole || cell.editable)
            .map(|cell| cell.source.start..cell.source.end);
        let deleted = target
            .zip(self.document.markdown_mut())
            .and_then(|(target, md)| md.edit.delete_line(target, kind));
        if let Some(text) = deleted {
            self.register = Some(Register::new(text, kind == LineDelete::Whole));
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
        self.edited_position = self.document.markdown().map(|md| EditedPosition {
            byte: md.edit.caret(),
            prefer_source_line: false,
        });
        self.viewport.line_target = None;
        self.cursor = super::cursor::Cursor::default();
    }
}
