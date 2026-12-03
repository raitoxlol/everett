use std::{fs, io, path::Path, time::SystemTime};

/// Metadata for a regular file. The identity detects atomic replacement even
/// when the new file has the same length and modification time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileVersion {
    volume: u64,
    file_id: u128,
    len: u64,
    modified: SystemTime,
    changed: (i64, i64),
}

impl FileVersion {
    #[cfg(unix)]
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;

        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        Ok(Self {
            volume: meta.dev(),
            file_id: meta.ino().into(),
            len: meta.len(),
            modified: meta.modified()?,
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    #[cfg(windows)]
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        use std::{mem::size_of_val, os::windows::io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_ID_INFO,
        };

        let file: fs::File = crate::storage::open_regular_read(path)?;
        let meta = file.metadata()?;
        let mut id = FILE_ID_INFO::default();
        let mut basic = FILE_BASIC_INFO::default();
        // The file owns the handle and both buffers match their information classes.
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
            return Err(io::Error::other("file version is unavailable"));
        }
        Ok(Self {
            volume: id.VolumeSerialNumber,
            file_id: u128::from_le_bytes(id.FileId.Identifier),
            len: meta.len(),
            modified: meta.modified()?,
            changed: (basic.ChangeTime, 0),
        })
    }
}
