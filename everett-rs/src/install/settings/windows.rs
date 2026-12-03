use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle},
};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileRenameInformation, NtCreateFile, NtSetInformationFile, FILE_CREATE, FILE_OPEN,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_DISPOSITION,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileType, SetFileInformationByHandle, DELETE, FILE_ACCESS_RIGHTS,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

pub(super) struct Directory(File);

impl Directory {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(
                "expected a directory without a reparse point",
            ));
        }
        Ok(Self(file))
    }

    fn open_child(
        &self,
        name: &str,
        access: FILE_ACCESS_RIGHTS,
        disposition: NTCREATEFILE_CREATE_DISPOSITION,
    ) -> io::Result<File> {
        let mut wide: Vec<u16> = name.encode_utf16().collect();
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
            RootDirectory: self.0.as_raw_handle(),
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
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                disposition,
                FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                null_mut(),
                0,
            )
        })?;
        // A successful open transfers ownership of the file handle.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    pub(super) fn read(&self, name: &str) -> io::Result<File> {
        let file = self.open_child(name, FILE_GENERIC_READ, FILE_OPEN)?;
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
        self.open_child(name, FILE_GENERIC_WRITE | DELETE, FILE_CREATE)
    }

    pub(super) fn rename(&self, file: &File, _name: &str, destination: &str) -> io::Result<()> {
        // FILE_RENAME_INFORMATION with inline room for the fixed settings filenames.
        #[repr(C)]
        struct RenameInformation {
            replace_if_exists: u32,
            root_directory: HANDLE,
            name_length: u32,
            name: [u16; 32],
        }
        let mut info = RenameInformation {
            replace_if_exists: 1,
            root_directory: self.0.as_raw_handle(),
            name_length: 0,
            name: [0; 32],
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
                FileRenameInformation,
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
