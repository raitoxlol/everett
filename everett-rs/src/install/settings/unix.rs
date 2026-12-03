use std::fs::File;
use std::io;
use std::path::Path;

use rustix::fs::{open, openat, renameat, unlinkat, AtFlags, Mode, OFlags};
use rustix::io::Errno;

pub(super) struct Directory(File);

impl Directory {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(Self(open(path, flags, Mode::empty())?.into()))
    }

    pub(super) fn read(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        match openat(&self.0, name, flags, Mode::empty()) {
            Ok(file) => Ok(file.into()),
            Err(Errno::LOOP) => Err(io::Error::other("refusing to follow a symlink")),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn create(&self, name: &str) -> io::Result<File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR)?.into())
    }

    pub(super) fn rename(&self, _file: &File, name: &str, destination: &str) -> io::Result<()> {
        Ok(renameat(&self.0, name, &self.0, destination)?)
    }

    pub(super) fn discard(&self, _file: &File, name: &str) {
        let _ = unlinkat(&self.0, name, AtFlags::empty());
    }
}
