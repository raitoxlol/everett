use crate::config;
use std::process::Command;

pub fn issuer() -> String {
    config::get("auth.issuer", Some("EVERETT_AUTH_ISSUER"), "")
}

pub fn base_url() -> String {
    config::get("auth.base_url", Some("EVERETT_AUTH_BASE_URL"), "")
}

pub fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = vec![0u8; 256];
        // SAFETY: buf is a valid writable buffer; gethostname writes a NUL-terminated name.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut _, buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..end]).to_string();
            if !name.is_empty() {
                return name;
            }
        }
    }
    Command::new("hostname")
        .env_clear()
        .envs(crate::execution::inherited_os_env())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "this device".to_string())
}

#[cfg(windows)]
pub(crate) fn open_browser(url: &str) -> std::io::Result<()> {
    use std::ptr::null;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    if url[..url.len() - 1].contains(&0) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid browser URL"));
    }
    // ShellExecuteW opens the URL through the user's registered handler.
    let result = unsafe {
        ShellExecuteW(std::ptr::null_mut(), windows_sys::core::w!("open"), url.as_ptr(),
            null(), null(), SW_SHOWNORMAL)
    } as isize;
    if result <= 32 {
        return Err(std::io::Error::other(format!("browser launch failed (ShellExecuteW code {result})")));
    }
    Ok(())
}
