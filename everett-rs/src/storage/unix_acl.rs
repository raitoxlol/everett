use std::fs::File;
use std::io;

#[cfg(target_os = "macos")]
pub(super) fn grants_beyond_owner(file: &File, owner: u32) -> io::Result<bool> {
    darwin::grants_beyond_owner(file, owner, false)
}

#[cfg(target_os = "macos")]
pub(super) fn write_grants_beyond_owner(file: &File, owner: u32) -> io::Result<bool> {
    darwin::grants_beyond_owner(file, owner, true)
}

#[cfg(target_os = "macos")]
mod darwin {
    use std::ffi::{c_int, c_void};
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;

    const ACL_TYPE_EXTENDED: c_int = 0x100;
    const ACL_EXTENDED_ALLOW: c_int = 1;
    const ACL_EXTENDED_DENY: c_int = 2;
    const ACL_MAX_ENTRIES: c_int = 128;
    const ID_TYPE_UID: c_int = 0;
    const ACL_WRITE_DATA: u64 = 1 << 2;
    const ACL_DELETE: u64 = 1 << 4;
    const ACL_APPEND_DATA: u64 = 1 << 5;
    const ACL_DELETE_CHILD: u64 = 1 << 6;
    const ACL_WRITE_ATTRIBUTES: u64 = 1 << 8;
    const ACL_WRITE_EXTATTRIBUTES: u64 = 1 << 10;
    const ACL_WRITE_SECURITY: u64 = 1 << 12;
    const ACL_CHANGE_OWNER: u64 = 1 << 13;
    const ACL_WRITE_MASK: u64 = ACL_WRITE_DATA
        | ACL_DELETE
        | ACL_APPEND_DATA
        | ACL_DELETE_CHILD
        | ACL_WRITE_ATTRIBUTES
        | ACL_WRITE_EXTATTRIBUTES
        | ACL_WRITE_SECURITY
        | ACL_CHANGE_OWNER;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, acl_type: c_int) -> *mut c_void;
        fn acl_free(object: *mut c_void) -> c_int;
        fn acl_get_entry(acl: *mut c_void, entry_id: c_int, entry: *mut *mut c_void) -> c_int;
        fn acl_get_tag_type(entry: *mut c_void, tag_type: *mut c_int) -> c_int;
        fn acl_get_permset_mask_np(entry: *mut c_void, mask: *mut u64) -> c_int;
        fn acl_get_qualifier(entry: *mut c_void) -> *mut c_void;
        fn mbr_uuid_to_id(uuid: *const u8, id: *mut u32, id_type: *mut c_int) -> c_int;
    }

    struct OwnedAcl(*mut c_void);

    impl Drop for OwnedAcl {
        fn drop(&mut self) {
            let _ = unsafe { acl_free(self.0) };
        }
    }

    pub(super) fn grants_beyond_owner(file: &File, owner: u32, write_only: bool) -> io::Result<bool> {
        unsafe { *libc::__error() = 0 };
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if acl.is_null() {
            let error = io::Error::last_os_error();
            return if matches!(error.raw_os_error(), Some(0) | Some(libc::ENOENT)) {
                Ok(false)
            } else {
                Err(error)
            };
        }
        let _acl = OwnedAcl(acl);
        let euid = unsafe { libc::geteuid() };
        for index in 0..ACL_MAX_ENTRIES {
            let mut entry = std::ptr::null_mut();
            if unsafe { acl_get_entry(acl, index, &mut entry) } != 0 {
                break;
            }
            let mut tag = 0;
            if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
                return Err(io::Error::last_os_error());
            }
            match tag {
                ACL_EXTENDED_ALLOW => {}
                ACL_EXTENDED_DENY => continue,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unknown macOS ACL entry",
                    ))
                }
            }
            let mut mask = 0_u64;
            if unsafe { acl_get_permset_mask_np(entry, &mut mask) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let relevant = if write_only { mask & ACL_WRITE_MASK != 0 } else { mask != 0 };
            if !relevant {
                continue;
            }
            let qualifier = unsafe { acl_get_qualifier(entry) };
            if qualifier.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut uuid = [0_u8; 16];
            unsafe {
                std::ptr::copy_nonoverlapping(qualifier.cast::<u8>(), uuid.as_mut_ptr(), uuid.len())
            };
            let _ = unsafe { acl_free(qualifier) };
            let mut id = 0_u32;
            let mut id_type = -1;
            let status = unsafe { mbr_uuid_to_id(uuid.as_ptr(), &mut id, &mut id_type) };
            if status != 0 {
                return Err(if status > 0 {
                    io::Error::from_raw_os_error(status)
                } else {
                    io::Error::last_os_error()
                });
            }
            let owner_or_system = id_type == ID_TYPE_UID && (id == owner || id == euid || id == 0);
            if !owner_or_system {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn grants_beyond_owner(_file: &File, _owner: u32) -> io::Result<bool> {
    Ok(false)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn write_grants_beyond_owner(_file: &File, _owner: u32) -> io::Result<bool> {
    Ok(false)
}
