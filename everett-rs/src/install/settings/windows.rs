use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileRenameInformation, NtCreateFile, NtSetInformationFile, FILE_CREATE, FILE_DELETE_ON_CLOSE,
    FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, FILE_WRITE_THROUGH, NTCREATEFILE_CREATE_DISPOSITION,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, ERROR_CALL_NOT_IMPLEMENTED, ERROR_EFS_NOT_ALLOWED_IN_TRANSACTION,
    ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_RM_NOT_ACTIVE,
    ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS,
    OBJ_CASE_INSENSITIVE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    CommitTransaction, CreateFileTransactedW, CreateTransaction, FileDispositionInfo,
    FileRemoteProtocolInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    GetFileType, GetFinalPathNameByHandleW,
    GetVolumeInformationByHandleW, MoveFileTransactedW, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ACCESS_RIGHTS, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_REMOTE_PROTOCOL_INFO, FILE_SHARE_DELETE,
    FILE_SHARE_MODE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, OPEN_EXISTING, SYNCHRONIZE,
    TRANSACTION_DO_NOT_PROMOTE, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::SystemServices::FILE_SUPPORTS_TRANSACTIONS;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const SHARE_ALL: FILE_SHARE_MODE = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

pub(super) struct Directory {
    lock: Option<File>,
    file: File,
    network: bool,
}

impl Directory {
    pub(super) fn open_or_create(path: &Path) -> io::Result<Self> {
        // Resolve existing junctions and symlinks in this open. OPEN_REPARSE_POINT
        // would only affect the final component, so use it on handle-relative
        // opens of single, untrusted children below the selected directory.
        let file = match Self::open_directory(path) {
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
        Ok(Self {
            lock: None,
            network: is_network(path, &file),
            file,
        })
    }

    fn open_directory(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }

    pub(super) fn preview_path(path: &Path) -> io::Result<PathBuf> {
        // Preview must stay read-only, including when the profile is missing.
        match Self::open_directory(path) {
            Ok(file) if is_network(path, &file) => std::path::absolute(path),
            _ => path.canonicalize(),
        }
    }

    pub(super) fn path(&self, requested: &Path) -> io::Result<PathBuf> {
        // SMB normalization queries each ancestor, even when opening the
        // profile itself succeeded. Use the accessible name of the same
        // directory. Publication verifies its identity against the handle.
        if self.network {
            return std::path::absolute(requested);
        }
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

    pub(super) fn require_transactions(&self, path: &Path) -> io::Result<()> {
        // A share may be hosted on NTFS. Check both names because Windows
        // can resolve a loopback share to its local backing directory.
        if self.network || is_unc(path) {
            return Err(manual_update(
                "the settings directory is on a network share",
            ));
        }
        let mut flags = 0;
        // Only the filesystem flags are requested. The directory handle and
        // output pointer are valid through the call.
        win_result(unsafe {
            GetVolumeInformationByHandleW(
                self.file.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            )
        })
        .map_err(|error| manual_update(format!("cannot query the settings volume ({error})")))?;
        if flags & FILE_SUPPORTS_TRANSACTIONS == 0 {
            return Err(manual_update(
                "the settings volume does not support transactions",
            ));
        }
        Ok(())
    }

    pub(super) fn replace(
        &self,
        staged: &mut File,
        staging: &str,
        live: &Path,
        expected: &File,
        check_snapshot: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        let staging_path = live.with_file_name(staging);
        let displaced_path = live.with_file_name(format!(
            ".everett-{}.displaced-{}",
            live.file_name()
                .expect("settings file name")
                .to_string_lossy(),
            uuid::Uuid::new_v4().simple(),
        ));

        // TxF admits ordinary readers but conflicts with writable handles.
        let staged_read = self.read(staging)?;
        if !self.same_file(staged, &staged_read)? {
            return Err(super::settings_changed());
        }
        drop(std::mem::replace(staged, staged_read));

        // The transaction pins the files and directory through both renames.
        // Readers continue to see the original live name until it commits.
        let transaction = Transaction::new()?;
        let mut original = transaction.open_writer(live)?;
        let candidate = transaction.open_writer(&staging_path)?;
        if !self.same_file(expected, &original)? || !self.same_file(staged, &candidate)? {
            return Err(super::settings_changed());
        }
        check_snapshot(&mut original)?;
        self.verify_path(live.parent().expect("profile directory"))?;

        transaction.move_file(live, &displaced_path)?;
        transaction.move_file(&staging_path, live)?;
        // Reopen both transactional names before commit. If the pathname
        // moved before the first rename pinned it, neither move may publish.
        let displaced = transaction.open_writer(&displaced_path)?;
        let published = transaction.open_writer(live)?;
        if !self.same_file(&original, &displaced)? || !self.same_file(&candidate, &published)? {
            return Err(super::settings_changed());
        }
        self.verify_path(live.parent().expect("profile directory"))?;
        drop(displaced);
        drop(published);
        drop(original);
        drop(candidate);
        transaction.commit()
    }

    pub(super) fn rename(&self, file: &File, _name: &str, destination: &str) -> io::Result<()> {
        // FILE_RENAME_INFORMATION with room for a settings filename and backup suffix.
        #[repr(C)]
        struct RenameInformation {
            flags: u32,
            root_directory: HANDLE,
            name_length: u32,
            name: [u16; 64],
        }
        let mut info = RenameInformation {
            flags: 0,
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
                FileRenameInformation,
            )
        })
    }

    pub(super) fn retract(&self, file: &File, live: &str, recovery: &str) -> io::Result<bool> {
        let current = match self.read(live) {
            Ok(current) => current,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if !self.same_file(file, &current)? {
            return Ok(false);
        }
        // Move the staged file through its original write-through handle.
        // A writer may already have opened it under the live name.
        self.rename(file, live, recovery)?;
        Ok(true)
    }

    pub(super) fn discard(&self, file: &File, name: &str) {
        let _ = self.remove_owned(file, name);
    }

    fn remove_owned(&self, file: &File, name: &str) -> io::Result<()> {
        let current = match self.open_child(
            OsStr::new(name),
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_OPEN,
            FILE_WRITE_THROUGH,
            SHARE_ALL,
        ) {
            Ok(current) => current,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if !self.same_file(file, &current)? {
            return Ok(());
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // Delete via the verified file handle, even if the name has since changed.
        win_result(unsafe {
            SetFileInformationByHandle(
                current.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        })
    }
}

// Closing an uncommitted KTM handle rolls the transaction back.
struct Transaction(OwnedHandle);

impl Transaction {
    fn new() -> io::Result<Self> {
        // KTM aborts an unprepared transaction after this interval. Synchronous
        // filesystem calls and a commit already in progress have their own timing.
        const PREPARE_TIMEOUT_MS: u32 = 10_000;
        let handle = unsafe {
            CreateTransaction(
                null_mut(),
                null_mut(),
                TRANSACTION_DO_NOT_PROMOTE,
                0,
                0,
                PREPARE_TIMEOUT_MS,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(transaction_error(io::Error::last_os_error()));
        }
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    fn open_writer(&self, path: &Path) -> io::Result<File> {
        let name = wide_path(path);
        // The name and transaction handle live through this open.
        let handle = unsafe {
            CreateFileTransactedW(
                name.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
                SHARE_ALL,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH,
                null_mut(),
                self.0.as_raw_handle(),
                null_mut(),
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(transaction_error(io::Error::last_os_error()));
        }
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    fn move_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        let from = wide_path(from);
        let to = wide_path(to);
        // Both names and the transaction handle live through the rename.
        win_result(unsafe {
            MoveFileTransactedW(
                from.as_ptr(),
                to.as_ptr(),
                None,
                null_mut(),
                0,
                self.0.as_raw_handle(),
            )
        })
        .map_err(transaction_error)
    }

    fn commit(self) -> io::Result<()> {
        // Synchronous commit completes before the transaction handle is closed.
        win_result(unsafe { CommitTransaction(self.0.as_raw_handle()) }).map_err(transaction_error)
    }
}

fn is_network(path: &Path, file: &File) -> bool {
    if is_unc(path) {
        return true;
    }
    // A mapped drive or reparse point can also lead to a remote handle.
    let mut info = FILE_REMOTE_PROTOCOL_INFO::default();
    // The handle and writable output live through the call.
    unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileRemoteProtocolInfo,
            (&raw mut info).cast(),
            size_of::<FILE_REMOTE_PROTOCOL_INFO>() as u32,
        ) != 0
    }
}

fn is_unc(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

fn manual_update(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "{reason}. Windows settings updates require Transactional NTFS. \
             Rerun the installer in preview mode and apply the printed settings manually"
        ),
    )
}

fn transaction_error(error: io::Error) -> io::Error {
    match error.raw_os_error().map(|code| code as u32) {
        Some(
            ERROR_CALL_NOT_IMPLEMENTED
            | ERROR_EFS_NOT_ALLOWED_IN_TRANSACTION
            | ERROR_INVALID_FUNCTION
            | ERROR_NOT_SUPPORTED
            | ERROR_RM_NOT_ACTIVE
            | ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE,
        ) => manual_update(error),
        _ => error,
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn win_result(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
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
