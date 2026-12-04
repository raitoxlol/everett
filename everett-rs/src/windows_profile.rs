use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem::{
    FileRemoteProtocolInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
    FILE_REMOTE_PROTOCOL_INFO, VOLUME_NAME_DOS,
};

pub(crate) fn resolve(path: &Path) -> io::Result<PathBuf> {
    let file = open_metadata(path)?;
    if !file.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "expected a profile directory",
        ));
    }
    path_for_handle(path, &file, is_network(path, &file))
}

pub(crate) fn open_metadata(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

pub(crate) fn path_for_handle(requested: &Path, file: &File, network: bool) -> io::Result<PathBuf> {
    // SMB normalization can require access to every ancestor. Keep the same
    // accessible absolute path for discovery and the generated registration.
    if network {
        return std::path::absolute(requested);
    }
    let mut buffer = vec![0; 260];
    loop {
        // The handle and writable UTF-16 buffer live through the call.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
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

pub(crate) fn is_network(path: &Path, file: &File) -> bool {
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

pub(crate) fn is_unc(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}
