use std::fs::{self, File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

mod file_version;
pub(crate) use file_version::FileVersion;

#[cfg(unix)]
mod unix_acl;
#[cfg(windows)]
mod windows;

#[cfg(all(windows, test))]
pub(crate) use windows::write_legacy_outgoing_fixture;
use std::path::Path;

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

fn open_directory(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    #[cfg(windows)]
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
    #[cfg(windows)]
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
    open_directory(path).is_ok_and(|file| {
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

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    private_dir_io(path).map_err(io_error)
}

/// Persist each new directory's link in its parent, not just its contents.
/// Directory fsync is supported on both Linux and macOS; no Linux-only flags.
#[cfg(unix)]
pub(crate) fn private_dir_io(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if !path.is_dir() {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| std::io::Error::other("missing directory parent"))?;
        if !parent.is_dir() {
            private_dir_io(parent)?;
        }
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => (),
            Err(e) => return Err(e),
        }
    }
    let mode = fs::metadata(path)?.permissions().mode() & 0o700;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    File::open(path)?.sync_all()?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn private_dir_io(path: &Path) -> std::io::Result<()> {
    windows::private_dir(path)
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
    File::open(path.parent().ok_or_else(|| bad("missing parent"))?).map_err(io_error)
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

fn prepare_save(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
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
