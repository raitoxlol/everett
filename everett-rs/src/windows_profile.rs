use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::OpenOptionsExt,
    io::AsRawHandle,
};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};
use windows_sys::Win32::Storage::FileSystem::{
    FileRemoteProtocolInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
    FILE_REMOTE_PROTOCOL_INFO, VOLUME_NAME_DOS,
};

#[cfg(test)]
thread_local! {
    pub(crate) static DENY_NORMALIZATION: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

pub(crate) fn discovery_path(path: &Path) -> io::Result<PathBuf> {
    resolve(path).or_else(|error| {
        if path.is_absolute() && std::fs::read_dir(path).is_ok() {
            Ok(path.to_path_buf())
        } else {
            Err(error)
        }
    })
}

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
        #[cfg(test)]
        if DENY_NORMALIZATION.get() {
            use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
            return Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32));
        }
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

pub(crate) fn same_unc_path(left: &Path, right: &Path) -> bool {
    fn unc_name(path: &Path) -> Option<Vec<u16>> {
        let Component::Prefix(prefix) = path.components().next()? else {
            return None;
        };
        let prefix_len = match prefix.kind() {
            Prefix::UNC(..) => 2,
            Prefix::VerbatimUNC(..) => 8,
            _ => return None,
        };
        // Retain the rest of the spelling, including any relative components.
        Some(path.as_os_str().encode_wide().skip(prefix_len).collect())
    }

    let (Some(left), Some(right)) = (unc_name(left), unc_name(right)) else {
        return false;
    };
    let (Ok(left_len), Ok(right_len)) = (i32::try_from(left.len()), i32::try_from(right.len()))
    else {
        return false;
    };
    // The UTF-16 buffers remain valid for the specified lengths.
    unsafe {
        CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) == CSTR_EQUAL
    }
}
