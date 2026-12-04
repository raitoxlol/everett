use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Console::{
            ClosePseudoConsole, CreatePseudoConsole, SetConsoleCtrlHandler, COORD,
            CTRL_BREAK_EVENT, CTRL_C_EVENT, HPCON,
        },
        Pipes::CreatePipe,
        Threading::{
            CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
            InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
            WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
            STARTUPINFOEXW,
        },
    },
};

use super::{PtyError, PtyOutput};

struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        // The output drain stays active until the pseudoconsole closes its pipe.
        unsafe { ClosePseudoConsole(self.0) };
    }
}

fn pipe() -> io::Result<(File, File)> {
    let mut read = null_mut();
    let mut write = null_mut();
    if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (File::from_raw_handle(read), File::from_raw_handle(write)) })
}

struct Attributes {
    pointer: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
}

impl Attributes {
    fn new(console: &Console) -> io::Result<Self> {
        let mut size = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let pointer = storage.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(pointer, 1, 0, &mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let attrs = Self {
            pointer,
            _storage: storage,
        };
        if unsafe {
            UpdateProcThreadAttribute(
                attrs.pointer,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console.0 as *const _,
                std::mem::size_of::<HPCON>(),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(attrs)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.pointer) };
    }
}

struct Connector(OwnedHandle);

impl Connector {
    fn handle(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    fn status(&self) -> io::Result<Option<i32>> {
        match unsafe { WaitForSingleObject(self.handle(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(self.handle(), &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(code as i32))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Connector {
    fn drop(&mut self) {
        if matches!(self.status(), Ok(None)) {
            // Use the owned handle, never a PID or the background session's tree.
            unsafe {
                TerminateProcess(self.handle(), 1);
                WaitForSingleObject(self.handle(), 1000);
            }
        }
    }
}

fn quote(arg: &str) -> String {
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        let count = if ch == '"' { slashes * 2 + 1 } else { slashes };
        quoted.extend(std::iter::repeat_n('\\', count));
        quoted.push(ch);
        slashes = 0;
    }
    quoted.extend(std::iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn spawn(argv: &[String], cwd: &str, console: &Console) -> io::Result<(Connector, u32)> {
    if argv.iter().any(|arg| arg.contains('\0')) || cwd.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid connector arguments",
        ));
    }
    let attrs = Attributes::new(console)?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attrs.pointer;
    let program = wide(&argv[0]);
    let cwd = wide(cwd);
    let mut command = wide(
        &argv
            .iter()
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(" "),
    );
    let mut env: Vec<_> = crate::execution::inherited_env().into_iter().collect();
    env.sort_by_cached_key(|(name, _)| name.to_ascii_uppercase());
    let env: Vec<u16> = env
        .into_iter()
        .flat_map(|(name, value)| wide(&format!("{name}={value}")))
        .chain([0, 0])
        .collect();
    let mut info = PROCESS_INFORMATION::default();
    // The environment and argument buffers live through CreateProcessW.
    if unsafe {
        CreateProcessW(
            program.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let _thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
    Ok((
        Connector(unsafe { OwnedHandle::from_raw_handle(info.hProcess) }),
        info.dwProcessId,
    ))
}

static CANCELLED: AtomicBool = AtomicBool::new(false);
static ATTACH: Mutex<()> = Mutex::new(());

unsafe extern "system" fn cancel(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        CANCELLED.store(true, Ordering::Relaxed);
        1
    } else {
        0
    }
}

struct CancelHandler;

impl CancelHandler {
    fn install() -> io::Result<Self> {
        CANCELLED.store(false, Ordering::Relaxed);
        if unsafe { SetConsoleCtrlHandler(Some(cancel), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self)
    }
}

impl Drop for CancelHandler {
    fn drop(&mut self) {
        unsafe { SetConsoleCtrlHandler(Some(cancel), 0) };
    }
}

pub(super) fn run(
    argv: &[String],
    cwd: &str,
    timeout: f64,
    receipt: &str,
    target_pid: u32,
    proof_deadline: Option<Instant>,
) -> Result<PtyOutput, PtyError> {
    if argv.is_empty() || receipt.is_empty() || !timeout.is_finite() || timeout <= 0.0 {
        return Err(PtyError::before_launch("invalid PTY command or timeout"));
    }
    let _exclusive = ATTACH
        .try_lock()
        .map_err(|_| PtyError::before_launch("another Claude connector is active"))?;
    let _handler = CancelHandler::install().map_err(PtyError::before_launch)?;
    let (input_read, mut input) = pipe().map_err(PtyError::before_launch)?;
    let (mut output, output_write) = pipe().map_err(PtyError::before_launch)?;
    let mut handle = 0;
    let result = unsafe {
        CreatePseudoConsole(
            COORD { X: 100, Y: 24 },
            input_read.as_raw_handle(),
            output_write.as_raw_handle(),
            0,
            &mut handle,
        )
    };
    if result < 0 {
        return Err(PtyError::before_launch(format!(
            "could not create the Windows pseudoconsole ({result:#x})"
        )));
    }
    let console = Console(handle);
    drop(input_read);
    drop(output_write);

    let received = Arc::new(Mutex::new(Vec::new()));
    let buffer = Arc::clone(&received);
    let reader = std::thread::Builder::new()
        .spawn(move || {
            let mut chunk = [0; 4096];
            while let Ok(count @ 1..) = output.read(&mut chunk) {
                let mut bytes = buffer.lock().unwrap();
                let remaining = 131_072usize.saturating_sub(bytes.len());
                bytes.extend_from_slice(&chunk[..count.min(remaining)]);
            }
        })
        .map_err(PtyError::before_launch)?;
    let (connector, client_pid) = spawn(argv, cwd, &console).map_err(PtyError::before_launch)?;
    if client_pid == target_pid {
        // A newly created process cannot own the existing daemon's handle.
        return Err(PtyError::after_launch("connector PID matched the target daemon"));
    }
    let started = Instant::now();
    let mut deadline = started + Duration::from_secs_f64(timeout.min(300.0));
    if let Some(limit) = proof_deadline {
        deadline = deadline.min(limit);
    }
    let mut detach = false;
    let (code, timed_out, cancelled) = loop {
        if let Some(code) = connector.status().map_err(PtyError::after_launch)? {
            break (code, false, false);
        }
        if CANCELLED.load(Ordering::Relaxed) {
            break (-1, false, true);
        }
        if !detach
            && received
                .lock()
                .unwrap()
                .windows(receipt.len())
                .any(|bytes| bytes == receipt.as_bytes())
        {
            let _ = input.write_all(b"\x1a");
            detach = true;
            deadline = Instant::now() + Duration::from_secs(2);
            if let Some(limit) = proof_deadline {
                deadline = deadline.min(limit);
            }
        }
        if Instant::now() >= deadline {
            break (if detach { 0 } else { -1 }, !detach, false);
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    drop(connector);
    drop(input);
    drop(console);
    let _ = reader.join();
    let output = String::from_utf8_lossy(&received.lock().unwrap()).into_owned();
    Ok(PtyOutput {
        client_pid,
        code,
        output,
        timed_out,
        cancelled,
    })
}
