use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use wait_timeout::ChildExt;

#[derive(Debug)]
pub struct RunOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// `subprocess.run(capture_output=True, stdin=DEVNULL, timeout=)` — drains both pipes on
/// reader threads so a chatty child can't deadlock on a full pipe.
pub fn run_capture(
    command: &[String],
    cwd: Option<&str>,
    env: &HashMap<String, String>,
    timeout: f64,
) -> Result<RunOutput, String> {
    run_inner(command, cwd, env, timeout, None)
}

pub(crate) fn run_capture_os<S: AsRef<OsStr>>(
    command: &[S],
    cwd: Option<&str>,
    env: &crate::execution::ChildEnv,
    timeout: f64,
) -> Result<RunOutput, String> {
    run_inner(command, cwd, env, timeout, None)
}

/// Same, but feeds `input` to the child's stdin (`subprocess.run(input=...)`).
pub fn run_capture_stdin(
    command: &[String],
    cwd: Option<&str>,
    env: &HashMap<String, String>,
    timeout: f64,
    input: Option<&str>,
) -> Result<RunOutput, String> {
    run_inner(command, cwd, env, timeout, input)
}

fn run_inner<S: AsRef<OsStr>>(
    command: &[S],
    cwd: Option<&str>,
    env: &HashMap<String, impl AsRef<OsStr>>,
    timeout: f64,
    input: Option<&str>,
) -> Result<RunOutput, String> {
    if command.is_empty() {
        return Err("empty command".to_string());
    }
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(env);
    if let Some(cwd) = cwd {
        if !cwd.is_empty() {
            cmd.current_dir(cwd);
        }
    }
    // Own process group so a timeout kills the whole tree, not just the direct child.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // Feed stdin from its own thread: writing inline would block past the
    // pipe buffer before the readers start or the timeout clock runs.
    let t_in = match (child.stdin.take(), input) {
        (Some(mut stdin), Some(text)) => {
            let bytes = text.as_bytes().to_vec();
            Some(std::thread::spawn(move || {
                use std::io::Write;
                let _ = stdin.write_all(&bytes);
            }))
        }
        _ => None,
    };
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let timed_out;
    let code;
    let wait = if timeout.is_nan() {
        0.001
    } else {
        timeout.clamp(0.001, 365.0 * 86400.0)
    };
    match child.wait_timeout(Duration::from_secs_f64(wait)) {
        Ok(Some(status)) => {
            timed_out = false;
            code = status.code().unwrap_or(-1);
        }
        Ok(None) => {
            timed_out = true;
            code = -1;
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        Err(e) => return Err(e.to_string()),
    }
    if let Some(t_in) = t_in {
        let _ = t_in.join();
    }
    let out = t_out.join().unwrap_or_default();
    let err = t_err.join().unwrap_or_default();
    Ok(RunOutput { code, stdout: out, stderr: err, timed_out })
}

/// `shutil.which(bin, path=...)`.
pub fn which(bin: &str, path_env: &str) -> Option<String> {
    std::env::split_paths(path_env).find_map(|dir| {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &dir
        };
        resolve_executable(&dir.join(bin))
    })
}

/// Resolve PATH entries relative to the directory where the child will run.
pub(crate) fn which_in(bin: &str, path_env: &str, cwd: &Path, pathext: Option<&str>) -> Option<String> {
    which_in_os(OsStr::new(bin), OsStr::new(path_env), cwd, pathext.map(OsStr::new))?.to_str().map(str::to_owned)
}

/// Native-path form of `which_in`; PATH entries need not be valid Unicode.
pub(crate) fn which_in_os(
    bin: &OsStr,
    path_env: &OsStr,
    cwd: &Path,
    pathext: Option<&OsStr>,
) -> Option<PathBuf> {
    std::env::split_paths(path_env).find_map(|dir| {
        resolve_executable_path(&cwd.join(dir).join(bin), pathext)
    })
}

fn resolve_executable(path: &Path) -> Option<String> {
    #[cfg(windows)]
    let pathext = std::env::var("PATHEXT").ok();
    #[cfg(not(windows))]
    let pathext: Option<String> = None;
    resolve_executable_path(path, pathext.as_deref().map(OsStr::new))?.to_str().map(str::to_owned)
}

#[cfg(unix)]
fn resolve_executable_path(path: &Path, _pathext: Option<&OsStr>) -> Option<PathBuf> {
    is_executable_path(path).then(|| path.to_path_buf())
}

#[cfg(windows)]
fn resolve_executable_path(path: &Path, pathext: Option<&OsStr>) -> Option<PathBuf> {
    if is_executable_path(path) {
        return Some(path.to_path_buf());
    }
    if path.extension().is_none() {
        let extensions = pathext.and_then(|value| value.to_str()).unwrap_or(".COM;.EXE;.BAT;.CMD");
        return extensions
            .split(';')
            .filter_map(|extension| extension.strip_prefix('.'))
            .filter(|extension| runnable_windows_extension(extension))
            .map(|extension| path.with_extension(extension))
            .find(|candidate| candidate.is_file());
    }
    None
}

#[cfg(unix)]
pub(crate) fn is_executable_path(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(windows)]
fn runnable_windows_extension(extension: &str) -> bool {
    ["com", "exe", "bat", "cmd"].iter().any(|allowed| extension.eq_ignore_ascii_case(allowed))
}

#[cfg(windows)]
pub(crate) fn is_executable_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(runnable_windows_extension) && path.is_file()
}

pub fn is_executable(path: &str) -> bool {
    is_executable_path(Path::new(path))
}

/// True when `name` runs: an executable file path, or a bare name on PATH.
pub fn executable_ok(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let path = std::path::Path::new(name);
    if name.contains('/') || (cfg!(windows) && (name.contains('\\') || path.components().count() > 1)) {
        return resolve_executable(path).is_some();
    }
    let path_env = std::env::var("PATH").unwrap_or_default();
    which(name, &path_env).is_some()
}

const SHLEX_SAFE: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789@%_+=:,./-";

/// `shlex.quote`.
pub fn shlex_quote(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|c| SHLEX_SAFE.contains(c)) {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

/// `shlex.join`.
pub fn shlex_join(command: &[String]) -> String {
    command.iter().map(|a| shlex_quote(a)).collect::<Vec<_>>().join(" ")
}


/// `ps -axo command` output (empty on failure).
pub fn ps_commands() -> String {
    let Ok(mut child) = Command::new("ps")
        .args(["-axo", "command"])
        .env_clear()
        .envs(crate::execution::inherited_os_env())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
    else {
        return String::new();
    };
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    let _ = child.wait();
    out
}

/// True when the process exists.
#[cfg(unix)]
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn open_process(pid: i32, access: u32) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Threading::OpenProcess;

    if pid <= 1 {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // OpenProcess returns an owned handle or NULL.
    let handle = unsafe { OpenProcess(access, 0, pid as u32) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) })
}

#[cfg(windows)]
pub fn pid_alive(pid: i32) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, PROCESS_SYNCHRONIZE};

    match open_process(pid, PROCESS_SYNCHRONIZE) {
        // A running process's handle stays unsignaled until it exits.
        Ok(handle) => unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT },
        Err(error) => error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32),
    }
}

/// Kernel process start identity, including the boot identity. Unknown platforms fail closed.
pub fn process_identity(pid: i32) -> Option<String> {
    if pid <= 1 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let fields: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        if matches!(*fields.first()?, "Z" | "X") {
            return None;
        }
        let start: u64 = fields.get(19)?.parse().ok()?;
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(format!("linux:{}:{start}", boot.trim()))
    }
    #[cfg(target_os = "macos")]
    {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_bsdinfo>();
        // The kernel initializes the full buffer only when it returns its exact size.
        let read = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size as i32) };
        if read != size as i32 {
            return None;
        }
        let info = unsafe { info.assume_init() };
        if info.pbi_pid != pid as u32 || info.pbi_status == libc::SZOMB {
            return None;
        }
        let mut boot = std::mem::MaybeUninit::<libc::timeval>::uninit();
        let mut size = std::mem::size_of::<libc::timeval>();
        let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
        let result = unsafe { libc::sysctl(mib.as_mut_ptr(), 2, boot.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
        if result != 0 || size != std::mem::size_of::<libc::timeval>() {
            return None;
        }
        let boot = unsafe { boot.assume_init() };
        Some(format!("macos:{}:{}:{}:{}", boot.tv_sec, boot.tv_usec, info.pbi_start_tvsec, info.pbi_start_tvusec))
    }
    #[cfg(windows)]
    {
        windows_process_start(pid).map(|started| format!("windows:{started}"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    None
}

#[cfg(windows)]
pub(crate) fn windows_process_start(pid: i32) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION};

    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // All output pointers refer to live, writable FILETIME values.
    let success = unsafe {
        GetProcessTimes(process.as_raw_handle(), &mut creation, &mut exit, &mut kernel, &mut user)
    };
    if success == 0 || exit.dwHighDateTime != 0 || exit.dwLowDateTime != 0 {
        return None;
    }
    Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

#[cfg(windows)]
pub(crate) fn windows_process_entries() -> Vec<(i32, i32, String)> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    // The valid snapshot is an owned kernel handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut entries = Vec::new();
    // The Tool Help API writes into the supplied, sized entry.
    let mut present = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while present != 0 {
        let name_len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
        entries.push((
            entry.th32ProcessID as i32,
            entry.th32ParentProcessID as i32,
            String::from_utf16_lossy(&entry.szExeFile[..name_len]),
        ));
        present = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    entries
}

pub(crate) fn current_parent_pid() -> i32 {
    #[cfg(unix)]
    {
        std::os::unix::process::parent_id() as i32
    }
    #[cfg(windows)]
    {
        let pid = std::process::id() as i32;
        parent_args(pid).map_or(0, |(parent, _)| parent)
    }
}

#[cfg(windows)]
pub fn parent_args(pid: i32) -> Option<(i32, String)> {
    let (_, parent, name) = windows_process_entries().into_iter().find(|(id, _, _)| *id == pid)?;
    if windows_process_start(parent)? > windows_process_start(pid)? {
        return None;
    }
    Some((parent, name))
}

#[cfg(unix)]
/// Parent pid and full command line of a process: `/proc` on Linux, one `ps` call elsewhere.
pub fn parent_args(pid: i32) -> Option<(i32, String)> {
    if let (Ok(stat), Ok(cmdline)) =
        (std::fs::read_to_string(format!("/proc/{pid}/stat")), std::fs::read(format!("/proc/{pid}/cmdline")))
    {
        // comm sits in parentheses and may contain spaces; ppid is the second field after it.
        let ppid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()?;
        let args = cmdline.split(|b| *b == 0).filter(|a| !a.is_empty()).map(String::from_utf8_lossy).collect::<Vec<_>>();
        return Some((ppid, args.join(" ")));
    }
    let out = Command::new("ps")
        .args(["-o", "ppid=,args=", "-p", &pid.to_string()])
        .env_clear()
        .envs(crate::execution::inherited_os_env())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (ppid, args) = text.trim().split_once(char::is_whitespace)?;
    Some((ppid.trim().parse().ok()?, args.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::mpsc;

    #[test]
    fn finds_a_harness_in_a_path_with_spaces() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("harness tools");
        std::fs::create_dir(&bin).unwrap();
        let executable = bin.join(if cfg!(windows) { "fixture.exe" } else { "fixture" });
        std::fs::write(&executable, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        let search = std::env::join_paths([tmp.path(), &bin]).unwrap();
        let found = which("fixture", search.to_str().unwrap()).expect("fixture is on PATH");
        assert_eq!(std::fs::canonicalize(found).unwrap(), executable.canonicalize().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn process_identity_requires_a_live_process() {
        let pid = std::process::id() as i32;
        assert!(pid_alive(pid));
        assert!(process_identity(pid).unwrap().starts_with("windows:"));
        assert!(!pid_alive(0));
        assert_eq!(process_identity(0), None);
    }

    #[cfg(unix)]
    fn env() -> HashMap<String, String> {
        HashMap::from([("PATH".to_string(), std::env::var("PATH").unwrap_or_default())])
    }

    /// Run on a helper thread so a deadlock fails the test instead of hanging it.
    #[cfg(unix)]
    fn within(secs: u64, command: Vec<String>, timeout: f64, input: String) -> RunOutput {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(run_capture_stdin(&command, None, &env(), timeout, Some(&input)));
        });
        rx.recv_timeout(Duration::from_secs(secs))
            .expect("run_capture_stdin hung past its own timeout")
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn large_input_echoed_back_does_not_deadlock() {
        let input = "x".repeat(1 << 20);
        let out = within(30, vec!["cat".into()], 20.0, input.clone());
        assert!(!out.timed_out);
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.len(), input.len());
    }

    #[cfg(unix)]
    #[test]
    fn timeout_holds_when_child_never_reads_large_input() {
        let input = "x".repeat(1 << 20);
        let started = std::time::Instant::now();
        let out = within(15, vec!["sleep".into(), "30".into()], 0.5, input);
        assert!(out.timed_out);
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn nan_timeout_does_not_panic() {
        run_capture(&["true".to_string()], None, &HashMap::new(), f64::NAN).unwrap();
    }
}
