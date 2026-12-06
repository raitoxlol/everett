use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FileFsAttributeInformation, NtOpenFile, NtQueryVolumeInformationFile,
        FILE_DIRECTORY_FILE, FILE_FS_ATTRIBUTE_INFORMATION, FILE_NON_DIRECTORY_FILE,
        FILE_SYNCHRONOUS_IO_NONALERT,
    },
};
use windows_sys::Win32::{
    Foundation::{
        LocalFree, RtlNtStatusToDosError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GENERIC_ALL,
        GENERIC_WRITE, INVALID_HANDLE_VALUE, OBJ_CASE_INSENSITIVE, STATUS_SUCCESS, UNICODE_STRING,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
        GetSecurityDescriptorOwner, GetTokenInformation, IsWellKnownSid, TokenUser,
        WinBuiltinAdministratorsSid, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        INHERIT_ONLY_ACE, INHERITED_ACE, PSID, SECURITY_ATTRIBUTES, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
    Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetFileType, MoveFileExW, CREATE_NEW, DELETE,
        FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT, FILE_CREATION_DISPOSITION,
        FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        FILE_WRITE_EA,
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, OPEN_ALWAYS, SECURITY_SQOS_PRESENT,
        SYNCHRONIZE, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, FILE_PERSISTENT_ACLS},
        Threading::{GetCurrentProcess, OpenProcessToken},
        IO::IO_STATUS_BLOCK,
    },
};

#[cfg(test)]
use windows_sys::Win32::{
    Security::{SID_AND_ATTRIBUTES, TOKEN_GROUPS, TokenGroups},
    System::SystemServices::SE_GROUP_OWNER,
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
    descriptor_from_sddl(&format!(
        "O:{sid}D:P(A;{inherit};FA;;;{sid})(A;{inherit};FA;;;SY)"
    ))
}

fn descriptor_from_sddl(sddl: &str) -> io::Result<LocalAllocation> {
    let sddl: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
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

fn set_dacl(file: &File, descriptor: &LocalAllocation, protected: bool) -> io::Result<()> {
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
    let inheritance = if protected {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    let result = unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | inheritance,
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

fn set_private(file: &File, descriptor: &LocalAllocation) -> io::Result<()> {
    set_dacl(file, descriptor, true)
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
    private_dir_impl(path, true, ExistingDirectoryPolicy::RequireTrusted)
}

pub(super) fn private_dir_leaf(path: &Path) -> io::Result<()> {
    private_dir_impl(path, false, ExistingDirectoryPolicy::RequireTrusted)
}

/// Initialize or repair a memory-store directory. Memory contents are never used as a
/// process launch path, so a directory whose broad access came only from ACL inheritance
/// can be pinned and tightened in place. Explicit untrusted mutation rights still fail.
pub(super) fn private_memory_dir(path: &Path) -> io::Result<()> {
    private_dir_impl(path, true, ExistingDirectoryPolicy::RepairInherited)
}

#[derive(Clone, Copy)]
enum ExistingDirectoryPolicy {
    RequireTrusted,
    RepairInherited,
}

fn private_dir_impl(
    path: &Path,
    create_parents: bool,
    existing_policy: ExistingDirectoryPolicy,
) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && !p.is_dir())
    {
        if !create_parents {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "private directory parent is missing",
            ));
        }
        private_dir_impl(parent, true, existing_policy)?;
    }
    let descriptor = descriptor(true)?;
    // New directories have the private DACL and explicit current-user owner as soon as they exist.
    if let Err(error) = create_directory(path, &descriptor) {
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    } else {
        return Ok(());
    }
    let file = open_for_permissions(path, true)
        .map_err(|e| io::Error::other(format!("open existing private directory: {e}")))?;
    let security = file_security(&file)?;
    let user = user_sid()?;
    let needs_repair = match existing_policy {
        ExistingDirectoryPolicy::RequireTrusted => {
            existing_private_directory_needs_repair(&security, &user)?
        }
        ExistingDirectoryPolicy::RepairInherited => {
            inherited_memory_directory_needs_repair(&security, &user)?
        }
    };
    if !needs_repair {
        return Ok(());
    }
    set_private(&file, &descriptor)
        .map_err(|e| io::Error::other(format!("apply private directory ACL: {e}")))?;
    repair_private_owner(&file)
        .map_err(|e| io::Error::other(format!("repair private directory owner: {e}")))?;
    if is_private(&file).unwrap_or(false) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "private directory verification failed",
    ))
}

fn create_directory(path: &Path, descriptor: &LocalAllocation) -> io::Result<()> {
    let wide = wide_path(path)?;
    let attributes = security_attributes(descriptor);
    if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
fn create_directory_with_inherited_acl(path: &Path) -> io::Result<()> {
    let wide = wide_path(path)?;
    if unsafe { CreateDirectoryW(wide.as_ptr(), null()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) struct PrivateTempDir {
    path: PathBuf,
}

impl PrivateTempDir {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(super) fn private_temp_dir(parent: &Path) -> io::Result<PrivateTempDir> {
    let descriptor = descriptor(true)?;
    for _ in 0..64 {
        let path = parent.join(format!("reply-{}", uuid::Uuid::new_v4().simple()));
        match create_directory(&path, &descriptor) {
            Ok(()) => {
                let valid = (|| {
                    let file = open_for_permissions(&path, true)?;
                    verify_private_creation(&file, volume_flags)
                })();
                if let Err(error) = valid {
                    let _ = std::fs::remove_dir_all(&path);
                    return Err(error);
                }
                return Ok(PrivateTempDir { path });
            }
            Err(error) if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a private reply directory",
    ))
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
    private_temp_file_with(dir, &descriptor(false)?, volume_flags)
}

fn private_temp_file_with(
    dir: &Path,
    descriptor: &LocalAllocation,
    volume_flags: impl FnOnce(&File) -> io::Result<u32>,
) -> io::Result<tempfile::NamedTempFile> {
    // The process token's default owner can be a group. Set the owner and DACL at creation.
    let temp = tempfile::Builder::new().make_in(dir, |path| {
        open_with_descriptor(
            path,
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            CREATE_NEW,
            descriptor,
        )
        .map(|(file, _)| file)
    })?;
    verify_private_creation(temp.as_file(), volume_flags)?;
    Ok(temp)
}

fn verify_private_creation(
    file: &File,
    volume_flags: impl FnOnce(&File) -> io::Result<u32>,
) -> io::Result<()> {
    // FAT can accept the create call without applying the descriptor.
    if volume_flags(file)? & FILE_PERSISTENT_ACLS == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "private storage requires persistent ACLs",
        ));
    }
    let security = file_security(file)?;
    let user = user_sid()?;
    if sid_string(security.owner)? != user
        || !security.has_private_dacl(&user)?
        || !security.has_protected_dacl()?
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private file owner or DACL verification failed",
        ));
    }
    Ok(())
}

pub(super) fn create_private_file(path: &Path) -> io::Result<File> {
    create_private_file_with(path, volume_flags)
}

fn create_private_file_with(
    path: &Path,
    volume_flags: impl FnOnce(&File) -> io::Result<u32>,
) -> io::Result<File> {
    let descriptor = descriptor(false)?;
    let (file, _) = open_with_descriptor(
        path,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE,
        CREATE_NEW,
        &descriptor,
    )?;
    let valid = (|| {
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(io::Error::other("expected a disk file"));
        }
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("expected a regular file"));
        }
        verify_private_creation(&file, volume_flags)
    })();
    if let Err(error) = valid {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}

fn volume_flags(file: &File) -> io::Result<u32> {
    #[repr(C)]
    struct VolumeAttributes {
        info: FILE_FS_ATTRIBUTE_INFORMATION,
        name_buffer: [u16; 255],
    }

    let mut attributes = VolumeAttributes {
        info: FILE_FS_ATTRIBUTE_INFORMATION::default(),
        name_buffer: [0; 255],
    };
    let mut io_status = IO_STATUS_BLOCK::default();
    // SMB supports the filesystem attribute query on this handle. It does not
    // require the broader volume information used by GetVolumeInformationByHandleW.
    // The file is opened for synchronous I/O and the buffers live through the call.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &mut io_status,
            (&mut attributes as *mut VolumeAttributes).cast(),
            std::mem::size_of::<VolumeAttributes>() as u32,
            FileFsAttributeInformation,
        )
    };
    if status != STATUS_SUCCESS {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    if io_status.Information < std::mem::size_of::<u32>() {
        return Err(io::Error::other("missing filesystem attributes"));
    }
    Ok(attributes.info.FileSystemAttributes)
}

pub(super) fn persist_write_through(
    mut temp: tempfile::NamedTempFile,
    path: &Path,
) -> io::Result<()> {
    move_write_through(temp.path(), path)?;
    temp.disable_cleanup(true);
    Ok(())
}

pub(super) fn move_write_through(source: &Path, destination: &Path) -> io::Result<()> {
    let source = wide_path(source)?;
    let destination = wide_path(destination)?;
    // The caller keeps both paths in the same directory.
    if unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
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

struct FileSecurity {
    owner: PSID,
    dacl: *mut ACL,
    descriptor: LocalAllocation,
}

fn file_security(file: &File) -> io::Result<FileSecurity> {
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
    Ok(FileSecurity {
        owner,
        dacl,
        descriptor: LocalAllocation(descriptor),
    })
}

fn private_sid(sid: &str, user: &str) -> bool {
    sid == user || sid == "S-1-5-18"
}

fn private_owner_is_eligible(owner: PSID, user: &str) -> io::Result<bool> {
    Ok(private_sid(&sid_string(owner)?, user) || is_legacy_owner(owner))
}

impl FileSecurity {
    fn has_private_dacl(&self, user: &str) -> io::Result<bool> {
        if self.dacl.is_null() {
            return Ok(false);
        }
        for index in 0..u32::from(unsafe { (*self.dacl).AceCount }) {
            let mut ace = null_mut();
            if unsafe { GetAce(self.dacl, index, &mut ace) } == 0 {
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
            if !private_sid(&sid_string(sid)?, user) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn has_protected_dacl(&self) -> io::Result<bool> {
        let mut control = 0;
        let mut revision = 0;
        if unsafe { GetSecurityDescriptorControl(self.descriptor.0, &mut control, &mut revision) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(control & SE_DACL_PROTECTED != 0)
    }
}

const SYSTEM_SID: &str = "S-1-5-18";
const ADMINISTRATORS_SID: &str = "S-1-5-32-544";
const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
const DIRECTORY_WRITE_MASK: u32 = DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_DELETE_CHILD
    | FILE_WRITE_ATTRIBUTES
    | GENERIC_WRITE
    | GENERIC_ALL;
const ANCESTOR_REPLACE_OR_REDIRECT_MASK: u32 = DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | FILE_WRITE_DATA
    | FILE_DELETE_CHILD
    | FILE_WRITE_ATTRIBUTES
    | GENERIC_WRITE
    | GENERIC_ALL;

fn trusted_principal(sid: &str, user: &str) -> bool {
    sid == user || sid == SYSTEM_SID || sid == ADMINISTRATORS_SID || sid == TRUSTED_INSTALLER_SID
}

impl FileSecurity {
    /// Return whether an ACE grants mutation rights to an untrusted principal, and
    /// whether the broadest such grant was explicitly written rather than inherited.
    fn untrusted_directory_access_with_mask(
        &self,
        user: &str,
        untrusted_mask: u32,
    ) -> io::Result<Option<bool>> {
        if self.dacl.is_null() {
            return Ok(Some(true));
        }
        let mut inherited = false;
        for index in 0..u32::from(unsafe { (*self.dacl).AceCount }) {
            let mut ace = null_mut();
            if unsafe { GetAce(self.dacl, index, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            let flags = u32::from(header.AceFlags);
            if flags & INHERIT_ONLY_ACE != 0 {
                continue;
            }
            match u32::from(header.AceType) {
                ACCESS_ALLOWED_ACE_TYPE => {}
                ACCESS_DENIED_ACE_TYPE => continue,
                _ => return Ok(Some(true)),
            }
            if (header.AceSize as usize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>() {
                return Ok(Some(true));
            }
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            let mask = unsafe { (*ace).Mask };
            let sid = unsafe { std::ptr::addr_of_mut!((*ace).SidStart).cast() };
            if mask & untrusted_mask != 0 && !trusted_principal(&sid_string(sid)?, user) {
                if flags & INHERITED_ACE == 0 {
                    return Ok(Some(true));
                }
                inherited = true;
            }
        }
        Ok(inherited.then_some(false))
    }

    fn has_trusted_directory_dacl_with_mask(
        &self,
        user: &str,
        untrusted_mask: u32,
    ) -> io::Result<bool> {
        Ok(self
            .untrusted_directory_access_with_mask(user, untrusted_mask)?
            .is_none())
    }

    fn has_trusted_directory_dacl(&self, user: &str) -> io::Result<bool> {
        self.has_trusted_directory_dacl_with_mask(user, DIRECTORY_WRITE_MASK)
    }

    fn has_trusted_ancestor_dacl(&self, user: &str) -> io::Result<bool> {
        self.has_trusted_directory_dacl_with_mask(user, ANCESTOR_REPLACE_OR_REDIRECT_MASK)
    }
}

fn security_is_trusted_directory(security: &FileSecurity, user: &str) -> io::Result<bool> {
    Ok(trusted_principal(&sid_string(security.owner)?, user)
        && security.has_trusted_directory_dacl(user)?)
}

fn security_is_private(security: &FileSecurity, user: &str) -> io::Result<bool> {
    Ok(private_sid(&sid_string(security.owner)?, user) && security.has_private_dacl(user)?)
}

fn existing_private_directory_needs_repair(
    security: &FileSecurity,
    user: &str,
) -> io::Result<bool> {
    if !security_is_trusted_directory(security, user)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "existing private directory is not trusted",
        ));
    }
    if security_is_private(security, user)? {
        return Ok(false);
    }
    if !private_owner_is_eligible(security.owner, user)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "existing private directory owner is not repairable",
        ));
    }
    Ok(true)
}

fn inherited_memory_directory_needs_repair(
    security: &FileSecurity,
    user: &str,
) -> io::Result<bool> {
    if security_is_private(security, user)? && security.has_protected_dacl()? {
        return Ok(false);
    }
    if !private_owner_is_eligible(security.owner, user)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "existing memory directory owner is not repairable",
        ));
    }
    if security
        .untrusted_directory_access_with_mask(user, DIRECTORY_WRITE_MASK)?
        == Some(true)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "existing memory directory has explicit untrusted mutation rights",
        ));
    }
    Ok(true)
}

#[cfg(test)]
fn directory_is_trusted(file: &File) -> io::Result<bool> {
    let security = file_security(file)?;
    let user = user_sid()?;
    security_is_trusted_directory(&security, &user)
}

pub(super) fn directory_is_trusted_ancestor(file: &File) -> io::Result<bool> {
    let security = file_security(file)?;
    let user = user_sid()?;
    Ok(trusted_principal(&sid_string(security.owner)?, &user)
        && security.has_trusted_ancestor_dacl(&user)?)
}

pub(super) fn is_private(file: &File) -> io::Result<bool> {
    let security = file_security(file)?;
    let user = user_sid()?;
    security_is_private(&security, &user)
}

fn reopen_for_owner(file: &File) -> io::Result<OwnedHandle> {
    let object_type = if file.metadata()?.is_dir() {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let mut terminator = 0u16;
    let name = UNICODE_STRING {
        Length: 0,
        MaximumLength: std::mem::size_of::<u16>() as u16,
        Buffer: &mut terminator,
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: file.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut io_status = IO_STATUS_BLOCK::default();
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            WRITE_OWNER | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
            &attributes,
            &mut io_status,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            object_type | FILE_SYNCHRONOUS_IO_NONALERT,
        )
    };
    if status != STATUS_SUCCESS {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub(super) fn repair_private_owner(file: &File) -> io::Result<()> {
    let security = file_security(file)?;
    let user = user_sid()?;
    if !security.has_private_dacl(&user)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "non-private DACL",
        ));
    }
    if private_sid(&sid_string(security.owner)?, &user) {
        return Ok(());
    }
    // Earlier saves left the token's default owner in place. Migrate only the
    // protected user/SYSTEM DACL used by those saves and the Administrators owner.
    if !security.has_protected_dacl()? || !is_legacy_owner(security.owner) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unexpected legacy owner or DACL",
        ));
    }

    let private = descriptor(false)?;
    let mut owner = null_mut();
    let mut defaulted = 0;
    if unsafe { GetSecurityDescriptorOwner(private.0, &mut owner, &mut defaulted) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // Request WRITE_OWNER on the same file object so a path replacement
    // cannot redirect the repair or the subsequent read.
    let writable_owner = reopen_for_owner(file)?;
    let result = unsafe {
        SetSecurityInfo(
            writable_owner.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            owner,
            null_mut(),
            null(),
            null(),
        )
    };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    if !is_private(file)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner repair verification failed",
        ));
    }
    Ok(())
}

fn is_legacy_owner(owner: PSID) -> bool {
    // Administrators can be the default owner under an elevated token, even
    // when Everett is now running with a filtered token.
    (unsafe { IsWellKnownSid(owner, WinBuiltinAdministratorsSid) }) != 0
}

#[cfg(test)]
pub(crate) fn legacy_owner_fixture_capable() -> bool {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
        return false;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut bytes = 0;
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenGroups, null_mut(), 0, &mut bytes) };
    if bytes == 0 {
        return false;
    }
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenGroups,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    } == 0
    {
        return false;
    }
    let groups = unsafe { &*buffer.as_ptr().cast::<TOKEN_GROUPS>() };
    for index in 0..groups.GroupCount as usize {
        let entry: &SID_AND_ATTRIBUTES = unsafe { &*groups.Groups.as_ptr().add(index) };
        if entry.Attributes & SE_GROUP_OWNER as u32 != 0
            && unsafe { IsWellKnownSid(entry.Sid, WinBuiltinAdministratorsSid) } != 0
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
pub(crate) fn write_legacy_outgoing_fixture(path: &Path, bytes: &[u8], shared: bool) {
    use std::io::Write;

    let sid = user_sid().unwrap();
    let extra_ace = if shared { "(A;;FR;;;WD)" } else { "" };
    let descriptor =
        descriptor_from_sddl(&format!("O:BAD:P(A;;FA;;;{sid})(A;;FA;;;SY){extra_ace}")).unwrap();
    let (mut file, _) = open_with_descriptor(
        path,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE,
        CREATE_NEW,
        &descriptor,
    )
    .unwrap();
    file.write_all(bytes).unwrap();
    let security = file_security(&file).unwrap();
    assert_eq!(sid_string(security.owner).unwrap(), "S-1-5-32-544");
    assert_eq!(security.has_private_dacl(&sid).unwrap(), !shared);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_security_from_sddl(sddl: &str) -> FileSecurity {
        let descriptor = descriptor_from_sddl(sddl).unwrap();
        let mut owner = null_mut();
        let mut owner_defaulted = 0;
        assert_ne!(
            unsafe { GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut owner_defaulted) },
            0
        );
        let mut present = 0;
        let mut dacl = null_mut();
        let mut dacl_defaulted = 0;
        assert_ne!(
            unsafe {
                GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut dacl_defaulted)
            },
            0
        );
        assert_ne!(present, 0);
        assert!(!dacl.is_null());
        FileSecurity {
            owner,
            dacl,
            descriptor,
        }
    }

    fn create_directory_fixture(
        path: &Path,
        descriptor: &LocalAllocation,
        protected: bool,
    ) -> File {
        create_directory(path, descriptor).unwrap();
        let file = open_for_permissions(path, true).unwrap();
        set_dacl(&file, descriptor, protected).unwrap();
        file
    }

    fn write_trusted_container_fixture(path: &Path) {
        let sid = user_sid().unwrap();
        let descriptor = descriptor_from_sddl(&format!(
            "O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)"
        ))
        .unwrap();
        let file = create_directory_fixture(path, &descriptor, true);
        let security = file_security(&file).unwrap();
        assert_eq!(sid_string(security.owner).unwrap(), sid);
        assert!(security.has_protected_dacl().unwrap());
        assert!(directory_is_trusted(&file).unwrap());
    }

    fn write_legacy_private_directory_fixture(path: &Path) {
        let sid = user_sid().unwrap();
        let descriptor =
            descriptor_from_sddl(&format!("O:BAD:(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")).unwrap();
        let file = create_directory_fixture(path, &descriptor, false);
        let security = file_security(&file).unwrap();
        assert_eq!(sid_string(security.owner).unwrap(), ADMINISTRATORS_SID);
        assert!(!security.has_protected_dacl().unwrap());
        assert!(directory_is_trusted(&file).unwrap());
    }

    #[test]
    fn private_dir_repairs_existing_legacy_group_owner() {
        if !legacy_owner_fixture_capable() {
            eprintln!("Administrators is not owner-capable in this token; skipping the legacy-owner fixture");
            return;
        }
        let parent = tempfile::tempdir().unwrap();
        let container = parent.path().join("container");
        write_trusted_container_fixture(&container);
        let path = container.join("legacy");
        write_legacy_private_directory_fixture(&path);

        private_dir(&path).unwrap();
        private_dir(&path).unwrap();

        let file = open_for_permissions(&path, true).unwrap();
        let security = file_security(&file).unwrap();
        assert_eq!(sid_string(security.owner).unwrap(), user_sid().unwrap());
        assert!(security.has_protected_dacl().unwrap());
        assert!(is_private(&file).unwrap());
    }

    #[test]
    fn private_memory_dir_repairs_inherited_but_not_explicit_untrusted_access() {
        let parent = tempfile::tempdir().unwrap();
        let container = parent.path().join("container");
        let sid = user_sid().unwrap();
        let inherited_source = descriptor_from_sddl(&format!(
            "O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;WD)"
        ))
        .unwrap();
        let container_file = create_directory_fixture(&container, &inherited_source, true);
        drop(container_file);
        let inherited = container.join("core");
        create_directory_with_inherited_acl(&inherited).unwrap();
        let inherited_file = open_for_permissions(&inherited, true).unwrap();
        let inherited_security = file_security(&inherited_file).unwrap();
        assert_eq!(
            inherited_security
                .untrusted_directory_access_with_mask(&sid, DIRECTORY_WRITE_MASK)
                .unwrap(),
            Some(false),
            "fixture did not inherit the Everyone-write ACE"
        );
        drop(inherited_file);

        let strict_error = private_dir(&inherited)
            .expect_err("strict repair accepted an inherited Everyone-write DACL");
        assert_eq!(strict_error.kind(), io::ErrorKind::PermissionDenied);
        private_memory_dir(&inherited).unwrap();
        private_memory_dir(&inherited).unwrap();
        let repaired = open_for_permissions(&inherited, true).unwrap();
        let security = file_security(&repaired).unwrap();
        assert!(security.has_protected_dacl().unwrap());
        assert!(is_private(&repaired).unwrap());
        drop(repaired);

        let explicit = container.join("explicit");
        let explicit_descriptor = descriptor_from_sddl(&format!(
            "O:{sid}D:(A;;FA;;;{sid})(A;;FA;;;SY)(A;;FA;;;WD)"
        ))
        .unwrap();
        create_directory_fixture(&explicit, &explicit_descriptor, false);
        let error = private_memory_dir(&explicit)
            .expect_err("memory repair accepted explicit Everyone-write access");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            error.to_string().contains("explicit untrusted mutation rights"),
            "{error}"
        );
    }

    #[test]
    fn private_dir_rejects_untrusted_existing_directory_before_repair() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("shared");
        let sid = user_sid().unwrap();
        let descriptor = descriptor_from_sddl(&format!(
            "O:{sid}D:P(A;;FA;;;{sid})(A;;FA;;;SY)(A;;GW;;;WD)"
        ))
        .unwrap();
        let before = create_directory_fixture(&path, &descriptor, true);
        assert!(!directory_is_trusted(&before).unwrap());
        drop(before);

        let error = private_dir(&path)
            .expect_err("repaired an existing directory writable by Everyone");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);

        let after = open_for_permissions(&path, true).unwrap();
        assert!(!directory_is_trusted(&after).unwrap());
        assert!(!is_private(&after).unwrap());
    }

    #[test]
    #[ignore = "requires an ACL-capable SMB share"]
    fn private_saves_and_retirement_work_over_smb() {
        let share = std::env::var_os("EVERETT_TEST_SMB_ROOT").expect("set the SMB share path");
        let dir = tempfile::tempdir_in(share).unwrap();
        let path = dir.path().join("receipt");

        crate::storage::save(&path, b"queued").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"queued");
        assert!(crate::storage::path_is_private(&path));

        crate::storage::save_durable(&path, b"posted").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"posted");
        assert!(crate::storage::path_is_private(&path));

        crate::storage::retire(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn private_temp_file_rejects_volume_without_persistent_acls() {
        let dir = tempfile::tempdir().unwrap();
        let error = private_temp_file_with(dir.path(), &descriptor(false).unwrap(), |_| Ok(0))
            .expect_err("returned a writable temporary file on a volume without persistent ACLs");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn private_temp_file_rejects_unapplied_acl() {
        let dir = tempfile::tempdir().unwrap();
        let sid = user_sid().unwrap();
        let descriptor = descriptor_from_sddl(&format!("O:{sid}D:P(A;;FA;;;WD)")).unwrap();
        let error = private_temp_file_with(dir.path(), &descriptor, |_| Ok(FILE_PERSISTENT_ACLS))
            .expect_err("returned a writable temporary file with an Everyone ACE");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn create_private_file_returns_a_verified_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reply");
        let file = create_private_file(&path).unwrap();
        assert!(is_private(&file).unwrap());
        drop(file);
        assert!(path.exists());
    }

    #[test]
    fn create_private_file_rejects_volume_without_persistent_acls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reply");
        let error = create_private_file_with(&path, |_| Ok(0))
            .expect_err("returned a writable file on a volume without persistent ACLs");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(!path.exists());
    }

    #[test]
    fn private_temp_file_rejects_unprotected_dacl() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("private");
        private_dir(&parent).unwrap();
        let sid = user_sid().unwrap();
        let descriptor =
            descriptor_from_sddl(&format!("O:{sid}D:(A;;FA;;;{sid})(A;;FA;;;SY)")).unwrap();
        let error = private_temp_file_with(&parent, &descriptor, |file| {
            let security = file_security(file)?;
            assert_eq!(sid_string(security.owner)?, sid);
            assert!(security.has_private_dacl(&sid)?);
            assert!(!security.has_protected_dacl()?);
            Ok(FILE_PERSISTENT_ACLS)
        })
        .expect_err("returned a writable temporary file with an unprotected DACL");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 0);
    }

    #[test]
    fn private_temp_dir_uses_the_current_user_owner() {
        let parent = tempfile::tempdir().unwrap();
        let directory = private_temp_dir(parent.path()).unwrap();
        let path = directory.path().to_path_buf();
        let file = open_for_permissions(&path, true).unwrap();
        let security = file_security(&file).unwrap();
        assert_eq!(sid_string(security.owner).unwrap(), user_sid().unwrap());
        assert!(is_private(&file).unwrap());
        drop(file);
        drop(directory);
        assert!(!path.exists());
    }

    #[test]
    fn trusted_directory_dacl_allows_read_but_not_write_for_everyone() {
        let parent = tempfile::tempdir().unwrap();
        let sid = user_sid().unwrap();
        for (name, everyone_access, trusted) in [
            ("read", "GRGX", true),
            ("generic-write", "GW", false),
            ("add-file", "0x00000002", false),
            ("add-subdirectory", "0x00000004", false),
            ("write-extended-attributes", "0x00000010", false),
            ("delete-child", "0x00000040", false),
            ("write-attributes", "0x00000100", false),
        ] {
            let path = parent.path().join(name);
            let descriptor = descriptor_from_sddl(&format!(
                "O:{sid}D:P(A;;FA;;;{sid})(A;;FA;;;SY)(A;;{everyone_access};;;WD)"
            ))
            .unwrap();
            let file = create_directory_fixture(&path, &descriptor, true);
            assert_eq!(directory_is_trusted(&file).unwrap(), trusted, "{name}");
        }
    }

    #[test]
    fn trusted_chain_accepts_a_normal_windows_root_profile_acl() {
        let parent = tempfile::tempdir().unwrap();
        let system_root = parent.path().join("system-root");
        let users = system_root.join("Users");
        let profile = users.join("owner");
        let leaf = profile.join(".everett");
        let root_descriptor = descriptor_from_sddl(
            "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)(A;OICIIO;GW;;;AU)(A;;0x00000004;;;AU)",
        )
        .unwrap();
        let root = create_directory_fixture(&system_root, &root_descriptor, true);
        assert!(directory_is_trusted_ancestor(&root).unwrap());
        assert!(!directory_is_trusted(&root).unwrap());
        drop(root);
        write_trusted_container_fixture(&users);
        write_trusted_container_fixture(&profile);
        write_trusted_container_fixture(&leaf);

        let validated = crate::storage::trusted_canonical_directory_chain(&leaf).unwrap();
        assert_eq!(validated, leaf.canonicalize().unwrap());
    }

    #[test]
    fn trusted_ancestor_dacl_rejects_replacement_and_redirection_rights() {
        let parent = tempfile::tempdir().unwrap();
        let sid = user_sid().unwrap();
        for (name, everyone_access, trusted) in [
            ("read", "GRGX", true),
            ("add-subdirectory", "0x00000004", true),
            ("write-extended-attributes", "0x00000010", true),
            ("add-file", "0x00000002", false),
            ("write-attributes", "0x00000100", false),
            ("delete", "0x00010000", false),
            ("write-dac", "0x00040000", false),
            ("write-owner", "0x00080000", false),
            ("delete-child", "0x00000040", false),
            ("generic-write", "GW", false),
        ] {
            let path = parent.path().join(name);
            let descriptor = descriptor_from_sddl(&format!(
                "O:{sid}D:P(A;;FA;;;{sid})(A;;FA;;;SY)(A;;{everyone_access};;;WD)"
            ))
            .unwrap();
            let file = create_directory_fixture(&path, &descriptor, true);
            assert_eq!(directory_is_trusted_ancestor(&file).unwrap(), trusted, "{name}");
        }
    }

    #[test]
    fn private_owner_eligibility_rejects_unmigratable_owners_before_repair() {
        let user = user_sid().unwrap();
        let cases = vec![
            (format!("O:{user}"), true, "current user"),
            (format!("O:{SYSTEM_SID}"), true, "system"),
            (format!("O:{ADMINISTRATORS_SID}"), true, "legacy administrators"),
            (format!("O:{TRUSTED_INSTALLER_SID}"), false, "trusted installer"),
            ("O:AU".to_owned(), false, "authenticated users"),
        ];
        for (sddl, expected, name) in cases {
            let descriptor = descriptor_from_sddl(&sddl).unwrap();
            let mut owner = null_mut();
            let mut defaulted = 0;
            assert_ne!(
                unsafe { GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted) },
                0
            );
            assert_eq!(
                private_owner_is_eligible(owner, &user).unwrap(),
                expected,
                "{name}"
            );
        }

        let private_dacl = format!("(A;;FA;;;{user})(A;;FA;;;SY)");
        let installer = file_security_from_sddl(&format!(
            "O:{TRUSTED_INSTALLER_SID}D:P{private_dacl}"
        ));
        let error = existing_private_directory_needs_repair(&installer, &user)
            .expect_err("assessed a TrustedInstaller-owned leaf as repairable");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("owner is not repairable"), "{error}");
        let legacy = file_security_from_sddl(&format!("O:BAD:P{private_dacl}"));
        assert!(existing_private_directory_needs_repair(&legacy, &user).unwrap());
    }

    #[test]
    fn legacy_owner_repair_rejects_enabled_non_admin_group() {
        use windows_sys::Win32::Security::CheckTokenMembership;

        let descriptor = descriptor_from_sddl("O:AU").unwrap();
        let mut owner = null_mut();
        let mut defaulted = 0;
        assert_ne!(
            unsafe { GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted) },
            0
        );
        let mut member = 0;
        assert_ne!(
            unsafe { CheckTokenMembership(null_mut(), owner, &mut member) },
            0
        );
        assert_ne!(
            member, 0,
            "Authenticated Users must be enabled in the token"
        );
        assert!(
            !is_legacy_owner(owner),
            "accepted Authenticated Users as a legacy owner"
        );
    }
}
