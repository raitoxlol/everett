use std::{fs, io, path::Path, time::SystemTime};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FileRevision {
    kind: fs::FileType,
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(windows)]
    identity: (u64, [u8; 16]),
    #[cfg(windows)]
    changed: i64,
    #[cfg(windows)]
    attributes: u32,
}

impl FileRevision {
    pub(crate) fn read(path: &Path) -> io::Result<Option<Self>> {
        match Self::read_existing(path) {
            Ok(revision) => Ok(Some(revision)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn read_regular(path: &Path) -> Option<Self> {
        Self::read(path)
            .ok()?
            .filter(|revision| revision.kind.is_file())
    }

    #[cfg(unix)]
    fn read_existing(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;

        let metadata = fs::symlink_metadata(path)?;
        Ok(Self {
            kind: metadata.file_type(),
            len: metadata.len(),
            modified: metadata.modified()?,
            identity: (metadata.dev(), metadata.ino()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    #[cfg(windows)]
    fn read_existing(path: &Path) -> io::Result<Self> {
        use std::{mem::size_of_val, os::windows::io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_ID_INFO,
        };

        let file = super::open_regular_read(path)?;
        let metadata = file.metadata()?;
        let mut id = FILE_ID_INFO::default();
        let mut basic = FILE_BASIC_INFO::default();
        // The file owns the handle, and each buffer matches its information class.
        let available = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut id as *mut FILE_ID_INFO).cast(),
                size_of_val(&id) as u32,
            ) != 0
                && GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileBasicInfo,
                    (&mut basic as *mut FILE_BASIC_INFO).cast(),
                    size_of_val(&basic) as u32,
                ) != 0
        };
        if !available {
            return Err(io::Error::last_os_error());
        }
        if basic.ChangeTime == 0 || id.FileId.Identifier == [0; 16] {
            return Err(io::Error::other("file revision is unavailable"));
        }
        Ok(Self {
            kind: metadata.file_type(),
            len: metadata.len(),
            modified: metadata.modified()?,
            identity: (id.VolumeSerialNumber, id.FileId.Identifier),
            changed: basic.ChangeTime,
            attributes: basic.FileAttributes,
        })
    }
}
