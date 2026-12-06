use std::{
    ffi::OsStr,
    path::{self, Path},
    process::Output,
};

use super::{Checkout, ReadError};
use crate::process;

pub(super) struct Git;

impl Checkout for Git {
    fn read_text(&self, document: &Path) -> Result<Option<String>, ReadError> {
        let document = path::absolute(document).map_err(|_| ReadError::InvalidPath)?;
        let name = document.file_name().ok_or(ReadError::InvalidPath)?;
        let directory = document.parent().ok_or(ReadError::InvalidPath)?;
        let tree = run(directory, ["rev-parse", "--is-inside-work-tree"])?;
        if !tree.status.success() || tree.stdout != b"true\n" {
            return Err(ReadError::WorkTreeUnavailable);
        }

        // Resolve HEAD once; a later checkout must not change the selected revision.
        let revision = run(directory, ["rev-parse", "--verify", "HEAD^{commit}"])?;
        if !revision.status.success() {
            return Err(ReadError::RevisionUnavailable);
        }
        let commit = revision
            .stdout
            .strip_suffix(b"\n")
            .and_then(object_id)
            .ok_or(ReadError::RevisionUnavailable)?;

        // ls-tree interprets the literal file name relative to this directory.
        let entry = run(
            directory,
            ["--literal-pathspecs", "ls-tree", "-z", commit, "--"]
                .map(OsStr::new)
                .into_iter()
                .chain([name]),
        )?;
        if !entry.status.success() {
            return Err(ReadError::ReadFailed);
        }
        if entry.stdout.is_empty() {
            return Ok(None);
        }
        let blob = blob_id(&entry.stdout)?;
        let content = run(directory, ["cat-file", "blob", blob])?;
        if !content.status.success() {
            return Err(ReadError::ReadFailed);
        }
        if content.stdout.contains(&0) {
            return Err(ReadError::NotText);
        }
        String::from_utf8(content.stdout)
            .map(Some)
            .map_err(|_| ReadError::NotText)
    }
}

fn object_id(bytes: &[u8]) -> Option<&str> {
    let id = std::str::from_utf8(bytes).ok()?;
    (matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(id)
}

fn blob_id(entry: &[u8]) -> Result<&str, ReadError> {
    let entry = entry
        .strip_suffix(b"\0")
        .filter(|entry| !entry.contains(&0))
        .ok_or(ReadError::ReadFailed)?;
    let tab = entry
        .iter()
        .position(|&byte| byte == b'\t')
        .ok_or(ReadError::ReadFailed)?;
    let header = std::str::from_utf8(&entry[..tab]).map_err(|_| ReadError::ReadFailed)?;
    let mut fields = header.split(' ');
    match (fields.next(), fields.next(), fields.next(), fields.next()) {
        (Some("100644" | "100755"), Some("blob"), Some(id), None) => {
            object_id(id.as_bytes()).ok_or(ReadError::ReadFailed)
        }
        (Some(_), Some(_), Some(_), None) => Err(ReadError::NotText),
        _ => Err(ReadError::ReadFailed),
    }
}

fn run(
    directory: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<Output, ReadError> {
    let mut command = process::capture_command("git", directory).map_err(|error| {
        if error.kind == "cwd" {
            ReadError::InvalidPath
        } else {
            ReadError::BackendUnavailable
        }
    })?;
    // A repository selected by the caller's shell must not override the document location.
    for name in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_NAMESPACE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_PREFIX",
        "GIT_CEILING_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        command.env_remove(name);
    }
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(args)
        .output()
        .map_err(|_| ReadError::BackendUnavailable)
}
