use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::PathBuf,
    time::SystemTime,
};

use sha2::{Digest, Sha256};

use crate::logging::{self, Level};

const CAPACITY: u64 = 128 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
const STAGING_PREFIX: &str = ".staging-svg-";

pub(super) struct Cache {
    root: PathBuf,
    capacity: u64,
}

impl Cache {
    #[cfg(not(test))]
    pub(super) fn from_env() -> Option<Self> {
        let absolute = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        #[cfg(windows)]
        let base = absolute("LOCALAPPDATA");
        #[cfg(not(windows))]
        let base =
            absolute("XDG_CACHE_HOME").or_else(|| absolute("HOME").map(|p| p.join(".cache")));

        Some(Self::new(base?.join("tvi/cache/mermaid/svg-v1")))
    }

    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            capacity: CAPACITY,
        }
    }

    pub(super) fn lookup(&self, key: &str) -> Result<Option<String>, Issue> {
        let path = self.root.join(key);
        match fs::symlink_metadata(&self.root) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(Issue::NotRegular),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Issue::Io(error.kind())),
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Issue::Io(error.kind())),
        };
        // Don't open a non-regular file (e.g. a FIFO) or read an oversized entry.
        if !meta.is_file() {
            return Err(Issue::NotRegular);
        }
        if meta.len() > MAX_ENTRY_BYTES {
            return Err(Issue::EntrySize);
        }
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(Issue::NotRegular);
        }
        let mut bytes = Vec::new();
        file.take(MAX_ENTRY_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_ENTRY_BYTES {
            return Err(Issue::EntrySize);
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| Issue::InvalidSvg)
    }

    pub(super) fn save(
        &self,
        key: &str,
        svg: &str,
        active: impl Fn() -> bool,
    ) -> Result<(), Issue> {
        if !active() {
            return Ok(());
        }
        let size = svg.len() as u64;
        if size > MAX_ENTRY_BYTES {
            return Err(Issue::EntrySize);
        }
        if size > self.capacity {
            return Err(Issue::Capacity);
        }
        fs::create_dir_all(&self.root)?;
        if !fs::symlink_metadata(&self.root)?.is_dir() {
            return Err(Issue::NotRegular);
        }
        // Keep the lock path in place; OS locks release when the process exits.
        let lock_path = self.root.join(".lock");
        match fs::symlink_metadata(&lock_path) {
            Ok(meta) if !meta.is_file() => return Err(Issue::NotRegular),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Issue::Busy,
            TryLockError::Error(error) => error.into(),
        })?;

        self.make_space(key, size, &active)?;
        if !active() {
            return Ok(());
        }
        let mut pending = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempfile_in(&self.root)?;
        pending.write_all(svg.as_bytes())?;
        if active() {
            pending.persist(self.root.join(key)).map_err(|e| e.error)?;
        }
        Ok(())
    }

    fn make_space(
        &self,
        key: &str,
        incoming: u64,
        active: &impl Fn() -> bool,
    ) -> Result<(), Issue> {
        let mut entries = Vec::new();
        let mut total = 0_u64;
        for entry in fs::read_dir(&self.root)? {
            if !active() {
                return Ok(());
            }
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !entry.file_type()?.is_file() {
                continue;
            }
            if name.starts_with(STAGING_PREFIX) {
                // The lock excludes other writers, so these files are abandoned.
                fs::remove_file(entry.path())?;
            } else if name != key && is_cache_key(name) {
                let metadata = entry.metadata()?;
                let generated = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                total = total.saturating_add(metadata.len());
                entries.push((generated, entry.path(), metadata.len()));
            }
        }
        let remaining = self.capacity - incoming;
        if total > remaining {
            entries.sort_unstable();
            for (_, path, size) in entries {
                if !active() {
                    return Ok(());
                }
                fs::remove_file(path)?;
                total -= size;
                if total <= remaining {
                    break;
                }
            }
        }
        if total > remaining {
            return Err(Issue::Capacity);
        }
        Ok(())
    }
}

pub(super) fn key(recipe: &[&str], source: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"tvi-mermaid/svg/v1\0");
    for part in recipe {
        hash.update(part.as_bytes());
        hash.update(b"\0");
    }
    hash.update(source.as_bytes());
    use std::fmt::Write as _;
    let mut name = String::with_capacity(68);
    for byte in hash.finalize() {
        write!(name, "{byte:02x}").expect("writing to a String cannot fail");
    }
    name.push_str(".svg");
    name
}

fn is_cache_key(name: &str) -> bool {
    name.strip_suffix(".svg")
        .is_some_and(|stem| stem.len() == 64 && stem.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

#[derive(Debug)]
pub(super) enum Issue {
    Io(io::ErrorKind),
    Busy,
    NotRegular,
    EntrySize,
    InvalidSvg,
    Capacity,
}

impl From<io::Error> for Issue {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl Issue {
    pub(super) fn log(self, operation: &str, action: &str) {
        let reason = match self {
            Self::Io(kind) => logging::io_reason(&io::Error::from(kind)),
            Self::Busy => "lock_busy",
            Self::NotRegular => "not_regular_file",
            Self::EntrySize => "entry_size",
            Self::InvalidSvg => "invalid_svg",
            Self::Capacity => "capacity",
        };
        logging::emit(
            Level::Warn,
            "mermaid.cache_failed",
            serde_json::json!({ "operation": operation, "reason": reason, "action": action }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_distinguish_recipes_and_source_including_directives() {
        let recipe = ["merman=0.11.0", "font=system", "theme=default"];
        let source = "flowchart LR\n a-->b";
        let stored = key(&recipe, source);
        assert!(is_cache_key(&stored));
        assert_ne!(
            stored,
            key(
                &recipe,
                &format!("---\nconfig:\n  fontFamily: serif\n---\n{source}")
            )
        );
        for (i, part) in ["merman=next", "font=bundled", "theme=next"]
            .into_iter()
            .enumerate()
        {
            let mut changed = recipe;
            changed[i] = part;
            assert_ne!(stored, key(&changed, source));
        }
    }

    #[test]
    fn saves_evict_oldest_svg_without_read_time_eviction_or_touching_png() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache {
            root: tmp.path().join("svg-v1"),
            capacity: 32,
        };
        let svg = "<svg></svg>";
        let older = key(&[], "older");
        let recent = key(&[], "recent");
        let incoming = key(&[], "incoming");
        let png_name = older.replace(".svg", ".png");
        let legacy = tmp.path().join(&png_name);
        fs::write(&legacy, [42; 64]).unwrap();

        cache.save(&older, svg, || true).unwrap();
        let old_file = File::options()
            .write(true)
            .open(cache.root.join(&older))
            .unwrap();
        old_file
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
            .unwrap();
        drop(old_file);
        cache.save(&recent, svg, || true).unwrap();
        let unrelated = cache.root.join(&png_name);
        fs::write(&unrelated, [43; 64]).unwrap();

        assert_eq!(cache.lookup(&older).unwrap().as_deref(), Some(svg));
        cache.save(&incoming, svg, || true).unwrap();
        assert!(cache.lookup(&older).unwrap().is_none());
        assert_eq!(cache.lookup(&recent).unwrap().as_deref(), Some(svg));
        assert_eq!(cache.lookup(&incoming).unwrap().as_deref(), Some(svg));
        assert_eq!(fs::read(legacy).unwrap(), [42; 64]);
        assert_eq!(fs::read(unrelated).unwrap(), [43; 64]);
    }

    #[test]
    fn lookup_rejects_oversized_or_nonregular_entries_without_deletion() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::new(tmp.path().to_owned());
        let name = key(&[], "test");
        let path = cache.root.join(&name);
        fs::create_dir(&path).unwrap();
        assert!(matches!(cache.lookup(&name), Err(Issue::NotRegular)));
        assert!(path.is_dir());
        fs::remove_dir(&path).unwrap();
        File::create(&path)
            .unwrap()
            .set_len(MAX_ENTRY_BYTES + 1)
            .unwrap();
        assert!(matches!(cache.lookup(&name), Err(Issue::EntrySize)));
        let oversized = "x".repeat(MAX_ENTRY_BYTES as usize + 1);
        assert!(matches!(
            cache.save(&name, &oversized, || true),
            Err(Issue::EntrySize)
        ));
        assert_eq!(fs::metadata(path).unwrap().len(), MAX_ENTRY_BYTES + 1);
    }
}
