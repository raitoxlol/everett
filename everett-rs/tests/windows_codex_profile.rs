#![cfg(windows)]

use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::null_mut;

use everett::{session, timefmt};
use serde_json::{json, Value};
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_SUCCESS},
    Security::{
        Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
            GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        GetTokenInformation, IsWellKnownSid, SetTokenInformation, TokenGroups, TokenOwner,
        TokenUser, WinBuiltinAdministratorsSid, DACL_SECURITY_INFORMATION,
        GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, SID_AND_ATTRIBUTES,
        TOKEN_ADJUST_DEFAULT, TOKEN_GROUPS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, PSID,
    },
    System::{
        SystemServices::SE_GROUP_OWNER,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

// Compile these settings tests without the unrelated Unix-only library tests.
#[path = "../src/install/settings.rs"]
mod settings;
#[path = "../src/windows_profile.rs"]
mod windows_profile;

fn everett(home: &Path, codex_home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_everett"));
    command
        .env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("EVERETT_HOME", home)
        .env("CODEX_HOME", codex_home);
    command
}

#[test]
fn repair_removes_other_spellings_of_codex_home() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("custom profile");
    let config = profile.join("config.toml");
    let apply = |repair: bool| {
        let mut command = everett(directory.path(), &profile);
        command.args(["install-mcp", "--codex", "--apply"]);
        if repair {
            command.arg("--repair");
        }
        command.output().unwrap()
    };
    let result = apply(false);
    assert!(result.status.success(), "{result:?}");

    let mut conflicting: toml_edit::DocumentMut =
        fs::read_to_string(&config).unwrap().parse().unwrap();
    let env = &mut conflicting["mcp_servers"]["everett"]["env"];
    env["codex_home"] = toml_edit::value("old");
    env["CoDeX_HoMe"] = toml_edit::value("older");
    env["EXTRA"] = toml_edit::value("keep");
    let conflicting = conflicting.to_string();
    fs::write(&config, &conflicting).unwrap();

    let result = apply(false);
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("multiple spellings of CODEX_HOME"));
    assert_eq!(fs::read_to_string(&config).unwrap(), conflicting);

    let result = apply(true);
    assert!(result.status.success(), "{result:?}");
    let repaired: toml::Value = fs::read_to_string(config).unwrap().parse().unwrap();
    let env = repaired["mcp_servers"]["everett"]["env"]
        .as_table()
        .unwrap();
    assert_eq!(env.len(), 2);
    assert_eq!(
        env["CODEX_HOME"].as_str(),
        profile.canonicalize().unwrap().to_str()
    );
    assert_eq!(env["EXTRA"].as_str(), Some("keep"));

    let backup = fs::read_dir(&profile)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("config.toml.everett-bak-")
        })
        .unwrap();
    assert_eq!(fs::read(backup).unwrap(), conflicting.as_bytes());
}

#[test]
fn learn_initializes_a_fresh_private_memory_store() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("home with spaces");
    let codex_home = directory.path().join("codex-home");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&codex_home).unwrap();

    let output = everett(&home, &codex_home)
        .args(["learn", "Windows memory initialization fixture"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "learn failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(home.join(".everett/core/inbox.jsonl").is_file());
    assert!(home.join(".everett/core/facts.sqlite3").is_file());
}

#[test]
fn discovery_uses_the_readable_local_profile_when_normalization_is_denied() {
    let profile = tempfile::tempdir().unwrap();
    let path = std::path::absolute(profile.path()).unwrap();
    windows_profile::DENY_NORMALIZATION.set(true);
    assert_eq!(
        windows_profile::resolve(&path).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(windows_profile::discovery_path(&path).unwrap(), path);
    assert!(windows_profile::discovery_path(&path.join("missing")).is_err());
}

#[test]
fn unc_comparison_ignores_prefix_and_case_but_distinguishes_aliases() {
    let configured = Path::new(r"\\fixture\Share\Prøfile");
    assert!(windows_profile::same_unc_path(
        configured,
        Path::new(r"\\?\UNC\FIXTURE\SHARE\PRØFILE")
    ));
    for different in [
        r"\\fixture\other\Prøfile",
        r"\\fixture\Share\alias",
        r"\\?\UNC\fixture\Share\alias\..\Prøfile",
        r"Z:\Share\Prøfile",
    ] {
        assert!(!windows_profile::same_unc_path(configured, Path::new(different)));
    }
}

// The Windows qualification job supplies a native loopback SMB share.
#[test]
fn smb_settings_updates_report_manual_install_without_staging() {
    let Some(share) = std::env::var_os("EVERETT_TEST_SMB_SHARE") else {
        return;
    };
    let share = Path::new(&share);
    let ancestor = share.parent().unwrap();
    assert_eq!(
        fs::read_dir(ancestor).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    println!("SMB normalized-path probe: {:?}", share.canonicalize());
    let home = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    for (installer, name, original) in [
        (
            "install-hooks",
            "hooks.json",
            b"{\"hooks\": {}}\r\n".as_slice(),
        ),
        (
            "install-mcp",
            "config.toml",
            b"model = 'custom'\r\n".as_slice(),
        ),
    ] {
        let profile = tempfile::tempdir_in(share).unwrap();
        let live = profile.path().join(name);
        fs::write(&live, original).unwrap();
        let result = everett(home.path(), profile.path())
            .args([installer, "--codex", "--apply"])
            .output()
            .unwrap();
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let entries = fs::read_dir(profile.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        let contents_changed = fs::read(&live).unwrap() != original;
        if result.status.success()
            || !output.contains("apply the printed settings manually")
            || entries != [name]
            || contents_changed
        {
            failures.push(format!(
                "{installer}: {output:?}, entries {entries:?}, contents changed: {contents_changed}"
            ));
        }
        let preview = everett(home.path(), profile.path())
            .args([installer, "--codex"])
            .output()
            .unwrap();
        assert!(preview.status.success(), "{preview:?}");
        let preview = String::from_utf8(preview.stdout).unwrap();
        assert!(preview.contains(name), "{preview}");
        if installer == "install-hooks" {
            let body = preview
                .lines()
                .filter(|line| !line.starts_with('#'))
                .collect::<Vec<_>>()
                .join("\n");
            let hooks: Value = serde_json::from_str(&body).unwrap();
            assert!(hooks["hooks"]["SessionStart"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("hook codex_session_start"));
        } else {
            let config: toml::Value = toml::from_str(&preview).unwrap();
            let entry = &config["mcp_servers"]["everett"];
            assert_eq!(entry["args"][0].as_str(), Some("mcp"));
            let printed_home = Path::new(entry["env"]["CODEX_HOME"].as_str().unwrap());
            assert_eq!(printed_home, std::path::absolute(profile.path()).unwrap());
            assert_eq!(
                printed_home,
                windows_profile::resolve(profile.path()).unwrap()
            );
            assert_eq!(fs::read(printed_home.join(name)).unwrap(), original);
            fs::write(&live, format!("{}\n{preview}", String::from_utf8_lossy(original))).unwrap();
            let unc_name = printed_home
                .to_str()
                .unwrap()
                .strip_prefix(r"\\")
                .unwrap();
            let alternate = PathBuf::from(format!(r"\\?\UNC\{}", unc_name.to_uppercase()));
            for selected in [profile.path(), &alternate] {
                let doctor = everett(home.path(), selected)
                    .arg("doctor")
                    .output()
                    .unwrap();
                let output = String::from_utf8(doctor.stdout).unwrap();
                if let Some(check) = output.lines().find(|line| {
                    line.starts_with("[ok  ]   codex") && line.contains("tools over stdio")
                }) {
                    println!("SMB preview and doctor for {selected:?}: {check}");
                } else {
                    failures.push(format!(
                        "doctor rejected the SMB preview for {selected:?}:\n{output}"
                    ));
                }
            }

            windows_profile::DENY_NORMALIZATION.set(true);
            let discovered = windows_profile::discovery_path(profile.path());
            let resolved = windows_profile::resolve(profile.path());
            windows_profile::DENY_NORMALIZATION.set(false);
            assert_eq!(discovered.unwrap(), printed_home);
            assert_eq!(resolved.unwrap(), printed_home);

            let sessions = profile.path().join("sessions/2026/12/04");
            fs::create_dir_all(&sessions).unwrap();
            let id = "smb-session";
            let title = "Quartz pipeline on the network share";
            fs::write(
                sessions.join("rollout.jsonl"),
                format!("{}\n", json!({"type": "session_meta", "payload": {"id": id, "cwd": home.path()}})),
            )
            .unwrap();
            fs::write(
                profile.path().join("session_index.jsonl"),
                format!("{}\n", json!({"id": id, "thread_name": title})),
            )
            .unwrap();
            let listing = everett(home.path(), profile.path())
                .args(["ls", "--harness", "codex", "--json"])
                .output()
                .unwrap();
            assert!(listing.status.success(), "{listing:?}");
            let listed: Vec<Value> = serde_json::from_slice(&listing.stdout).unwrap();
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(listed[0]["id"], id);
            assert_eq!(listed[0]["title"], title);
            let routing = everett(home.path(), profile.path())
                .args(["route", title, "--router", "local", "--json"])
                .output()
                .unwrap();
            assert!(routing.status.success(), "{routing:?}");
            let route: Value = serde_json::from_slice(&routing.stdout).unwrap();
            assert_eq!(route["decision"], "SESSION", "{route}");
            assert_eq!(route["session"]["id"], id);
            let resume_home = format!(
                "$selectedHome = '{}'",
                printed_home.to_str().unwrap().replace('\'', "''")
            );
            assert!(
                route["command"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .any(|line| line.trim() == resume_home),
                "{route}"
            );
            println!("SMB session listing and routing found {id}");
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn token_information(token: &OwnedHandle, class: i32) -> io::Result<Vec<usize>> {
    let mut bytes = 0;
    unsafe { GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut bytes) };
    if bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}

struct DefaultOwnerGuard {
    token: OwnedHandle,
    original: Vec<usize>,
}

impl Drop for DefaultOwnerGuard {
    fn drop(&mut self) {
        let original = unsafe { (*self.original.as_ptr().cast::<TOKEN_OWNER>()).Owner };
        let restore = TOKEN_OWNER { Owner: original };
        let _ = unsafe {
            SetTokenInformation(
                self.token.as_raw_handle(),
                TokenOwner,
                (&restore as *const TOKEN_OWNER).cast(),
                std::mem::size_of::<TOKEN_OWNER>() as u32,
            )
        };
    }
}

#[derive(Clone, Copy)]
enum GroupOwnerSelection {
    Any,
    Administrators,
}

fn group_default_owner_guard(
    selection: GroupOwnerSelection,
) -> io::Result<Option<DefaultOwnerGuard>> {
    let mut raw = null_mut();
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_ADJUST_DEFAULT,
            &mut raw,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let original = token_information(&token, TokenOwner)?;
    let groups = token_information(&token, TokenGroups)?;
    let groups = unsafe { &*groups.as_ptr().cast::<TOKEN_GROUPS>() };
    let entries = groups.Groups.as_ptr();
    let mut fallback: PSID = null_mut();
    let mut administrators: PSID = null_mut();
    for index in 0..groups.GroupCount as usize {
        let entry: &SID_AND_ATTRIBUTES = unsafe { &*entries.add(index) };
        if entry.Attributes & SE_GROUP_OWNER as u32 == 0 {
            continue;
        }
        if fallback.is_null() {
            fallback = entry.Sid;
        }
        if unsafe { IsWellKnownSid(entry.Sid, WinBuiltinAdministratorsSid) } != 0 {
            administrators = entry.Sid;
        }
    }
    let selected = match selection {
        GroupOwnerSelection::Any => {
            if administrators.is_null() { fallback } else { administrators }
        }
        GroupOwnerSelection::Administrators => administrators,
    };
    if selected.is_null() {
        return Ok(None);
    }
    let owner = TOKEN_OWNER { Owner: selected };
    if unsafe {
        SetTokenInformation(
            token.as_raw_handle(),
            TokenOwner,
            (&owner as *const TOKEN_OWNER).cast(),
            std::mem::size_of::<TOKEN_OWNER>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(DefaultOwnerGuard { token, original }))
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    assert!(!wide[..wide.len() - 1].contains(&0), "path contains NUL: {path:?}");
    wide
}

fn wide_string(wide: *mut u16) -> String {
    let mut len = 0;
    while unsafe { *wide.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) })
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
    Ok(wide_string(wide))
}

fn current_user_sid() -> io::Result<String> {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let user = token_information(&token, TokenUser)?;
    let user = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid)
}

struct NamedSecurity {
    owner: PSID,
    descriptor: LocalAllocation,
}

fn named_security(path: &Path, sections: u32) -> io::Result<NamedSecurity> {
    let wide = wide_path(path);
    let mut owner = null_mut();
    let mut group = null_mut();
    let mut dacl = null_mut();
    let mut descriptor = null_mut();
    let result = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            sections,
            &mut owner,
            &mut group,
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    Ok(NamedSecurity {
        owner,
        descriptor: LocalAllocation(descriptor),
    })
}

fn owner_sid(path: &Path) -> io::Result<String> {
    let security = named_security(path, OWNER_SECURITY_INFORMATION)?;
    sid_string(security.owner)
}

fn owner_and_current_user(path: &Path) -> (String, String) {
    let owner = owner_sid(path).expect("native owner query failed");
    let user = current_user_sid().expect("native current-user query failed");
    (owner, user)
}

fn security_descriptor_sddl(path: &Path) -> String {
    let sections = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let security = named_security(path, sections).expect("native security query failed");
    let mut wide = null_mut();
    let mut len = 0;
    if unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            security.descriptor.0,
            SDDL_REVISION_1,
            sections,
            &mut wide,
            &mut len,
        )
    } == 0
    {
        panic!("native SDDL conversion failed: {}", io::Error::last_os_error());
    }
    let _owned = LocalAllocation(wide.cast());
    wide_string(wide)
}

fn explicit_powershell(script: &str, envs: &[(&str, &Path)]) -> Command {
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let executable = system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let system_modules = system_root.join(r"System32\WindowsPowerShell\v1.0\Modules");
    let program_modules = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join(r"WindowsPowerShell\Modules");
    let module_path = std::env::join_paths([system_modules, program_modules]).unwrap();
    let mut command = Command::new(executable);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("PSModulePath", module_path);
    for (name, value) in envs {
        command.env(name, value);
    }
    command
}

fn grant_world_read(path: &Path) {
    let output = Command::new("icacls")
        .arg(path)
        .args(["/grant", "*S-1-1-0:(OI)(CI)(RX)"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "could not create the world-readable DACL fixture:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn create_junction(link: &Path, target: &Path) {
    let mut command = explicit_powershell(
        "$ErrorActionPreference = 'Stop'; Import-Module Microsoft.PowerShell.Management -ErrorAction Stop; New-Item -ItemType Junction -Path $env:EVERETT_JUNCTION -Target $env:EVERETT_JUNCTION_TARGET | Out-Null",
        &[("EVERETT_JUNCTION", link), ("EVERETT_JUNCTION_TARGET", target)],
    );
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "could not create the junction fixture:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn build_native_codex_stub(directory: &Path) -> PathBuf {
    let source = directory.join("codex-stub.rs");
    let executable = directory.join("codex.exe");
    fs::write(
        &source,
        r#"
fn main() {
    let mut observed = vec![
        std::env::var("CODEX_HOME").unwrap(),
        std::env::current_dir().unwrap().into_os_string().into_string().unwrap(),
    ];
    observed.extend(std::env::args().skip(1));
    std::fs::write(std::env::var_os("CODEX_TEST_CAPTURE").unwrap(), observed.join("\0")).unwrap();
    std::process::exit(23);
}
"#,
    )
    .unwrap();
    let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(source)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    executable
}

fn build_reply_capture_codex_stub(directory: &Path) -> PathBuf {
    let source = directory.join("codex-reply-stub.rs");
    let executable = directory.join("codex.exe");
    fs::write(
        &source,
        r###"
use std::path::{Path, PathBuf};

fn acl_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{}", rest));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let mut output = None;
    let mut index = 0;
    while index < args.len() {
        if args[index] == "-o" || args[index] == "--output-last-message" {
            output = args.get(index + 1).cloned();
            index += 2;
        } else {
            index += 1;
        }
    }
    if let Some(output) = output {
        std::fs::write(&output, "private answer").unwrap();
        let parent = Path::new(&output).parent().unwrap().to_path_buf();
        let capture = PathBuf::from(std::env::var_os("HOME").unwrap()).join("codex-reply-capture");
        let probe = PathBuf::from(std::env::var_os("HOME").unwrap()).join("default-owner-probe");
        std::fs::write(&probe, "probe").unwrap();
        let helper = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join("everett-test-acl-helper.exe");
        let output_capture = std::process::Command::new(helper)
            .args([
                "--exact",
                "codex_reply_acl_capture_helper",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("EVERETT_REPLY_PARENT", acl_path(&parent))
            .env("EVERETT_REPLY_PATH", &output)
            .env("EVERETT_REPLY_CAPTURE", &capture)
            .env("EVERETT_OWNER_PROBE", &probe)
            .output()
            .unwrap();
        assert!(
            output_capture.status.success(),
            "native ACL capture failed: {}{}",
            String::from_utf8_lossy(&output_capture.stdout),
            String::from_utf8_lossy(&output_capture.stderr)
        );
    }
    println!("stdout noise");
}
"###,
    )
    .unwrap();
    let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(source)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    fs::copy(
        std::env::current_exe().unwrap(),
        directory.join("everett-test-acl-helper.exe"),
    )
    .unwrap();
    executable
}

#[test]
fn codex_reply_acl_capture_helper() {
    let Some(capture) = std::env::var_os("EVERETT_REPLY_CAPTURE") else {
        return;
    };
    let parent = PathBuf::from(std::env::var_os("EVERETT_REPLY_PARENT").unwrap());
    let output = PathBuf::from(std::env::var_os("EVERETT_REPLY_PATH").unwrap());
    let probe = PathBuf::from(std::env::var_os("EVERETT_OWNER_PROBE").unwrap());
    let owner = owner_sid(&parent).expect("native reply-parent owner query failed");
    let user = current_user_sid().expect("native current-user query failed");
    let probe_owner = owner_sid(&probe).expect("native default-owner probe query failed");
    fs::write(
        capture,
        format!("{owner}\n{user}\n{}\n{probe_owner}", output.display()),
    )
    .unwrap();
}

const GROUP_OWNER_CHILD: &str = "EVERETT_TEST_GROUP_DEFAULT_OWNER_CHILD";

#[test]
fn codex_reply_lifecycle_uses_user_owner_under_a_group_default_owner_token() {
    if std::env::var_os(GROUP_OWNER_CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "codex_reply_lifecycle_uses_user_owner_under_a_group_default_owner_token",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(GROUP_OWNER_CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "group-owner child failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let Some(_guard) = group_default_owner_guard(GroupOwnerSelection::Any).unwrap() else {
        eprintln!("token has no owner-capable group for the group-owner fixture; skipping");
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("home");
    let codex_home = directory.path().join("codex-home");
    let cwd = directory.path().join("cwd");
    let bin = directory.path().join("bin");
    for path in [&home, &codex_home, &cwd, &bin] {
        fs::create_dir(path).unwrap();
    }
    build_reply_capture_codex_stub(&bin);

    let mut command = everett(&home, &codex_home);
    command
        .env("PATH", &bin)
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
        .args(["send", "go", "--spawn", "--harness", "codex", "--dir"])
        .arg(&cwd)
        .arg("--json");
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SYSTEMROOT", system_root);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "everett send failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["reply"], "private answer", "{receipt}");

    let capture = fs::read_to_string(home.join("codex-reply-capture")).unwrap();
    let lines = capture.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 4, "{capture:?}");
    assert_eq!(
        lines[0], lines[1],
        "reply directory owner was not the current user: {capture:?}"
    );
    assert_ne!(
        lines[3], lines[1],
        "the lifecycle did not run under a group-default owner token: {capture:?}"
    );
    let reply = PathBuf::from(lines[2]);
    let root = home.join(".everett").join("codex-replies").canonicalize().unwrap();
    assert!(
        reply.starts_with(&root),
        "reply escaped {root:?}: {reply:?}"
    );
    let relative = reply.strip_prefix(&root).unwrap();
    assert_eq!(relative.components().count(), 2, "{reply:?}");
    assert!(!reply.exists(), "reply file survived cleanup");
    assert!(
        !reply.parent().unwrap().exists(),
        "private reply directory survived cleanup"
    );
}

const GROUP_OWNER_UPGRADE_CHILD: &str = "EVERETT_TEST_GROUP_OWNER_UPGRADE_CHILD";

#[test]
fn codex_reply_lifecycle_upgrades_an_existing_group_owned_everett_dir() {
    if std::env::var_os(GROUP_OWNER_UPGRADE_CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "codex_reply_lifecycle_upgrades_an_existing_group_owned_everett_dir",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(GROUP_OWNER_UPGRADE_CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "group-owner upgrade child failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let Some(_guard) = group_default_owner_guard(GroupOwnerSelection::Administrators).unwrap()
    else {
        eprintln!("Administrators is not an owner-capable group in this token; skipping the legacy-owner upgrade fixture");
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("home");
    let codex_home = directory.path().join("codex-home");
    let cwd = directory.path().join("cwd");
    let bin = directory.path().join("bin");
    for path in [&home, &codex_home, &cwd, &bin] {
        fs::create_dir(path).unwrap();
    }
    build_reply_capture_codex_stub(&bin);

    let everett_dir = home.join(".everett");
    fs::create_dir(&everett_dir).unwrap();
    let (original_owner, user) = owner_and_current_user(&everett_dir);
    assert_eq!(
        original_owner, "S-1-5-32-544",
        "the fixture did not create an Administrators-owned .everett: user {user}, owner {original_owner}"
    );

    let mut command = everett(&home, &codex_home);
    command
        .env("PATH", &bin)
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
        .args(["send", "go", "--spawn", "--harness", "codex", "--dir"])
        .arg(&cwd)
        .arg("--json");
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SYSTEMROOT", system_root);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "everett send failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["reply"], "private answer", "{receipt}");

    let (repaired_owner, current_user) = owner_and_current_user(&everett_dir);
    assert_eq!(
        repaired_owner, current_user,
        "existing .everett owner was not upgraded to the current user"
    );
    let capture = fs::read_to_string(home.join("codex-reply-capture")).unwrap();
    let lines = capture.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 4, "{capture:?}");
    assert_eq!(lines[0], lines[1], "reply directory owner was not the current user: {capture:?}");
    assert_ne!(
        lines[3], lines[1],
        "the lifecycle did not run under a group-default owner token: {capture:?}"
    );
    let reply = PathBuf::from(lines[2]);
    let root = everett_dir.join("codex-replies").canonicalize().unwrap();
    assert!(reply.starts_with(&root), "reply escaped {root:?}: {reply:?}");
    assert!(!reply.exists(), "reply file survived cleanup");
    assert!(
        !reply.parent().unwrap().exists(),
        "private reply directory survived cleanup"
    );
}

#[test]
fn codex_reply_dacl_repair_waits_for_ancestor_validation() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    let everett_dir = target.join(".everett");
    let junction = directory.path().join("junction-home");
    let codex_home = directory.path().join("codex-home");
    let cwd = directory.path().join("cwd");
    let bin = directory.path().join("bin");
    for path in [&target, &everett_dir, &codex_home, &cwd, &bin] {
        fs::create_dir(path).unwrap();
    }
    grant_world_read(&everett_dir);
    let before = security_descriptor_sddl(&everett_dir);
    create_junction(&junction, &target);

    let mut command = everett(&junction, &codex_home);
    command
        .env("PATH", &bin)
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
        .args(["send", "go", "--spawn", "--harness", "codex", "--dir"])
        .arg(&cwd)
        .arg("--json");
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SYSTEMROOT", system_root);
    }
    let output = command.output().unwrap();
    assert!(
        !output.status.success(),
        "send unexpectedly followed the junction into reply setup:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        security_descriptor_sddl(&everett_dir),
        before,
        "validation failure still rewrote the redirected .everett DACL"
    );
    assert!(
        !everett_dir.join("codex-replies").exists(),
        "validation failure still created codex-replies through the junction"
    );
}

#[test]
fn powershell_resumes_codex_with_the_selected_home_and_restores_the_shell() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().join("Bob's [project]");
    fs::create_dir(&cwd).unwrap();
    let home = directory.path().join("Bob's $codex");
    let text = "Quartz pipeline migration for 'Bob' and \"Alice\" & %PATH% \\\"quoted\\\" 雪\\";
    let id = "session-id";
    let sessions = home.join("sessions/2026/12/04");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("rollout.jsonl"),
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}})
        ),
    )
    .unwrap();
    fs::write(
        home.join("session_index.jsonl"),
        format!("{}\n", json!({"id": id, "thread_name": text})),
    )
    .unwrap();
    let output = everett(directory.path(), &home)
        .args(["route", text, "--router", "local", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let route: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(route["decision"], "SESSION", "{route}");
    assert_eq!(route["session"]["id"], id);
    let command = route["command"].as_str().unwrap();

    let native = directory.path().join("native");
    let npm = directory.path().join("npm");
    let local = directory.path().join(r"project\node_modules");
    let npm_cmd = local.join(".bin");
    let wrapper = directory.path().join("standalone");
    let later = directory.path().join("later on PATH");
    fs::create_dir(&later).unwrap();
    fs::write(later.join("codex.exe"), "unexpected Codex executable").unwrap();
    fs::create_dir(&native).unwrap();
    let stub = build_native_codex_stub(&native);
    let npm_entry = npm.join(r"node_modules\@openai\codex\bin\codex.js");
    fs::create_dir_all(npm_entry.parent().unwrap()).unwrap();
    fs::write(&npm_entry, "").unwrap();
    fs::write(
        npm.join("codex.ps1"),
        r#"
$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent
if ($false) { & "$basedir/node.exe" "$basedir/node_modules/@openai/codex/bin/codex.js" $args }
throw 'npm shim invoked'
"#,
    )
    .unwrap();
    fs::copy(&stub, npm.join("node.exe")).unwrap();

    let local_entry = local.join(r"@openai\codex\bin\codex.js");
    fs::create_dir_all(local_entry.parent().unwrap()).unwrap();
    fs::write(&local_entry, "").unwrap();
    fs::create_dir(&npm_cmd).unwrap();
    fs::copy(stub, npm_cmd.join("node.exe")).unwrap();
    fs::write(
        npm_cmd.join("codex.cmd"),
        "@exit /b 19\r\nCALL :find_dp0\r\nnode \"%dp0%\\..\\@openai\\codex\\bin\\codex.js\" %*\r\n",
    )
    .unwrap();

    fs::create_dir(&wrapper).unwrap();
    fs::write(
        wrapper.join("codex.ps1"),
        r#"
$observed = @($env:CODEX_HOME, $PWD.Path) + $args
[IO.File]::WriteAllText($env:CODEX_TEST_CAPTURE, ($observed -join [char]0))
exit 23
"#,
    )
    .unwrap();

    let script = directory.path().join("resume.ps1");
    fs::write(
        &script,
        format!(
            "\u{feff}$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$env:Path = @($env:CODEX_TEST_BIN, $env:CODEX_TEST_LATER_BIN, $env:Path) -join [IO.Path]::PathSeparator
$env:CODEX_HOME = 'before'
{command}
$env:CODEX_HOME
$PWD.Path
$LASTEXITCODE
"
        ),
    )
    .unwrap();

    let capture = directory.path().join("codex-capture");
    for shell in ["powershell.exe", "pwsh.exe"] {
        for (bin, entry) in [
            (&native, None),
            (&npm, Some(&npm_entry)),
            (&npm_cmd, Some(&local_entry)),
            (&wrapper, None),
        ] {
            let output = Command::new(shell)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                ])
                .arg(&script)
                .current_dir(directory.path())
                .env("CODEX_TEST_BIN", bin)
                .env("CODEX_TEST_LATER_BIN", &later)
                .env("CODEX_TEST_CAPTURE", &capture)
                .output();
            let output = match output {
                Err(error)
                    if shell == "pwsh.exe" && error.kind() == std::io::ErrorKind::NotFound =>
                {
                    eprintln!("PowerShell 7 unavailable");
                    break;
                }
                output => output.unwrap(),
            };
            assert!(output.status.success(), "{shell} {bin:?}: {output:?}");
            let observed = fs::read_to_string(&capture).unwrap();
            fs::remove_file(&capture).unwrap();
            let mut fields = observed.split('\0');
            assert_eq!(fields.next(), home.canonicalize().unwrap().to_str());
            assert_eq!(
                Path::new(fields.next().unwrap()).canonicalize().unwrap(),
                cwd.canonicalize().unwrap(),
                "{shell} {bin:?}"
            );
            if let Some(entry) = entry {
                assert_eq!(
                    Path::new(fields.next().unwrap()).canonicalize().unwrap(),
                    entry.canonicalize().unwrap()
                );
            }
            assert_eq!(
                fields.collect::<Vec<_>>(),
                ["resume", id, text],
                "{shell} {bin:?}"
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            let mut lines = stdout.lines();
            assert_eq!(lines.next(), Some("before"));
            assert_eq!(
                Path::new(lines.next().unwrap()).canonicalize().unwrap(),
                directory.path().canonicalize().unwrap()
            );
            assert_eq!(lines.next(), Some("23"));
        }
    }
}

#[test]
fn uninstall_restores_windows_settings_and_is_repeatable() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let profile = home.join("custom profile");
    fs::create_dir_all(&profile).unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    let hooks = profile.join("hooks.json");
    let config = profile.join("config.toml");
    let claude = home.join(".claude/settings.json");
    let user_hook = json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"my-hook"}]}]}});
    fs::write(&hooks, user_hook.to_string()).unwrap();
    fs::write(&claude, user_hook.to_string()).unwrap();
    let user_config = "model = \"x\"\n\n[mcp_servers.other]\ncommand = \"other\"\n";
    fs::write(&config, user_config).unwrap();

    let run = |args: &[&str]| {
        let result = everett(home, &profile).args(args).output().unwrap();
        assert!(result.status.success(), "{args:?}: {result:?}");
        String::from_utf8_lossy(&result.stdout).into_owned()
    };
    run(&["install-hooks", "--codex", "--claude", "--apply"]);
    run(&["install-mcp", "--codex", "--apply"]);
    let installed = [&hooks, &config, &claude].map(|path| fs::read(path).unwrap());

    run(&["uninstall"]);
    assert_eq!([&hooks, &config, &claude].map(|path| fs::read(path).unwrap()), installed);

    let report = run(&["uninstall", "--apply"]);
    for path in [&hooks, &claude] {
        let settings: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(settings, user_hook, "{report}");
    }
    assert_eq!(fs::read_to_string(&config).unwrap(), user_config, "{report}");
    let again = run(&["uninstall", "--apply"]);
    assert!(again.contains("Nothing to remove"), "{again}");
}
