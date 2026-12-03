use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{fstat, mkdirat, open, openat, statat, unlinkat, AtFlags, Mode, OFlags};
use rustix::io::Errno;

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

pub(super) struct Directory(File);

#[cfg(test)]
thread_local! {
    pub(super) static SYNC_FAILURE_AFTER: std::cell::Cell<Option<usize>> = const {
        std::cell::Cell::new(None)
    };
}

impl Directory {
    pub(super) fn open_or_create(path: &Path) -> io::Result<Self> {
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
        let parent = Self::open_or_create(parent)?;
        let name = name.as_os_str();
        match mkdirat(&parent.0, name, Mode::from_raw_mode(0o777)) {
            Ok(()) => parent.sync()?,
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
        if let Ok(path) = self.handle_path() {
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

    fn handle_path(&self) -> io::Result<PathBuf> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::fd::AsRawFd;
            std::fs::read_link(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
        }
        #[cfg(target_vendor = "apple")]
        {
            use std::ffi::{CStr, OsStr};
            use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};

            let mut buffer = [0; libc::MAXPATHLEN as usize];
            // F_GETPATH writes a NUL-terminated path into a MAXPATHLEN buffer.
            let result =
                unsafe { libc::fcntl(self.0.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) };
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

    pub(super) fn verify_path(&self, path: &Path) -> io::Result<()> {
        let named = File::from(open(path, DIRECTORY | OFlags::NOFOLLOW, Mode::empty())?);
        if self.same_file(&self.0, &named)? && self.path(path)? == path {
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
        self.0.sync_all()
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

    pub(super) fn retract(&self, file: &File, staging: &str, live: &str) -> io::Result<()> {
        let staged = fstat(file)?;
        let owns = |name| match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(entry) => Ok(entry.st_dev == staged.st_dev && entry.st_ino == staged.st_ino),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(io::Error::from(error)),
        };
        if !owns(live)? {
            return Ok(());
        }
        // Move aside the actual live entry before deciding whether to remove it.
        // A writer that raced the identity check keeps its file, even if restoring
        // the original name would overwrite another writer's publication.
        self.rename(file, live, staging)?;
        if owns(staging)? {
            unlinkat(&self.0, staging, AtFlags::empty())?;
        } else if let Err(error) = self.rename(file, staging, live) {
            self.sync()?;
            return Err(io::Error::other(format!(
                "concurrent settings retained at {staging}: {error}"
            )));
        }
        self.sync()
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
