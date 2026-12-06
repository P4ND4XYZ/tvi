#[allow(
    dead_code,
    reason = "only the direct process helper is used in this integration test"
)]
#[path = "../src/process.rs"]
mod process;
#[path = "../src/vcs.rs"]
mod vcs;
#[cfg(windows)]
#[allow(
    dead_code,
    reason = "included by the shared process module, not used by the Git adapter"
)]
#[path = "../src/process/windows.rs"]
mod windows_job;

use std::{error::Error, fs, io, path::PathBuf};

use vcs::{ReadError, read_checkout};

struct Repository {
    scratch: tempfile::TempDir,
    root: PathBuf,
}

impl Repository {
    fn new() -> Result<Self, Box<dyn Error>> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().join("repository");
        fs::create_dir(&root)?;
        let repository = Self { scratch, root };
        repository.git(&["init", "--template="])?;
        Ok(repository)
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut git = process::capture_command("git", &self.root).map_err(|error| error.source)?;
        for name in [
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_CONFIG",
            "GIT_CONFIG_PARAMETERS",
            "GIT_NAMESPACE",
            "GIT_SHALLOW_FILE",
            "GIT_GRAFT_FILE",
        ] {
            git.env_remove(name);
        }
        let output = git
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                self.scratch.path().join("no-global-config"),
            )
            .env("GIT_CONFIG_COUNT", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_AUTHOR_NAME", "tvi fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_AUTHOR_DATE", "2001-01-01T00:00:01Z")
            .env("GIT_COMMITTER_NAME", "tvi fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_DATE", "2001-01-01T00:00:01Z")
            .arg("--git-dir")
            .arg(self.root.join(".git"))
            .arg("--work-tree")
            .arg(&self.root)
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "gc.auto=0",
            ])
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "fixture git {} failed: {}",
                args[0],
                String::from_utf8_lossy(&output.stderr).trim_end()
            ))
            .into());
        }
        Ok(output.stdout)
    }

    fn write(&self, relative: &str, content: impl AsRef<[u8]>) -> io::Result<PathBuf> {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap_or(&self.root))?;
        fs::write(&path, content)?;
        Ok(path)
    }

    fn commit(&self, message: &str) -> Result<(), Box<dyn Error>> {
        self.git(&["add", "--all"])?;
        self.git(&["commit", "-m", message])?;
        Ok(())
    }
}

#[test]
fn reads_head_at_the_literal_nested_path_not_the_parent_index_or_worktree()
-> Result<(), Box<dyn Error>> {
    let repo = Repository::new()?;
    let path = repo.write("notes folder/資料/guide [x].md", "前版\n")?;
    repo.write("notes folder/資料/guide x.md", "separate file")?;
    repo.commit("previous")?;
    fs::write(&path, "現行のチェックアウト\r\n")?;
    repo.commit("checked out")?;
    fs::write(&path, "index\n")?;
    repo.git(&["add", "--all"])?;
    fs::write(&path, "worktree\n")?;
    assert_eq!(
        read_checkout(&path)?.as_deref(),
        Some("現行のチェックアウト\r\n")
    );
    Ok(())
}

#[test]
fn distinguishes_an_empty_blob_from_added_and_renamed_paths() -> Result<(), Box<dyn Error>> {
    let repo = Repository::new()?;
    let empty = repo.write("empty.md", "")?;
    let old = repo.write("old.md", "# Previous name\n")?;
    repo.commit("base")?;
    fs::create_dir(repo.root.join("new directory"))?;
    let renamed = repo.root.join("new directory/renamed.md");
    repo.git(&["mv", "old.md", "new directory/renamed.md"])?;
    let added = repo.write("added.md", "new")?;
    repo.git(&["add", "--", "added.md"])?;

    assert_eq!(read_checkout(&empty)?.as_deref(), Some(""));
    assert_eq!(read_checkout(&added)?, None);
    assert_eq!(read_checkout(&renamed)?, None);
    assert_eq!(read_checkout(&old)?.as_deref(), Some("# Previous name\n"));
    Ok(())
}

#[test]
fn distinguishes_an_unavailable_worktree_and_unborn_checkout() -> Result<(), Box<dyn Error>> {
    let repo = Repository::new()?;
    let inside = repo.write("new.md", "not checked out")?;
    let outside = repo.scratch.path().join("outside.md");
    fs::write(&outside, "not in a repository")?;

    assert_eq!(read_checkout(&outside), Err(ReadError::WorkTreeUnavailable));
    assert_eq!(read_checkout(&inside), Err(ReadError::RevisionUnavailable));
    Ok(())
}

#[test]
fn a_missing_blob_object_is_a_read_failure_not_an_absent_path() -> Result<(), Box<dyn Error>> {
    let repo = Repository::new()?;
    let path = repo.write("tracked.md", "the only file")?;
    repo.commit("base")?;
    let id = String::from_utf8(repo.git(&["rev-parse", "HEAD:tracked.md"])?)?;
    let (directory, file) = id
        .trim_end()
        .split_at_checked(2)
        .ok_or("invalid fixture object ID")?;
    fs::remove_file(repo.root.join(".git/objects").join(directory).join(file))?;

    assert_eq!(read_checkout(&path), Err(ReadError::ReadFailed));
    Ok(())
}

#[test]
fn rejects_nontext_baselines_without_using_the_worktree_contents() -> Result<(), Box<dyn Error>> {
    let repo = Repository::new()?;
    for (name, bytes) in [("invalid-utf8.md", [0xff]), ("binary.md", [0])] {
        repo.write(name, bytes)?;
    }
    repo.commit("nontext")?;
    for name in ["invalid-utf8.md", "binary.md"] {
        let path = repo.write(name, "the worktree is now text")?;
        assert_eq!(read_checkout(&path), Err(ReadError::NotText));
    }
    Ok(())
}
