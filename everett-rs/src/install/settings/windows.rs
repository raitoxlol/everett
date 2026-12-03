use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle},
};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileRenameInformation, FileRenameInformationEx, NtCreateFile, NtSetInformationFile,
    FILE_CREATE, FILE_DELETE_ON_CLOSE, FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
    FILE_OPEN_REPARSE_POINT, FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS,
    FILE_SYNCHRONOUS_IO_NONALERT, FILE_WRITE_THROUGH, NTCREATEFILE_CREATE_DISPOSITION,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ACCESS_RIGHTS,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_NAME_NORMALIZED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TYPE_DISK, SYNCHRONIZE, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const SHARE_ALL: FILE_SHARE_MODE = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

pub(super) struct Directory {
    lock: Option<File>,
    file: File,
}

impl Directory {
    pub(super) fn open_or_create(path: &Path) -> io::Result<Self> {
        // Resolve existing junctions and symlinks in this open. OPEN_REPARSE_POINT
        // would only affect the final component, so use it on handle-relative
        // opens of single, untrusted children below the selected directory.
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                    return Err(error);
                };
                Self::open_or_create(parent)?.open_child(
                    name,
                    FILE_GENERIC_READ,
                    FILE_OPEN_IF,
                    FILE_DIRECTORY_FILE | FILE_WRITE_THROUGH,
                    SHARE_ALL,
                )?
            }
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(
                "expected a directory without a reparse point",
            ));
        }
        Ok(Self { lock: None, file })
    }

    pub(super) fn path(&self, _requested: &Path) -> io::Result<PathBuf> {
        let mut buffer = vec![0; 260];
        loop {
            // The handle and writable UTF-16 buffer live through the call.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    self.file.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            } as usize;
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            if len < buffer.len() {
                return Ok(PathBuf::from(OsString::from_wide(&buffer[..len])));
            }
            buffer.resize(len + 1, 0);
        }
    }

    pub(super) fn verify_path(&self, path: &Path) -> io::Result<()> {
        let named = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        if self.same_file(&self.file, &named)? && self.path(path)? == path {
            return Ok(());
        }
        Err(io::Error::other(
            "pathname no longer identifies the opened directory",
        ))
    }

    pub(super) fn same_file(&self, left: &File, right: &File) -> io::Result<bool> {
        fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // The handle and writable output live through the call.
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ))
        }
        Ok(identity(left)? == identity(right)?)
    }

    pub(super) fn lock(&mut self) -> io::Result<()> {
        self.lock = Some(self.open_child(
            OsStr::new(".everett-install.lock"),
            DELETE | SYNCHRONIZE,
            FILE_CREATE,
            FILE_DELETE_ON_CLOSE,
            0,
        )?);
        Ok(())
    }

    fn open_child(
        &self,
        name: &OsStr,
        access: FILE_ACCESS_RIGHTS,
        disposition: NTCREATEFILE_CREATE_DISPOSITION,
        options: u32,
        sharing: FILE_SHARE_MODE,
    ) -> io::Result<File> {
        let mut wide: Vec<u16> = name.encode_wide().collect();
        let length = u16::try_from(wide.len() * size_of::<u16>()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "settings file name is too long",
            )
        })?;
        let mut name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: wide.as_mut_ptr(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.file.as_raw_handle(),
            ObjectName: &mut name,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: null_mut(),
            SecurityQualityOfService: null_mut(),
        };
        let mut handle = null_mut();
        let mut status = IO_STATUS_BLOCK::default();
        // The directory and name are live for this synchronous call.
        nt_result(unsafe {
            NtCreateFile(
                &mut handle,
                access,
                &attributes,
                &mut status,
                std::ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                sharing,
                disposition,
                options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                null_mut(),
                0,
            )
        })?;
        // A successful open transfers ownership of the file handle.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    pub(super) fn read(&self, name: &str) -> io::Result<File> {
        self.read_child(name, FILE_GENERIC_READ, SHARE_ALL, 0)
    }

    pub(super) fn read_for_move(&self, name: &str) -> io::Result<File> {
        self.read_child(
            name,
            FILE_GENERIC_READ | DELETE,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            FILE_WRITE_THROUGH,
        )
    }

    fn read_child(
        &self,
        name: &str,
        access: FILE_ACCESS_RIGHTS,
        sharing: FILE_SHARE_MODE,
        options: u32,
    ) -> io::Result<File> {
        let file = self.open_child(OsStr::new(name), access, FILE_OPEN, options, sharing)?;
        // Query the opened handle before reading it.
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(io::Error::other("expected a disk file"));
        }
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(
                "refusing to follow a symlink or reparse point",
            ));
        }
        Ok(file)
    }

    pub(super) fn create(&self, name: &str) -> io::Result<File> {
        // NTFS flushes namespace changes made through a write-through handle,
        // including a rename of this file into the settings or backup name.
        self.open_child(
            OsStr::new(name),
            FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE,
            FILE_CREATE,
            FILE_WRITE_THROUGH,
            SHARE_ALL,
        )
    }

    pub(super) fn rename(&self, file: &File, _name: &str, destination: &str) -> io::Result<()> {
        self.rename_file(file, destination, 0)
    }

    pub(super) fn replace(&self, file: &File, _name: &str, destination: &str) -> io::Result<()> {
        self.rename_file(
            file,
            destination,
            FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS,
        )
    }

    fn rename_file(&self, file: &File, destination: &str, flags: u32) -> io::Result<()> {
        // FILE_RENAME_INFORMATION with room for a settings filename and backup suffix.
        #[repr(C)]
        struct RenameInformation {
            flags: u32,
            root_directory: HANDLE,
            name_length: u32,
            name: [u16; 64],
        }
        let mut info = RenameInformation {
            flags,
            root_directory: self.file.as_raw_handle(),
            name_length: 0,
            name: [0; 64],
        };
        for (index, unit) in destination.encode_utf16().enumerate() {
            *info.name.get_mut(index).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "settings file name is too long",
                )
            })? = unit;
            info.name_length += size_of::<u16>() as u32;
        }
        // Both handles and the inline rename buffer live through the call.
        nt_result(unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut IO_STATUS_BLOCK::default(),
                (&raw const info).cast(),
                size_of::<RenameInformation>() as u32,
                if flags == 0 {
                    FileRenameInformation
                } else {
                    FileRenameInformationEx
                },
            )
        })
    }

    pub(super) fn discard(&self, file: &File, _name: &str) {
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // The file and disposition buffer live through the call.
        unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            );
        }
    }
}

fn nt_result(status: NTSTATUS) -> io::Result<()> {
    if status >= 0 {
        Ok(())
    } else {
        // This conversion takes a status value and needs no handle or buffer.
        Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ))
    }
}
