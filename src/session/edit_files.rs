use std::{io, path::Path};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::{
    app::{FileCommand, Mode},
    files::{self, FileVersion, WriteResult},
    ui::EditPrompt,
};

use super::Session;

const FINISH_CONFIRMATION: &str = "Finish the file confirmation first.";
pub(super) const SAVE_BEFORE_DIFF: &str =
    "Cannot open VCS diff: unsaved changes. Use :w to save first.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Observation {
    File(FileVersion),
    Unavailable(io::ErrorKind, Option<i32>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Confirmation {
    Reload,
    Overwrite(FileVersion),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ConfirmationTarget {
    document: u64,
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Dismiss,
    Confirm,
}

impl Confirmation {
    fn prompt(self) -> EditPrompt {
        match self {
            Self::Reload => EditPrompt {
                question: "File changed on disk. Reload and discard your unsaved changes?",
                choices: "[k] Keep editing (Enter/Esc)    [l] Load from disk",
                compact_question: "Discard unsaved edits?",
                compact: "k/Enter/Esc:Keep l:Load",
            },
            Self::Overwrite(_) => EditPrompt {
                question: "File changed on disk. Overwrite it with your changes?",
                choices: "[c] Cancel (Enter/Esc)    [o] Overwrite",
                compact_question: "Overwrite disk file?",
                compact: "c/Enter/Esc:Cancel o:Overwrite",
            },
        }
    }

    fn choice(self, key: KeyEvent) -> Option<Choice> {
        // Confirmation requires an explicit new, unmodified key press.
        if key.kind != KeyEventKind::Press || key.modifiers != KeyModifiers::NONE {
            return None;
        }
        match (self, key.code) {
            (_, KeyCode::Enter | KeyCode::Esc)
            | (Self::Reload, KeyCode::Char('k'))
            | (Self::Overwrite(_), KeyCode::Char('c')) => Some(Choice::Dismiss),
            (Self::Reload, KeyCode::Char('l')) | (Self::Overwrite(_), KeyCode::Char('o')) => {
                Some(Choice::Confirm)
            }
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct EditFiles {
    confirmation: Option<(ConfirmationTarget, Confirmation)>,
    ready: bool,
    observed: Option<(u64, Observation)>,
}

impl EditFiles {
    #[cfg(test)]
    pub(super) fn prompt(&self) -> Option<EditPrompt> {
        self.confirmation
            .map(|(_, confirmation)| confirmation.prompt())
    }

    pub(super) fn visible_prompt(
        &self,
        target: ConfirmationTarget,
        mode: Mode,
        dirty: bool,
    ) -> Option<EditPrompt> {
        let (original, confirmation) = self.confirmation?;
        if original != target || (confirmation == Confirmation::Reload && !dirty) {
            return None;
        }
        match (confirmation, mode) {
            (confirmation, Mode::Normal) | (confirmation @ Confirmation::Reload, Mode::Insert) => {
                Some(confirmation.prompt())
            }
            _ => None,
        }
    }

    pub(super) fn modal(&self) -> bool {
        self.confirmation.is_some()
    }

    pub(super) fn ready(&self) -> bool {
        self.ready
    }

    pub(super) fn after_drawing_and_draining(&mut self) {
        self.ready = self.modal();
    }

    pub(super) fn hide(&mut self) {
        self.ready = false;
    }

    pub(super) fn invalidate_unless_current(
        &mut self,
        target: Option<ConfirmationTarget>,
        dirty: bool,
    ) -> bool {
        if self.confirmation.is_some_and(|(original, confirmation)| {
            Some(original) != target || (confirmation == Confirmation::Reload && !dirty)
        }) {
            self.confirmation = None;
            self.ready = false;
            true
        } else {
            false
        }
    }

    fn ask(&mut self, target: ConfirmationTarget, confirmation: Confirmation) {
        self.confirmation = Some((target, confirmation));
        self.ready = false;
    }
}

fn read_utf8(path: &Path) -> io::Result<(FileVersion, String)> {
    let (version, bytes) = files::read_version(path)?;
    let text = String::from_utf8(bytes).map_err(io::Error::other)?;
    Ok((version, text))
}

impl Session {
    pub(super) fn confirmation_target(&self) -> Option<ConfirmationTarget> {
        (self.app.document().markdown().is_some()
            && self.app.comparison().is_none()
            && !self.vcs_diff.accepting_saved_right())
        .then(|| ConfirmationTarget {
            document: self.app.document_id(),
            epoch: self.app.display_epoch(),
        })
    }

    pub(super) fn enforce_confirmation(&self) -> Result<(), String> {
        if self.edit_files.modal() {
            Err(FINISH_CONFIRMATION.into())
        } else {
            Ok(())
        }
    }

    pub(super) fn run_builtin_file_command(&mut self, command: FileCommand) {
        if self.edit_files.modal() {
            return;
        }
        if self.app.document().markdown().is_none()
            || self.app.mode() != Mode::Normal
            || self.app.comparison().is_some()
            || self.vcs_diff.accepting_saved_right()
        {
            self.app.refuse_read_only_edit();
            return;
        }
        match command {
            FileCommand::Write => self.write_markdown(None),
            FileCommand::Reload => self.reload_markdown(),
        }
    }

    pub(super) fn check_dirty_disk(&mut self) -> bool {
        let Some(target) = self.confirmation_target() else {
            return false;
        };
        let saved = self.app.markdown_saved_text().expect("dirty Markdown");
        let version = match files::read_version(self.app.document_path()) {
            Ok((_, bytes)) if bytes == saved.as_bytes() => {
                self.edit_files.observed = None;
                return false;
            }
            Ok((version, _)) => Observation::File(version),
            Err(error) => Observation::Unavailable(error.kind(), error.raw_os_error()),
        };
        let observed = (self.app.display_epoch(), version);
        if self.edit_files.observed == Some(observed) {
            return false;
        }
        self.edit_files.observed = Some(observed);
        self.edit_files.ask(target, Confirmation::Reload);
        true
    }

    pub(super) fn handle_file_confirmation(&mut self, key: KeyEvent) -> bool {
        let dirty = self.app.markdown_dirty();
        if self
            .edit_files
            .invalidate_unless_current(self.confirmation_target(), dirty)
        {
            return true;
        }
        let Some((target, confirmation)) = self
            .edit_files
            .confirmation
            .filter(|_| self.edit_files.ready)
        else {
            return false;
        };
        if self.app.help_open()
            || self
                .edit_files
                .visible_prompt(target, self.app.mode(), dirty)
                .is_none()
        {
            self.edit_files.hide();
            return true;
        }
        let Some(choice) = confirmation.choice(key) else {
            return false;
        };
        self.edit_files.confirmation = None;
        self.edit_files.ready = false;
        if choice == Choice::Confirm {
            match confirmation {
                Confirmation::Reload => self.reload_markdown(),
                Confirmation::Overwrite(version) => self.write_markdown(Some(version)),
            }
        }
        true
    }

    fn reload_markdown(&mut self) {
        match read_utf8(self.app.document_path()) {
            Ok((_, text)) => {
                // Do not finish the edit transaction or leave INSERT until
                // the fresh contents have actually been read and validated.
                self.app.finish_source_insert();
                self.install_reloaded_markdown(text);
                self.app.clear_notice();
                self.edit_files.observed = None;
            }
            Err(error) => self.app.set_notice(format!("Cannot reload file: {error}")),
        }
    }

    fn write_markdown(&mut self, approved: Option<FileVersion>) {
        let Some(target) = self.confirmation_target() else {
            return;
        };
        let document = self.app.document().markdown().expect("write only Markdown");
        let path = self.app.document_path();
        let result = read_utf8(path).and_then(|(actual, disk)| {
            let expected = self.app.markdown_saved_text().expect("saved Markdown");
            // A stale approval never covers a different version, even when
            // the file has returned to the original saved bytes.
            if approved.map_or(disk != expected, |version| version != actual) {
                return Ok(WriteResult::Changed(actual));
            }
            files::replace_if_current(path, actual, document.text())
        });
        match result {
            Ok(WriteResult::Saved) => {
                self.app.mark_markdown_saved();
                self.edit_files.observed = None;
                self.app.clear_notice();
            }
            Ok(WriteResult::Changed(version)) => {
                self.edit_files.observed =
                    Some((self.app.display_epoch(), Observation::File(version)));
                if approved.is_some() {
                    self.app
                        .set_notice("File changed again. Use :w to review the new version.".into());
                } else {
                    self.edit_files
                        .ask(target, Confirmation::Overwrite(version));
                }
            }
            Err(error) => self.app.set_notice(format!("Cannot save file: {error}")),
        }
    }
}
