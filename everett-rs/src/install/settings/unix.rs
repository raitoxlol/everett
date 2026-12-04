use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{
    accessat, fstat, mkdirat, open, openat, statat, unlinkat, Access, AtFlags, FileType, Mode, OFlags,
};
use rustix::io::Errno;

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

pub(super) struct Directory(File);

#[cfg(test)]
thread_local! {
    pub(super) static HANDLE_PATH_UNAVAILABLE: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
    pub(super) static SYNC_FAILURE_AT: std::cell::Cell<Option<PathBuf>> = const {
        std::cell::Cell::new(None)
    };
    pub(super) static SYNC_FAILURE_AFTER: std::cell::Cell<Option<usize>> = const {
        std::cell::Cell::new(None)
    };
}

impl Directory {
    pub(super) fn open_or_create(path: &Path) -> io::Result<Self> {
        let directory = Self::open_or_mkdir(path)?;
        directory.sync_ancestors()?;
        Ok(directory)
    }

    fn open_or_mkdir(path: &Path) -> io::Result<Self> {
        // Resolve existing aliases as part of the open. Work below the returned
        // handle, even if an ancestor is renamed or replaced later.
        match open(path, DIRECTORY, Mode::empty()) {
            Ok(file) => return Ok(Self(file.into())),
            Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        let (Some(parent), Some(name)) = (path.parent(), path.components().next_back()) else {
            return Err(Errno::NOENT.into());
        };
        let parent = Self::open_or_mkdir(parent)?;
        let name = name.as_os_str();
        match mkdirat(&parent.0, name, Mode::from_raw_mode(0o777)) {
            Ok(()) => {}
            Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        let file = openat(&parent.0, name, DIRECTORY | OFlags::NOFOLLOW, Mode::empty())?;
        Ok(Self(file.into()))
    }

    pub(super) fn path(&self, requested: &Path) -> io::Result<PathBuf> {
        let selected = self.0.metadata()?;
        if selected.nlink() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "profile directory was removed",
            ));
        }
        // If the handle-to-path API is unavailable, verify that the resolved
        // name still identifies the same directory. Keep using the first handle.
        if let Ok(path) = Self::handle_path(&self.0) {
            return Ok(path);
        }
        let path = requested.canonicalize()?;
        let found = path.metadata()?;
        if (found.dev(), found.ino()) != (selected.dev(), selected.ino()) {
            return Err(io::Error::other(
                "profile directory changed while opening it",
            ));
        }
        Ok(path)
    }

    fn handle_path(_directory: &File) -> io::Result<PathBuf> {
        #[cfg(test)]
        if HANDLE_PATH_UNAVAILABLE.get() {
            return Err(Errno::NOENT.into());
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::fd::AsRawFd;
            std::fs::read_link(format!("/proc/self/fd/{}", _directory.as_raw_fd()))
        }
        #[cfg(target_vendor = "apple")]
        {
            use std::ffi::{CStr, OsStr};
            use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};

            let mut buffer = [0; libc::MAXPATHLEN as usize];
            // F_GETPATH writes a NUL-terminated path into a MAXPATHLEN buffer.
            let result = unsafe {
                libc::fcntl(_directory.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr())
            };
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
            let path = unsafe { CStr::from_ptr(buffer.as_ptr()) };
            Ok(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot resolve an opened profile directory on this platform",
            ))
        }
    }

    pub(super) fn identifies_path(&self, path: &Path) -> io::Result<bool> {
        let named = File::from(open(path, DIRECTORY | OFlags::NOFOLLOW, Mode::empty())?);
        self.same_file(&self.0, &named)
    }

    pub(super) fn verify_path(&self, path: &Path) -> io::Result<()> {
        if self.identifies_path(path)? && self.path(path)? == path {
            return Ok(());
        }
        Err(io::Error::other(
            "pathname no longer identifies the opened directory",
        ))
    }

    pub(super) fn same_file(&self, left: &File, right: &File) -> io::Result<bool> {
        let (left, right) = (left.metadata()?, right.metadata()?);
        Ok((left.dev(), left.ino()) == (right.dev(), right.ino()))
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        #[cfg(test)]
        if SYNC_FAILURE_AFTER.with(|remaining| match remaining.get() {
            Some(0) => {
                remaining.set(None);
                true
            }
            Some(count) => {
                remaining.set(Some(count - 1));
                false
            }
            None => false,
        }) {
            return Err(Errno::IO.into());
        }
        Self::sync_directory(&self.0)
    }

    pub(super) fn sync_ancestors(&self) -> io::Result<()> {
        // A previous process may have created these entries and stopped before
        // syncing them. Flush the opened profile's ancestry on every attempt.
        let mut child = self.0.try_clone()?;
        let mut relative = PathBuf::from("..");
        loop {
            let parent = match openat(&child, &relative, DIRECTORY, Mode::empty()) {
                Ok(parent) => File::from(parent),
                Err(Errno::ACCESS) => {
                    // A search-only parent can be traversed but cannot have
                    // received a new entry from this installer. Keep walking
                    // from the last readable directory to sync higher parents.
                    accessat(&child, &relative, Access::EXEC_OK, AtFlags::EACCESS)?;
                    if !matches!(
                        accessat(&child, &relative, Access::WRITE_OK, AtFlags::EACCESS),
                        Err(Errno::ACCESS | Errno::ROFS)
                    ) {
                        return Err(Errno::ACCESS.into());
                    }
                    let above = relative.join("..");
                    let here = statat(&child, &relative, AtFlags::empty())?;
                    let there = statat(&child, &above, AtFlags::empty())?;
                    if (here.st_dev, here.st_ino) == (there.st_dev, there.st_ino) {
                        return Ok(());
                    }
                    relative = above;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            if self.same_file(&child, &parent)? {
                return Ok(());
            }
            Self::sync_directory(&parent)?;
            child = parent;
            relative = PathBuf::from("..");
        }
    }

    fn sync_directory(directory: &File) -> io::Result<()> {
        #[cfg(test)]
        if SYNC_FAILURE_AT.with(|target| {
            let path = target.take();
            if path.is_some() && Self::handle_path(directory).ok() == path {
                true
            } else {
                target.set(path);
                false
            }
        }) {
            return Err(Errno::IO.into());
        }
        directory.sync_all()
    }

    pub(super) fn lock(&mut self) -> io::Result<()> {
        fs2::FileExt::try_lock_exclusive(&self.0)
    }

    pub(super) fn read(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        match openat(&self.0, name, flags, Mode::empty()) {
            Ok(file) => Ok(file.into()),
            Err(Errno::LOOP) => Err(io::Error::other("refusing to follow a symlink")),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn read_for_move(&self, name: &str) -> io::Result<File> {
        self.read(name)
    }

    pub(super) fn verify_file(&self, name: &str) -> io::Result<()> {
        let entry = statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(entry.st_mode) != FileType::RegularFile {
            return Err(io::Error::other("expected a regular file"));
        }
        Ok(())
    }

    pub(super) fn create(&self, name: &str) -> io::Result<File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR)?.into())
    }

    pub(super) fn rename(&self, _file: &File, name: &str, destination: &str) -> io::Result<()> {
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple",
            target_os = "redox"
        ))]
        {
            use rustix::fs::{renameat_with, RenameFlags};
            Ok(renameat_with(
                &self.0,
                name,
                &self.0,
                destination,
                RenameFlags::NOREPLACE,
            )?)
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple",
            target_os = "redox"
        )))]
        {
            let _ = (name, destination);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "atomic no-replace rename is unavailable on this platform",
            ))
        }
    }

    pub(super) fn replace(&self, _file: &File, name: &str, destination: &str) -> io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        {
            use rustix::fs::{renameat_with, RenameFlags};
            Ok(renameat_with(
                &self.0,
                name,
                &self.0,
                destination,
                RenameFlags::EXCHANGE,
            )?)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        {
            let _ = (name, destination);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "atomic settings exchange is unavailable on this platform",
            ))
        }
    }

    pub(super) fn retract(&self, file: &File, live: &str, recovery: &str) -> io::Result<bool> {
        let staged = fstat(file)?;
        let owns = |name| match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(entry) => Ok(entry.st_dev == staged.st_dev && entry.st_ino == staged.st_ino),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(io::Error::from(error)),
        };
        if !owns(live)? {
            return Ok(false);
        }
        // Keep the retracted inode reachable for writers that opened it
        // after publication. If the move caught a competing rename, restore
        // that entry only when its live name is free.
        self.rename(file, live, recovery)?;
        let restored_competitor =
            matches!(owns(recovery), Ok(false)) && self.rename(file, recovery, live).is_ok();
        Ok(!restored_competitor)
    }

    pub(super) fn discard(&self, _file: &File, name: &str) {
        let _ = unlinkat(&self.0, name, AtFlags::empty());
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        // A child can inherit the descriptor until exec, so unlock before closing it.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_directory_releases_lock_even_if_handle_is_inherited() {
        let profile = tempfile::tempdir().unwrap();
        let mut directory = Directory::open_or_create(profile.path()).unwrap();
        directory.lock().unwrap();

        let inherited = directory.0.try_clone().unwrap();
        let mut next = Directory::open_or_create(profile.path()).unwrap();
        assert!(next.lock().is_err());
        drop(directory);
        next.lock().unwrap();
        drop(inherited);
    }
}
