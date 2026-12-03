use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, INVALID_HANDLE_VALUE},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        GetAce, GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACCESS_ALLOWED_ACE,
        ACE_HEADER, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetFileType, CREATE_NEW, FILE_APPEND_DATA,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_CREATION_DISPOSITION,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_TYPE_DISK, OPEN_ALWAYS, SECURITY_SQOS_PRESENT, WRITE_DAC,
    },
    System::{
        SystemServices::ACCESS_ALLOWED_ACE_TYPE,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // These pointers are allocated by the Windows security APIs using LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

fn user_sid() -> io::Result<String> {
    static SID: OnceLock<String> = OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid.clone());
    }
    let mut token = null_mut();
    // The token belongs to the current process and the API returns an owned handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut bytes = 0;
    // A zero-length request returns the size needed for TOKEN_USER and its SID.
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut bytes) };
    if (bytes as usize) < std::mem::size_of::<TOKEN_USER>() {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // The successful call initialized an aligned TOKEN_USER at the start of buffer.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let sid = sid_string(user.User.Sid)?;
    Ok(SID.get_or_init(|| sid).clone())
}

fn sid_string(sid: PSID) -> io::Result<String> {
    if sid.is_null() {
        return Err(io::Error::other("missing security identifier"));
    }
    let mut wide = null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut wide) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _owned = LocalAllocation(wide.cast());
    let mut len = 0;
    // ConvertSidToStringSidW returns a NUL-terminated SID string.
    while unsafe { *wide.add(len) } != 0 {
        len += 1;
    }
    Ok(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(wide, len)
    }))
}

fn descriptor(directory: bool) -> io::Result<LocalAllocation> {
    let inherit = if directory { "OICI" } else { "" };
    let sid = user_sid()?;
    let sddl: Vec<u16> = format!("O:{sid}D:P(A;{inherit};FA;;;{sid})(A;{inherit};FA;;;SY)")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor = null_mut();
    // The descriptor holds a protected DACL granting access to this user and SYSTEM.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalAllocation(descriptor))
}

fn set_private(file: &File, descriptor: &LocalAllocation) -> io::Result<()> {
    let mut present = 0;
    let mut dacl = null_mut();
    let mut defaulted = 0;
    // The returned ACL belongs to the live security descriptor.
    if unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    if present == 0 || dacl.is_null() {
        return Err(io::Error::other("missing private access control list"));
    }
    let result = unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            dacl,
            null(),
        )
    };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    Ok(())
}

fn open_for_permissions(path: &Path, directory: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | WRITE_DAC)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .security_qos_flags(SECURITY_SQOS_PRESENT)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(io::Error::other("invalid private storage path"));
    }
    Ok(file)
}

pub(super) fn private_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && !p.is_dir())
    {
        private_dir(parent)?;
    }
    let descriptor = descriptor(true)?;
    let wide = wide_path(path)?;
    let attributes = security_attributes(&descriptor);
    // New directories have the private DACL as soon as they exist.
    if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
        return Err(error);
    }
    let file = open_for_permissions(path, true)
        .map_err(|e| io::Error::other(format!("open existing private directory: {e}")))?;
    if is_private(&file).unwrap_or(false) {
        return Ok(());
    }
    set_private(&file, &descriptor)
        .map_err(|e| io::Error::other(format!("apply private directory ACL: {e}")))
}

pub(super) fn protect_file(path: &Path) -> io::Result<()> {
    set_private(&open_for_permissions(path, false)?, &descriptor(false)?)
}

fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid storage path",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn security_attributes(descriptor: &LocalAllocation) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    }
}

fn open_with_descriptor(
    path: &Path,
    access: u32,
    disposition: FILE_CREATION_DISPOSITION,
    descriptor: &LocalAllocation,
) -> io::Result<(File, bool)> {
    let attributes = security_attributes(descriptor);
    let wide = wide_path(path)?;
    // The path and descriptor stay alive for the call, which returns an owned handle.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            disposition,
            FILE_FLAG_OPEN_REPARSE_POINT | SECURITY_SQOS_PRESENT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let created = unsafe { windows_sys::Win32::Foundation::GetLastError() } != ERROR_ALREADY_EXISTS;
    let file = unsafe { File::from_raw_handle(handle) };
    Ok((file, created))
}

pub(super) fn private_temp_file(dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    let descriptor = descriptor(false)?;
    // The process token's default owner can be a group. Set the owner and DACL at creation.
    tempfile::Builder::new().make_in(dir, |path| {
        open_with_descriptor(path, FILE_GENERIC_READ | FILE_GENERIC_WRITE, CREATE_NEW, &descriptor)
            .map(|(file, _)| file)
    })
}

pub(super) fn open_private(path: &Path, append: bool) -> io::Result<File> {
    let descriptor = descriptor(false)?;
    let access = if append {
        FILE_APPEND_DATA | FILE_GENERIC_READ
    } else {
        FILE_GENERIC_READ | FILE_GENERIC_WRITE
    };
    // OPEN_ALWAYS uses the descriptor at creation and leaves existing contents intact.
    let (file, created) = open_with_descriptor(path, access | WRITE_DAC, OPEN_ALWAYS, &descriptor)?;
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
        return Err(io::Error::other("expected a disk file"));
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("expected a regular file"));
    }
    if !created && !is_private(&file)? {
        set_private(&file, &descriptor)
            .map_err(|e| io::Error::other(format!("apply private file ACL: {e}")))?;
    }
    Ok(file)
}

pub(super) fn is_private(file: &File) -> io::Result<bool> {
    let user = user_sid()?;
    let allowed = |sid: &str| sid == user || sid == "S-1-5-18";
    let mut owner = null_mut();
    let mut dacl = null_mut();
    let mut descriptor = null_mut();
    // GetSecurityInfo returns the ACL and owner within the allocated descriptor.
    let result = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let _owned = LocalAllocation(descriptor);
    if dacl.is_null() || !allowed(&sid_string(owner)?) {
        return Ok(false);
    }
    for index in 0..u32::from(unsafe { (*dacl).AceCount }) {
        let mut ace = null_mut();
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE
            || (header.AceSize as usize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
        {
            return Ok(false);
        }
        // For a standard allow ACE, the variable-length SID begins at SidStart.
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        let sid = unsafe { std::ptr::addr_of_mut!((*ace).SidStart).cast() };
        if !allowed(&sid_string(sid)?) {
            return Ok(false);
        }
    }
    Ok(true)
}
