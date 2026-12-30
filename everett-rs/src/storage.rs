use std::fs::{self, File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd};

mod file_version;
pub(crate) use file_version::FileVersion;

#[cfg(unix)]
mod unix_acl;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub(crate) use windows::PrivateTempDir;
#[cfg(all(windows, test))]
pub(crate) use windows::{legacy_owner_fixture_capable, write_legacy_outgoing_fixture};
#[cfg(all(unix, test))]
pub(crate) fn legacy_owner_fixture_capable() -> bool {
    true
}
use std::path::{Component, Path, PathBuf};

use fs2::FileExt;

use crate::error::{EverettError, Result};

fn bad(message: impl Into<String>) -> EverettError {
    EverettError::new(2, message)
}

fn io_error(error: std::io::Error) -> EverettError {
    bad(format!("peer storage: {error}"))
}

pub(crate) fn open_regular_read(path: &Path) -> std::io::Result<File> {
    open_regular(path, false)
}

pub(crate) fn open_regular_update(path: &Path) -> std::io::Result<File> {
    open_regular(path, true)
}

fn open_regular(path: &Path, write: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS);
    }
    let file = options.open(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileType, FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_DISK,
        };
        // The file owns the handle for the duration of the query.
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(std::io::Error::other("expected a disk file"));
        }
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::other("refusing to open a reparse point"));
        }
    }
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("expected a regular file"));
    }
    Ok(file)
}

#[cfg(unix)]
fn open_directory_search(path: &Path) -> std::io::Result<File> {
    open_directory_unix(path, directory_search_flags())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn directory_search_flags() -> i32 {
    libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_PATH
}

#[cfg(target_os = "macos")]
fn directory_search_flags() -> i32 {
    libc::O_NOFOLLOW | libc::O_SEARCH
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "macos"))
))]
fn directory_search_flags() -> i32 {
    libc::O_NOFOLLOW | libc::O_DIRECTORY
}

#[cfg(unix)]
fn open_directory_unix(path: &Path, flags: i32) -> std::io::Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(flags).open(path)?;
    if !file.metadata()?.is_dir() {
        return Err(std::io::Error::other("expected a directory"));
    }
    Ok(file)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
fn openat_directory(directory: &File, flags: i32) -> std::io::Result<File> {
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c".".as_ptr().cast(),
            flags,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.is_dir() {
        return Err(std::io::Error::other("expected a directory"));
    }
    Ok(file)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn chmod_directory_handle(directory: &File, mode: u32) -> std::io::Result<()> {
    // The pinned O_PATH descriptor cannot itself be chmodded on older glibc. The
    // procfs magic link names that same pinned object; it cannot be re-pointed.
    fs::set_permissions(
        format!("/proc/self/fd/{}", directory.as_raw_fd()),
        fs::Permissions::from_mode(mode),
    )
}

#[cfg(target_os = "macos")]
fn chmod_directory_handle(directory: &File, mode: u32) -> std::io::Result<()> {
    if unsafe { libc::fchmod(directory.as_raw_fd(), mode as libc::mode_t) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "macos"))
))]
fn chmod_directory_handle(directory: &File, mode: u32) -> std::io::Result<()> {
    if unsafe { libc::fchmod(directory.as_raw_fd(), mode as libc::mode_t) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Open a data-capable fd for the same directory pinned by a search/metadata fd.
/// Search-only directories owned by the current user are given back their owner-read
/// bit only for the pinned openat probe, then restored before fsyncing.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
fn directory_data_fd(directory: &File) -> std::io::Result<File> {
    let flags = libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_RDONLY;
    match openat_directory(directory, flags) {
        Ok(file) => Ok(file),
        Err(error) if error.raw_os_error() != Some(libc::EACCES) => Err(error),
        Err(error) => {
            let metadata = directory.metadata()?;
            let mode = metadata.permissions().mode() & 0o7777;
            if metadata.uid() != unsafe { libc::geteuid() } || mode & 0o400 != 0 {
                return Err(error);
            }
            chmod_directory_handle(directory, mode | 0o400)?;
            let opened = openat_directory(directory, flags);
            let restored = chmod_directory_handle(directory, mode);
            restored?;
            opened
        }
    }
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "macos"))
))]
fn directory_data_fd(directory: &File) -> std::io::Result<File> {
    let fd = unsafe { libc::dup(directory.as_raw_fd()) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn sync_directory(directory: &File) -> std::io::Result<()> {
    directory_data_fd(directory)?.sync_all()
}

#[cfg(windows)]
fn open_directory(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, SECURITY_ANONYMOUS,
            SECURITY_SQOS_PRESENT,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS);
    }
    let file = options.open(path)?;
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileType, FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_DISK,
        };
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(std::io::Error::other("expected a disk directory"));
        }
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::other("refusing to open a reparse point"));
        }
    }
    if !file.metadata()?.is_dir() {
        return Err(std::io::Error::other("expected a directory"));
    }
    Ok(file)
}

pub(crate) fn file_is_private(file: &File) -> bool {
    #[cfg(unix)]
    {
        file.metadata().is_ok_and(|meta| {
            meta.is_file()
                && meta.permissions().mode() & 0o077 == 0
                && !unix_acl::grants_beyond_owner(file, meta.uid()).unwrap_or(true)
        })
    }
    #[cfg(windows)]
    {
        windows::is_private(file).unwrap_or(false)
    }
}

#[cfg(windows)]
pub(crate) fn repair_private_owner(file: &File) -> std::io::Result<()> {
    windows::repair_private_owner(file)
}

#[cfg(windows)]
pub(crate) fn protect_file(path: &Path) -> std::io::Result<()> {
    windows::protect_file(path)
}

pub(crate) fn path_is_private(path: &Path) -> bool {
    open_regular_read(path).is_ok_and(|file| file_is_private(&file))
}

pub(crate) fn path_is_private_directory(path: &Path) -> bool {
    #[cfg(unix)]
    let opened = open_directory_search(path);
    #[cfg(windows)]
    let opened = open_directory(path);
    opened.is_ok_and(|file| {
        #[cfg(unix)]
        {
            file.metadata().is_ok_and(|meta| {
                meta.is_dir()
                    && meta.permissions().mode() & 0o077 == 0
                    && !unix_acl::grants_beyond_owner(&file, meta.uid()).unwrap_or(true)
            })
        }
        #[cfg(windows)]
        {
            windows::is_private(&file).unwrap_or(false)
        }
    })
}

/// Verify every directory in an absolute path as a real directory whose entry cannot be
/// replaced by another local user. Root-owned sticky shared directories such as `/tmp` are
/// acceptable because their sticky bit prevents replacement of entries owned by others.
pub(crate) fn trusted_canonical_directory_chain(path: &Path) -> std::io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "trusted directory chain is not absolute",
        ));
    }
    if path.components().any(|component| matches!(component, Component::ParentDir)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "trusted directory chain contains `..`",
        ));
    }
    let resolved = path.canonicalize()?;
    for directory in resolved.ancestors() {
        if !trusted_directory(directory)? {
            return Err(untrusted_directory(directory));
        }
    }
    #[cfg(unix)]
    validate_resolution_chain(path)?;
    #[cfg(windows)]
    for directory in path.ancestors() {
        if !trusted_directory(directory)? {
            return Err(untrusted_directory(directory));
        }
    }
    Ok(resolved)
}

#[cfg(unix)]
fn validate_resolution_chain(path: &Path) -> std::io::Result<()> {
    use std::collections::VecDeque;
    use std::ffi::OsString;

    fn components(path: &Path) -> VecDeque<OsString> {
        path.components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_os_string()),
                Component::ParentDir => Some(OsString::from("..")),
                Component::CurDir | Component::RootDir => None,
                Component::Prefix(_) => None,
            })
            .collect()
    }

    let mut pending = components(path);
    let mut current = PathBuf::from("/");
    let mut symlinks = 0_u32;
    while let Some(component) = pending.pop_front() {
        if component == ".." {
            current.pop();
            continue;
        }
        current.push(&component);
        let metadata = fs::symlink_metadata(&current)?;
        if metadata.file_type().is_symlink() {
            symlinks += 1;
            if symlinks > 40 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "too many symbolic links while validating a directory chain",
                ));
            }
            let owner = metadata.uid();
            if owner != 0 && owner != unsafe { libc::geteuid() } {
                return Err(untrusted_directory(&current));
            }
            if let Some(parent) = current.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                if !trusted_directory(parent)? {
                    return Err(untrusted_directory(parent));
                }
            }
            let target = fs::read_link(&current)?;
            current.pop();
            if target.is_absolute() {
                current = PathBuf::from("/");
            }
            let target_components: Vec<_> = components(&target).into_iter().collect();
            for component in target_components.into_iter().rev() {
                pending.push_front(component);
            }
            continue;
        }
        if !metadata.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                format!("directory ancestor is not a directory: {}", current.display()),
            ));
        }
        if !trusted_directory(&current)? {
            return Err(untrusted_directory(&current));
        }
    }
    Ok(())
}

fn untrusted_directory(directory: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("directory ancestor is writable or replaceable: {}", directory.display()),
    )
}

#[cfg(unix)]
fn trusted_directory(path: &Path) -> std::io::Result<bool> {
    let file = open_directory_search(path)?;
    let metadata = file.metadata()?;
    let mode = metadata.permissions().mode();
    let owner = metadata.uid();
    let trusted_owner = owner == 0 || owner == unsafe { libc::geteuid() };
    let sticky = mode & 0o1000 != 0;
    let writable_beyond_owner = mode & 0o022 != 0;
    Ok(trusted_owner
        && (!writable_beyond_owner || sticky)
        && !unix_acl::write_grants_beyond_owner(&file, owner).unwrap_or(true))
}

#[cfg(windows)]
fn trusted_directory(path: &Path) -> std::io::Result<bool> {
    windows::directory_is_trusted_ancestor(&open_directory(path)?)
}

/// True when `path` is already a directory only this user can use, so
/// `private_dir` would change nothing.
#[cfg(unix)]
pub(crate) fn is_private_dir(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_dir() && metadata.mode() & 0o7777 == 0o700 && metadata.uid() == unsafe { libc::geteuid() }
    })
}

#[cfg(windows)]
pub(crate) fn is_private_dir(_: &Path) -> bool {
    false
}

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    private_dir_io(path).map_err(io_error)
}

/// Private storage for the memory core. On Windows this may tighten inherited ACLs on
/// an owner-eligible existing directory; Codex reply paths use the stricter `private_dir`.
pub(crate) fn private_memory_dir(path: &Path) -> Result<()> {
    private_memory_dir_io(path).map_err(io_error)
}

/// Persist each new directory's link in its parent, not just its contents.
/// Directory fsync is supported on both Linux and macOS; no Linux-only flags.
#[cfg(unix)]
pub(crate) fn private_dir_io(path: &Path) -> std::io::Result<()> {
    private_dir_impl(path, true)
}

#[cfg(unix)]
pub(crate) fn private_dir_leaf_io(path: &Path) -> std::io::Result<()> {
    private_dir_impl(path, false)
}

#[cfg(unix)]
fn private_dir_impl(path: &Path, create_parents: bool) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let existing = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "private directory is a symlink",
            ))
        }
        Ok(metadata) => metadata.is_dir(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let mut sync_parent = false;
    if !existing {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| std::io::Error::other("missing directory parent"))?;
        if !parent.is_dir() {
            if !create_parents {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "private directory parent is missing",
                ));
            }
            private_dir_impl(parent, true)?;
        }
        sync_parent = true;
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                match fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => (),
                    _ => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    let directory = open_directory_search(path)?;
    let mode = directory.metadata()?.permissions().mode() & 0o700;
    chmod_directory_handle(&directory, mode)?;
    sync_directory(&directory)?;
    if sync_parent {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent = open_directory_search(parent)?;
            sync_directory(&parent)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn private_dir_io(path: &Path) -> std::io::Result<()> {
    windows::private_dir(path)
}

#[cfg(windows)]
pub(crate) fn private_dir_leaf_io(path: &Path) -> std::io::Result<()> {
    windows::private_dir_leaf(path)
}

#[cfg(unix)]
fn private_memory_dir_io(path: &Path) -> std::io::Result<()> {
    private_dir_io(path)
}

#[cfg(windows)]
fn private_memory_dir_io(path: &Path) -> std::io::Result<()> {
    windows::private_memory_dir(path)
}

pub(crate) fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    prepare_save(path, bytes)?
        .persist(path)
        .map_err(|error| io_error(error.error))?;
    Ok(())
}

pub(crate) fn save_durable(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        save(path, bytes)?;
        sync_published_parent(path)
    }
    #[cfg(windows)]
    {
        windows::persist_write_through(prepare_save(path, bytes)?, path).map_err(io_error)
    }
}

/// Confirm the directory entry for a file whose contents were synced before rename.
#[cfg(unix)]
pub(crate) fn sync_published_parent(path: &Path) -> Result<()> {
    #[cfg(test)]
    if FAIL_SAVE_SYNC.replace(false) {
        return Err(io_error(std::io::Error::other(
            "injected post-rename directory fsync failure",
        )));
    }
    parent_directory(path)?.sync_all().map_err(io_error)
}

#[cfg(unix)]
pub(crate) fn parent_directory(path: &Path) -> Result<File> {
    let parent = path.parent().ok_or_else(|| bad("missing parent"))?;
    let directory = open_directory_search(parent).map_err(io_error)?;
    directory_data_fd(&directory).map_err(io_error)
}

#[cfg(all(unix, test))]
thread_local! {
    pub(crate) static FAIL_SAVE_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FAIL_RETIRE_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Remove a record after its delivery or mutation is durable.
#[cfg(unix)]
pub(crate) fn retire(path: &Path) -> Result<()> {
    let parent = parent_directory(path)?;
    parent.sync_all().map_err(io_error)?;
    // Keep the bytes available for rollback after unlink without retaining a copy in memory.
    let mut original = open_regular_read(path).map_err(io_error)?;
    fs::remove_file(path).map_err(io_error)?;
    let flushed = parent.sync_all();
    #[cfg(test)]
    let flushed = if FAIL_RETIRE_SYNC.with(|fail| fail.replace(false)) {
        Err(std::io::Error::other("injected retirement directory fsync failure"))
    } else {
        flushed
    };
    if let Err(error) = flushed {
        let mut bytes = Vec::new();
        original.read_to_end(&mut bytes).map_err(io_error)?;
        save_durable(path, &bytes)?;
        return Err(io_error(error));
    }
    Ok(())
}

/// Commit removal from the active namespace before discarding the file.
#[cfg(windows)]
pub(crate) fn retire(path: &Path) -> Result<()> {
    let mut retired_name = path.as_os_str().to_owned();
    retired_name.push(".retired");
    let retired = Path::new(&retired_name);
    windows::move_write_through(path, retired).map_err(io_error)?;
    // Once retired, cleanup cannot change whether the record is retried.
    let _ = fs::remove_file(retired);
    Ok(())
}

pub(crate) fn prepare_save(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let parent = path.parent().ok_or_else(|| bad("missing parent"))?;
    #[cfg(unix)]
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
    #[cfg(windows)]
    let mut temp = windows::private_temp_file(parent).map_err(io_error)?;
    #[cfg(unix)]
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(io_error)?;
    temp.write_all(bytes).map_err(io_error)?;
    temp.as_file().sync_all().map_err(io_error)?;
    Ok(temp)
}

pub(crate) fn lock(path: &Path) -> Result<File> {
    #[cfg(unix)]
    let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).mode(0o600)
        .open(path).map_err(io_error)?;
    #[cfg(windows)]
    let file = open_private_lock(path).map_err(io_error)?;
    file.lock_exclusive().map_err(io_error)?;
    Ok(file)
}


#[cfg(windows)]
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<File> {
    windows::create_private_file(path)
}

#[cfg(windows)]
pub(crate) fn create_private_tempdir(path: &Path) -> std::io::Result<PrivateTempDir> {
    windows::private_temp_dir(path)
}

#[cfg(windows)]
pub(crate) fn open_private_lock(path: &Path) -> std::io::Result<File> {
    windows::open_private(path, false)
}

#[cfg(windows)]
pub(crate) fn open_private_append(path: &Path) -> std::io::Result<File> {
    windows::open_private(path, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[cfg(unix)]
    struct ModeRestore {
        path: PathBuf,
        mode: u32,
    }

    #[cfg(unix)]
    impl ModeRestore {
        fn new(path: &Path, mode: u32) -> Self {
            let original = fs::metadata(path).unwrap().permissions().mode() & 0o7777;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            Self { path: path.to_path_buf(), mode: original }
        }

        fn mode(&self) -> u32 {
            fs::metadata(&self.path).unwrap().permissions().mode() & 0o7777
        }
    }

    #[cfg(unix)]
    impl Drop for ModeRestore {
        fn drop(&mut self) {
            fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode)).unwrap();
        }
    }

    #[test]
    fn regular_read_accepts_files_and_rejects_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        fs::write(&path, "record").unwrap();

        let mut contents = String::new();
        open_regular_read(&path).unwrap().read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "record");
        assert!(open_regular_read(dir.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn regular_read_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record");
        let symlink = dir.path().join("symlink");
        fs::write(&record, "record").unwrap();
        std::os::unix::fs::symlink(record, &symlink).unwrap();
        assert!(open_regular_read(&symlink).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn trusted_canonical_directory_chain_accepts_a_user_owned_link_in_a_private_parent() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let home = target.join("home");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&home).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let validated = trusted_canonical_directory_chain(&link.join("home")).unwrap();
        assert_eq!(validated, home.canonicalize().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn trusted_canonical_directory_chain_resolves_chained_intermediate_links() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("real-home");
        let links = dir.path().join("links");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&links).unwrap();
        let intermediate = links.join("intermediate");
        std::os::unix::fs::symlink(&home, &intermediate).unwrap();
        let outer = dir.path().join("outer");
        std::os::unix::fs::symlink(&intermediate, &outer).unwrap();

        let validated = trusted_canonical_directory_chain(&outer).unwrap();
        assert_eq!(validated, home.canonicalize().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn trusted_canonical_directory_chain_accepts_a_search_only_ancestor() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let traverse = dir.path().join("traverse");
        let home = traverse.join("home");
        fs::create_dir(&traverse).unwrap();
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&traverse, fs::Permissions::from_mode(0o111)).unwrap();

        let result = trusted_canonical_directory_chain(&home);
        fs::set_permissions(&traverse, fs::Permissions::from_mode(0o700)).unwrap();
        let validated = result.unwrap();
        assert_eq!(validated, home.canonicalize().unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn trusted_canonical_directory_chain_rejects_an_unsafe_acl_on_a_search_only_ancestor() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let traverse = dir.path().join("traverse");
        let home = traverse.join("home");
        fs::create_dir(&traverse).unwrap();
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&traverse, fs::Permissions::from_mode(0o111)).unwrap();
        let status = std::process::Command::new("chmod")
            .args(["+a", "nobody allow add_file"])
            .arg(&traverse)
            .status()
            .unwrap();
        assert!(status.success(), "chmod could not write the search-only ACL fixture");

        let result = trusted_canonical_directory_chain(&home);
        let _ = std::process::Command::new("chmod")
            .args(["-a#", "0"])
            .arg(&traverse)
            .status();
        fs::set_permissions(&traverse, fs::Permissions::from_mode(0o700)).unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("writable or replaceable"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn trusted_canonical_directory_chain_rejects_writable_home_below_a_search_only_ancestor() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let traverse = dir.path().join("traverse");
        let home = traverse.join("home");
        fs::create_dir(&traverse).unwrap();
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&traverse, fs::Permissions::from_mode(0o111)).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o777)).unwrap();

        let result = trusted_canonical_directory_chain(&home);
        fs::set_permissions(&traverse, fs::Permissions::from_mode(0o700)).unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("writable or replaceable"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn trusted_canonical_directory_chain_rejects_an_intermediate_link_in_writable_storage() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("real-home");
        let shared = dir.path().join("shared");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let intermediate = shared.join("intermediate");
        std::os::unix::fs::symlink(&home, &intermediate).unwrap();
        let outer = dir.path().join("outer");
        std::os::unix::fs::symlink(&intermediate, &outer).unwrap();

        let error = trusted_canonical_directory_chain(&outer).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("writable or replaceable"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_creation_syncs_an_owner_writable_search_only_parent() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("home");
        fs::create_dir(&parent).unwrap();
        let restore = ModeRestore::new(&parent, 0o300);
        let private = parent.join(".everett");

        private_dir_io(&private).unwrap();

        assert_eq!(restore.mode(), 0o300, "parent fsync changed the search-only mode");
        assert_eq!(fs::metadata(&private).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(path_is_private_directory(&private));
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_repair_accepts_search_only_leaf_and_parent() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("home");
        let private = parent.join(".everett");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&private).unwrap();
        let restore_leaf = ModeRestore::new(&private, 0o300);
        let restore_parent = ModeRestore::new(&parent, 0o111);

        private_dir_io(&private).unwrap();

        assert_eq!(restore_leaf.mode(), 0o300, "repair changed the leaf owner bits");
        assert_eq!(restore_parent.mode(), 0o111, "repair changed the parent mode");
        assert!(path_is_private_directory(&private));
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_repair_never_changes_a_symlink_target() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o777)).unwrap();
        let symlink = dir.path().join("symlink");
        std::os::unix::fs::symlink(&target, &symlink).unwrap();

        assert!(private_dir_io(&symlink).is_err(), "private repair followed a symlink");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o777);
    }

    #[cfg(unix)]
    #[test]
    fn directory_probe_rejects_a_fifo_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        let path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(
            unsafe { libc::mkfifo(path.as_ptr(), 0o600) },
            0,
            "{}",
            std::io::Error::last_os_error()
        );

        let (tx, rx) = mpsc::channel();
        let probe_path = fifo.clone();
        let probe = std::thread::spawn(move || {
            let _ = tx.send(path_is_private_directory(&probe_path));
        });
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(private) => assert!(!private),
            Err(error) => {
                let raw = CString::new(fifo.as_os_str().as_bytes()).unwrap();
                let writer = unsafe { libc::open(raw.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
                if writer >= 0 {
                    unsafe { libc::close(writer) };
                }
                let _ = probe.join();
                panic!("directory probe blocked on a FIFO: {error}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_probe_requires_a_private_real_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        fs::create_dir(&private).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(path_is_private_directory(&private));
        fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!path_is_private_directory(&private));
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        let symlink = dir.path().join("symlink");
        std::os::unix::fs::symlink(&private, &symlink).unwrap();
        assert!(!path_is_private_directory(&symlink));
        let file = dir.path().join("file");
        fs::write(&file, "not a directory").unwrap();
        assert!(!path_is_private_directory(&file));
    }
}
