use std::{fmt, path::Path};

#[path = "vcs/git.rs"]
mod git;

/// Only a path absent from an available checkout revision returns `Ok(None)`.
trait Checkout {
    fn read_text(&self, document: &Path) -> Result<Option<String>, ReadError>;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    InvalidPath,
    BackendUnavailable,
    WorkTreeUnavailable,
    RevisionUnavailable,
    ReadFailed,
    NotText,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPath => "The document path cannot be used for version lookup.",
            Self::BackendUnavailable => "The version control tool could not be started.",
            Self::WorkTreeUnavailable => "No accessible version-controlled working tree was found.",
            Self::RevisionUnavailable => "The checked-out revision is unavailable.",
            Self::ReadFailed => "Could not read the file from the checked-out revision.",
            Self::NotText => "The file in the checked-out revision is not UTF-8 text.",
        })
    }
}

impl std::error::Error for ReadError {}

pub(crate) fn read_checkout(document: &Path) -> Result<Option<String>, ReadError> {
    git::Git.read_text(document)
}
