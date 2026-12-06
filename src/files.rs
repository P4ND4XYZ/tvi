use std::{
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileVersion {
    stamp: FileStamp,
    digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    identity: FileIdentity,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    id: (u64, u128),
    links: u64,
    changed: (i64, i64),
}

impl FileStamp {
    fn read(file: &File, metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            identity: file_identity(file, metadata)?,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }
}

#[cfg(unix)]
fn file_identity(_: &File, metadata: &Metadata) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(FileIdentity {
        id: (metadata.dev(), metadata.ino().into()),
        links: metadata.nlink(),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
    })
}

#[cfg(windows)]
fn file_identity(file: &File, _: &Metadata) -> io::Result<FileIdentity> {
    windows_file::identity(file)
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "std does not expose Windows file identity, streams or ACLs"
)]
mod windows_file {
    use std::{ffi::c_void, os::windows::io::AsRawHandle as _};

    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE},
        Security::{
            DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity,
            LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        },
    };

    use super::{File, FileIdentity, io};

    // FILE_INFO_BY_HANDLE_CLASS values; the storage dependency feature is disabled.
    const BASIC_INFO: i32 = 0;
    const STANDARD_INFO: i32 = 1;
    const STREAM_INFO: i32 = 7;
    const ID_INFO: i32 = 18;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: HANDLE,
            class: i32,
            info: *mut c_void,
            len: u32,
        ) -> i32;
    }

    fn info<const N: usize>(file: &File, class: i32) -> io::Result<[u64; N]> {
        let mut data = [0_u64; N];
        let len = u32::try_from(size_of_val(&data)).map_err(io::Error::other)?;
        // SAFETY: the handle is live and data is aligned and writable for len bytes.
        if unsafe {
            GetFileInformationByHandleEx(file.as_raw_handle(), class, data.as_mut_ptr().cast(), len)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(data)
    }

    pub(super) fn identity(file: &File) -> io::Result<FileIdentity> {
        let [volume, file_id_low, file_id_high] = info(file, ID_INFO)?;
        // FILE_STANDARD_INFO ends in DWORD NumberOfLinks and two BOOLEANs.
        let [_, _, links_and_flags] = info(file, STANDARD_INFO)?;
        // FILE_BASIC_INFO has four LARGE_INTEGER timestamps followed by attributes.
        let [_, _, _, change, _] = info(file, BASIC_INFO)?;
        Ok(FileIdentity {
            id: (
                volume,
                (u128::from(file_id_high) << 64) | u128::from(file_id_low),
            ),
            links: links_and_flags & u64::from(u32::MAX),
            changed: (change.cast_signed(), 0),
        })
    }

    pub(super) fn check_streams(file: &File) -> io::Result<()> {
        let stream = info::<64>(file, STREAM_INFO)?;
        // FILE_STREAM_INFO begins with NextEntryOffset and StreamNameLength,
        // two size fields, then StreamName. Require only the unnamed data stream.
        let [len_and_next, _, _, name, tail, ..] = stream;
        if len_and_next == (14_u64 << 32)
            && name.to_le_bytes() == *b":\0:\0$\0D\0"
            && tail.to_le_bytes()[..6] == *b"A\0T\0A\0"
        {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot replace a file with alternate streams",
            ))
        }
    }

    pub(super) fn security(file: &File) -> io::Result<Vec<u32>> {
        let selection = OWNER_SECURITY_INFORMATION
            | GROUP_SECURITY_INFORMATION
            | DACL_SECURITY_INFORMATION
            | LABEL_SECURITY_INFORMATION;
        let mut len = 0;
        // SAFETY: this size query passes a null zero-length buffer and writable output size.
        let result = unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                selection,
                std::ptr::null_mut(),
                0,
                &raw mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::other("empty file security descriptor"));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error().map(i32::cast_unsigned) != Some(ERROR_INSUFFICIENT_BUFFER) {
            return Err(error);
        }
        // Align the buffer for SECURITY_DESCRIPTOR_RELATIVE.
        let mut words = vec![0_u32; (len as usize).div_ceil(4)];
        // SAFETY: data is aligned and writable for len bytes, and the handle is live.
        if unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                selection,
                words.as_mut_ptr().cast(),
                len,
                &raw mut len,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(words)
    }
}

fn open_regular(path: &Path, write: bool) -> io::Result<(File, Metadata)> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target is not a regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // If the path becomes a FIFO between metadata and open, do not block the UI.
        options.custom_flags(libc::O_NONBLOCK | if write { libc::O_NOFOLLOW } else { 0 });
    }
    #[cfg(windows)]
    if write {
        use std::os::windows::fs::OpenOptionsExt as _;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const SHARE_READ_AND_DELETE: u32 = 0x0000_0001 | 0x0000_0004;
        options
            .custom_flags(OPEN_REPARSE_POINT)
            .share_mode(SHARE_READ_AND_DELETE);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target is not a regular file",
        ));
    }
    Ok((file, metadata))
}

pub(crate) fn read_version(path: &Path) -> io::Result<(FileVersion, Vec<u8>)> {
    use sha2::{Digest as _, Sha256};

    let (mut file, metadata) = open_regular(path, false)?;
    let stamp = FileStamp::read(&file, &metadata)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let (current, metadata) = open_regular(path, false)?;
    if stamp != FileStamp::read(&file, &file.metadata()?)?
        || stamp != FileStamp::read(&current, &metadata)?
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "file changed while being read",
        ));
    }
    Ok((
        FileVersion {
            stamp,
            digest: Sha256::digest(&bytes).into(),
        },
        bytes,
    ))
}

pub(crate) enum WriteResult {
    Saved,
    Changed(FileVersion),
}

pub(crate) fn replace_if_current(
    path: &Path,
    expected: FileVersion,
    text: &str,
) -> io::Result<WriteResult> {
    // Renaming a sibling temp file over a symlink or one name of a hard-linked
    // file would silently change what the document path refers to.
    fn writable_target(path: &Path) -> io::Result<(FileStamp, File, Metadata)> {
        let metadata = fs::symlink_metadata(path)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            const SPECIAL_ATTRIBUTES: u32 = 0x200 | 0x400 | 0x800 | 0x4000; // sparse, reparse, compressed, encrypted
            if metadata.file_attributes() & SPECIAL_ATTRIBUTES != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "cannot replace a file with special storage attributes",
                ));
            }
        }
        if !metadata.is_file() || metadata.permissions().readonly() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not a writable regular file",
            ));
        }
        // Check write access on the actual destination; directory permissions
        // alone would let rename bypass a file's write protection.
        let (file, metadata) = open_regular(path, true)?;
        let stamp = FileStamp::read(&file, &metadata)?;
        if stamp.identity.links != 1 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot replace a hard-linked file",
            ));
        }
        Ok((stamp, file, metadata))
    }

    let (stamp, destination, metadata) = writable_target(path)?;
    if stamp != expected.stamp {
        return changed_version(path);
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let owner = temp.as_file().metadata()?;
        if (metadata.uid(), metadata.gid()) != (owner.uid(), owner.gid()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot preserve file ownership",
            ));
        }
        if metadata.mode() & 0o7000 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot preserve special file permission bits",
            ));
        }
    }
    check_replacement_metadata(&destination, temp.as_file())?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().set_permissions(metadata.permissions())?;
    temp.as_file().sync_all()?;

    // Check both bytes and file identity again after preparing the replacement.
    // No portable rename-if-current exists; this narrows, but cannot eliminate,
    // the final race with non-cooperating writers. Windows denies concurrent
    // write opens while preparing, but needs the handle closed for replacement.
    let (actual, bytes) = read_version(path)?;
    if actual != expected {
        std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        return Ok(WriteResult::Changed(actual));
    }
    drop(destination);
    temp.persist(path).map_err(|error| error.error)?;
    Ok(WriteResult::Saved)
}

fn changed_version(path: &Path) -> io::Result<WriteResult> {
    let (actual, bytes) = read_version(path)?;
    std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    Ok(WriteResult::Changed(actual))
}

#[cfg(windows)]
fn check_replacement_metadata(destination: &File, replacement: &File) -> io::Result<()> {
    windows_file::check_streams(destination)?;
    if windows_file::security(destination)? != windows_file::security(replacement)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cannot preserve file access controls",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code, reason = "std does not expose POSIX ACL presence")]
fn check_replacement_metadata(destination: &File, replacement: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;

    for file in [destination, replacement] {
        // SAFETY: the file owns the fd and the null buffer requests only the size.
        let size = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c"system.posix_acl_access".as_ptr(),
                std::ptr::null_mut(),
                0,
            )
        };
        if size >= 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot preserve file ACL",
            ));
        }
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP)) {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn check_replacement_metadata(_: &File, _: &File) -> io::Result<()> {
    Ok(())
}

pub fn project_root(document: &Path, markers: &[String]) -> Result<PathBuf, String> {
    if markers
        .iter()
        .any(|name| Path::new(name).file_name() != Some(OsStr::new(name)))
    {
        return Err("root markers must be file or directory names".into());
    }
    let directory = document
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = fs::canonicalize(directory)
        .map_err(|error| format!("cannot resolve document directory: {error}"))?;
    for parent in directory.ancestors() {
        for marker in markers {
            match fs::metadata(parent.join(marker)) {
                Ok(metadata) if metadata.is_file() || metadata.is_dir() => {
                    return Ok(parent.to_owned());
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("cannot check root marker: {error}")),
            }
        }
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_save_with_stale_version_does_not_replace_the_current_file() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("document.md");
        fs::write(&path, "previous")?;
        let (expected, _) = read_version(&path)?;
        fs::write(&path, "external")?;
        assert!(matches!(
            replace_if_current(&path, expected, "edit")?,
            WriteResult::Changed(_)
        ));
        assert_eq!(fs::read_to_string(path)?, "external");
        Ok(())
    }

    #[test]
    fn root_uses_nearest_marker_of_either_kind_or_document_directory()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let subproject = root.join("pkg");
        let docs = subproject.join("docs");
        fs::create_dir_all(&docs)?;
        fs::write(root.join(".git"), "gitdir: other")?;
        fs::create_dir(subproject.join(".tvi-root"))?;
        let doc = docs.join("README.md");
        assert_eq!(project_root(&doc, &[".git".into()])?, root);
        assert_eq!(
            project_root(&doc, &[".git".into(), ".tvi-root".into()])?,
            subproject
        );
        assert_eq!(project_root(&doc, &[".not-a-project-marker".into()])?, docs);
        assert!(project_root(&doc, &["../.git".into()]).is_err());
        Ok(())
    }
}
