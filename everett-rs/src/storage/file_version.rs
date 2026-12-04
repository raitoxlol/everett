use std::{fs, io, path::Path, time::SystemTime};

/// Metadata for a regular file. The identity detects atomic replacement even
/// when the new file has the same length and modification time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileVersion {
    kind: fs::FileType,
    #[cfg(windows)]
    attributes: u32,
    volume: u64,
    file_id: u128,
    len: u64,
    modified: SystemTime,
    changed: (i64, i64),
}

impl FileVersion {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_file() {
                return Err(io::Error::other("expected a regular file"));
            }
            Self::from_metadata(&metadata)
        }
        #[cfg(windows)]
        {
            Self::from_file(&super::open_regular_read(path)?)
        }
    }

    /// An absent queue is a stable revision. On Unix, track nonregular entries
    /// too so replacement during a snapshot cannot go undetected.
    pub(crate) fn read_entry(path: &Path) -> io::Result<Option<Self>> {
        #[cfg(unix)]
        let revision = fs::symlink_metadata(path).and_then(|metadata| Self::from_metadata(&metadata));
        #[cfg(windows)]
        let revision = Self::read(path);
        match revision {
            Ok(version) => Ok(Some(version)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[cfg(windows)]
    pub(crate) fn same_file_and_len(&self, other: &Self) -> bool {
        self.volume == other.volume && self.file_id == other.file_id && self.len == other.len
    }

    #[cfg(unix)]
    pub(crate) fn from_file(file: &fs::File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        Self::from_metadata(&metadata)
    }

    #[cfg(unix)]
    fn from_metadata(meta: &fs::Metadata) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;

        Ok(Self {
            kind: meta.file_type(),
            volume: meta.dev(),
            file_id: meta.ino().into(),
            len: meta.len(),
            modified: meta.modified()?,
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    #[cfg(windows)]
    pub(crate) fn from_file(file: &fs::File) -> io::Result<Self> {
        use std::{
            mem::size_of_val,
            os::windows::{fs::MetadataExt, io::AsRawHandle},
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_BASIC_INFO, FILE_ID_INFO,
        };

        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("expected a regular file"));
        }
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
            kind: meta.file_type(),
            attributes: meta.file_attributes(),
            volume: id.VolumeSerialNumber,
            file_id: u128::from_le_bytes(id.FileId.Identifier),
            len: meta.len(),
            modified: meta.modified()?,
            changed: (basic.ChangeTime, 0),
        })
    }
}
