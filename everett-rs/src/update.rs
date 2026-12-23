//! `everett setup update`: install the latest published release in place.
//!
//! Only the official release of this repository can be installed, and only forward.
//! No message, peer or setting can name another version or address. Nothing here
//! runs unless asked for, or unless the owner turned automatic updates on.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::{EverettError, Result};
use crate::session::{home, now};

const RELEASES: &str = "https://github.com/raitoxlol/everett/releases";
const AUTO_KEY: &str = "auto_update";
const CHECK_EVERY: f64 = 86_400.0;
const MAX_ARCHIVE: u64 = 200 * 1024 * 1024;

#[derive(Default)]
pub struct Options {
    pub apply: bool,
    pub rollback: bool,
    pub auto: Option<String>,
    /// Started by a hook or the relay receiver: stay quiet and only replace the binary.
    pub background: bool,
    pub json: bool,
}

fn fail(message: impl Into<String>) -> EverettError {
    EverettError::new(6, message.into())
}

fn target() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        _ => return None,
    })
}

/// Tests may use a server on this machine. Any other override is ignored.
fn releases() -> String {
    std::env::var("EVERETT_UPDATE_URL").ok()
        .filter(|url| url::Url::parse(url).is_ok_and(|url| url.scheme() == "http" && url.host_str() == Some("127.0.0.1")))
        .unwrap_or_else(|| RELEASES.to_owned())
}

fn get(url: &str, redirects: u32, limit: u64) -> Result<(Option<String>, Vec<u8>)> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .https_only(!url.starts_with("http://127.0.0.1"))
        .max_redirects(redirects)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent.get(url).call().map_err(|error| fail(format!("cannot reach the release server: {error}")))?;
    let status = response.status().as_u16();
    if status >= 400 {
        return Err(fail(format!("the release server returned HTTP {status} for {url}")));
    }
    let location = response.headers().get("location").and_then(|value| value.to_str().ok()).map(str::to_owned);
    let body = response.body_mut().with_config().limit(limit).read_to_vec()
        .map_err(|error| fail(format!("the download did not finish: {error}")))?;
    Ok((location, body))
}

fn latest() -> Result<Version> {
    let (location, _) = get(&format!("{}/latest", releases()), 0, 1024 * 1024)?;
    location.as_deref()
        .and_then(|url| url.rsplit_once("/tag/v"))
        .and_then(|(_, version)| Version::parse(version).ok())
        .filter(|version| version.pre.is_empty())
        .ok_or_else(|| fail("the release server did not name a latest version"))
}

fn installed() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("package version is semver")
}

/// Where this install lives, or why another tool must update it.
fn destination() -> Result<PathBuf> {
    let (path, _) = crate::install::launcher_path().ok_or_else(|| fail("cannot find the running everett binary"))?;
    let real = path.canonicalize().map_err(|error| fail(format!("cannot resolve {}: {error}", path.display())))?;
    let has = |name: &str| real.components().any(|part| part.as_os_str() == name);
    if has("Cellar") {
        return Err(EverettError::new(2, "Homebrew installed this Everett. Run `brew upgrade everett`."));
    }
    if real.starts_with("/nix/store") {
        return Err(EverettError::new(2, "Nix installed this Everett. Update it there."));
    }
    if has("target") && (has("debug") || has("release")) && std::env::var_os("EVERETT_UPDATE_URL").is_none() {
        return Err(EverettError::new(2, "This is a development build. Install a release before updating."));
    }
    Ok(path)
}

fn previous(destination: &Path) -> PathBuf {
    destination.with_file_name(if cfg!(windows) { "everett.previous.exe" } else { "everett.previous" })
}

fn reported_version(binary: &Path) -> Option<Version> {
    let command = [binary.to_string_lossy().into_owned(), "--version".to_owned()];
    let out = crate::proc::run_capture(&command, None, &crate::execution::inherited_env(), 10.0).ok()?;
    let line = (out.code == 0).then(|| out.stdout.lines().next().map(str::to_owned))??;
    Version::parse(line.strip_prefix("everett ")?.trim()).ok()
}

/// Download, verify and unpack `version` next to `destination`, ready to rename.
fn stage(version: &Version, destination: &Path) -> Result<tempfile::TempPath> {
    let target = target().ok_or_else(|| EverettError::new(2, "There is no published binary for this system."))?;
    let archive = format!("everett-{target}.{}", if cfg!(windows) { "zip" } else { "tar.gz" });
    let base = format!("{}/download/v{version}/{archive}", releases());
    let (_, listed) = get(&format!("{base}.sha256"), 5, 4096)?;
    let listed = String::from_utf8_lossy(&listed).into_owned();
    let expected = match listed.split_whitespace().collect::<Vec<_>>()[..] {
        [sum, name] if name.trim_start_matches('*') == archive => sum.to_ascii_lowercase(),
        _ => return Err(fail(format!("the checksum file does not name {archive}"))),
    };
    let (_, bytes) = get(&base, 5, MAX_ARCHIVE)?;
    if hex::encode(Sha256::digest(&bytes)) != expected {
        return Err(fail(format!("checksum mismatch for {archive}; nothing was changed")));
    }
    let io = |error: std::io::Error| fail(format!("cannot unpack the release: {error}"));
    let scratch = tempfile::tempdir().map_err(io)?;
    let packed = scratch.path().join(&archive);
    fs::write(&packed, bytes).map_err(io)?;
    let status = std::process::Command::new("tar").arg("-xf").arg(&packed).arg("-C").arg(scratch.path())
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).status().map_err(io)?;
    let name = if cfg!(windows) { "everett.exe" } else { "everett" };
    let unpacked = scratch.path().join(format!("everett-{target}")).join(name);
    if !status.success() || !unpacked.is_file() {
        return Err(fail("the release archive has an unexpected layout; nothing was changed"));
    }
    let folder = destination.parent().ok_or_else(|| fail("the install folder is missing"))?;
    let staged = tempfile::Builder::new().prefix(".everett-update.").suffix(if cfg!(windows) { ".exe" } else { "" })
        .tempfile_in(folder)
        .map_err(|error| fail(format!("cannot write to {}: {error}", folder.display())))?
        .into_temp_path();
    fs::copy(&unpacked, &staged).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).map_err(io)?;
    }
    if reported_version(&staged).as_ref() != Some(version) {
        return Err(fail(format!("the downloaded binary does not run as {version}; nothing was changed")));
    }
    Ok(staged)
}

/// Keep the current binary (or link) as `everett.previous`, then put `staged` in place.
fn swap(staged: tempfile::TempPath, destination: &Path) -> Result<()> {
    let backup = previous(destination);
    let failed = |error: std::io::Error| fail(format!("cannot replace {}: {error}", destination.display()));
    fs::rename(destination, &backup).map_err(failed)?;
    if let Err(error) = staged.persist(destination) {
        let _ = fs::rename(&backup, destination);
        return Err(failed(error.error));
    }
    Ok(())
}

fn stamp_path() -> PathBuf {
    home().join(".everett").join("update.json")
}

fn stamp() -> Value {
    fs::read(stamp_path()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or(Value::Null)
}

fn record(latest: Option<&Version>) {
    let latest = latest.map(Version::to_string).map_or_else(|| stamp()["latest"].clone(), Value::String);
    let folder = home().join(".everett");
    if crate::storage::private_dir(&folder).is_ok() {
        let _ = crate::storage::save(&stamp_path(), json!({"checked_at": now(), "latest": latest}).to_string().as_bytes());
    }
}

pub fn auto_enabled() -> bool {
    crate::config::get(AUTO_KEY, None, "off") == "on"
}

/// Start a quiet update in the background when automatic updates are on and the
/// last check is a day old. Cheap enough for a session-start hook.
pub fn start_if_due() {
    if !auto_enabled() || now() - stamp()["checked_at"].as_f64().unwrap_or(0.0) < CHECK_EVERY {
        return;
    }
    let Ok(program) = std::env::current_exe() else { return };
    let mut command = std::process::Command::new(program);
    command.args(["setup", "update", "--background"])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let _ = command.spawn();
}

/// One line for a starting agent when an earlier check found a newer release.
pub fn notice() -> Option<String> {
    let latest = Version::parse(stamp()["latest"].as_str()?).ok()?;
    (latest > installed()).then(|| format!(
        "Everett {latest} is available (this is {}). To install it, run `everett setup update --apply`.", installed()))
}

/// Point registrations that start another Everett at the new one. Each command
/// backs up the settings file it edits and touches only Everett's own entries.
fn align(destination: &Path) -> Vec<String> {
    let program = destination.to_string_lossy().into_owned();
    let mut repaired = Vec::new();
    for point in crate::access_points::collect() {
        let Some((harness, kind)) = point.name.split_once(' ') else { continue };
        let same = Path::new(&point.path) == destination;
        let flag = format!("--{harness}");
        let args: Vec<&str> = match kind {
            _ if same || harness == "running" || harness == "hermes" => continue,
            "hooks" => vec!["setup", "hooks", &flag, "--apply"],
            "mcp" => vec!["setup", "mcp", &flag, "--repair", "--apply"],
            _ => continue,
        };
        let command: Vec<String> = std::iter::once(program.clone()).chain(args.into_iter().map(str::to_owned)).collect();
        if crate::proc::run_capture(&command, None, &std::env::vars().collect(), 30.0).is_ok_and(|out| out.code == 0) {
            repaired.push(point.name);
        }
    }
    repaired
}

fn update(options: &Options) -> Result<Value> {
    if let Some(choice) = &options.auto {
        crate::config::set_value(AUTO_KEY, choice).map_err(|error| fail(format!("cannot save the setting: {error}")))?;
        return Ok(json!({"auto": choice, "current": installed().to_string()}));
    }
    let lock_path = home().join(".everett").join("update.lock");
    crate::storage::private_dir(&home().join(".everett"))?;
    let lock = fs::OpenOptions::new().create(true).write(true).truncate(false).open(&lock_path)
        .map_err(|error| fail(format!("cannot open {}: {error}", lock_path.display())))?;
    if fs2::FileExt::try_lock_exclusive(&lock).is_err() {
        return Err(EverettError::new(4, "Another Everett update is running."));
    }
    let current = installed();
    if options.rollback {
        let destination = destination()?;
        let backup = previous(&destination);
        let version = reported_version(&backup)
            .ok_or_else(|| EverettError::new(2, format!("There is no earlier version at {}.", backup.display())))?;
        let aside = destination.with_file_name(if cfg!(windows) { ".everett-rollback.exe" } else { ".everett-rollback" });
        let failed = |error: std::io::Error| fail(format!("cannot restore {}: {error}", backup.display()));
        fs::rename(&destination, &aside).map_err(failed)?;
        if let Err(error) = fs::rename(&backup, &destination) {
            let _ = fs::rename(&aside, &destination);
            return Err(failed(error));
        }
        fs::rename(&aside, &backup).map_err(failed)?;
        // Otherwise the next automatic check would install the same release again.
        let auto = auto_enabled();
        if auto {
            crate::config::set_value(AUTO_KEY, "off").map_err(|error| fail(format!("cannot turn automatic updates off: {error}")))?;
        }
        return Ok(json!({"rolled_back": true, "from": current.to_string(), "current": version.to_string(),
            "path": destination, "auto_turned_off": auto}));
    }
    if options.background {
        // Record the attempt first, so a failure waits a day like a success does.
        record(None);
    }
    let latest = latest()?;
    record(Some(&latest));
    let mut result = json!({"current": current.to_string(), "latest": latest.to_string(),
        "available": latest > current, "updated": false, "auto": if auto_enabled() { "on" } else { "off" }});
    let apply = options.apply || (options.background && auto_enabled());
    if apply {
        let destination = destination()?;
        if latest > current {
            swap(stage(&latest, &destination)?, &destination)?;
            result["updated"] = json!(true);
            result["previous"] = json!(previous(&destination));
        }
        result["path"] = json!(destination);
        if !options.background {
            result["aligned"] = json!(align(&destination));
        }
    }
    if !options.background {
        let expected = if apply && latest > current { &latest } else { &current };
        result["access_points"] = crate::access_points::collect().iter().map(|point| {
            let mut value = point.value();
            value["current"] = json!(point.version.as_deref() == Some(&expected.to_string()));
            value
        }).collect();
    }
    Ok(result)
}

fn describe(result: &Value) {
    let text = |key: &str| result[key].as_str().unwrap_or_default();
    if result.get("rolled_back").is_some() {
        println!("Restored Everett {} (was {}).", text("current"), text("from"));
        if result["auto_turned_off"] == true {
            println!("Automatic updates are now off, so the newer version does not come straight back.");
        }
        return;
    }
    if result.get("latest").is_none() {
        println!("Automatic updates are {}.", text("auto"));
        return;
    }
    if result["updated"] == true {
        println!("Updated Everett {} to {}.", text("current"), text("latest"));
        println!("Undo with `everett setup update --rollback`.");
    } else if result["available"] == true {
        println!("Everett {} is available (this is {}). Run `everett setup update --apply`.", text("latest"), text("current"));
    } else {
        println!("Everett {} is the latest release.", text("current"));
    }
    let rows = |key: &str| result[key].as_array().cloned().unwrap_or_default();
    let aligned = rows("aligned");
    if !aligned.is_empty() {
        println!("Now using this install: {}.", aligned.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "));
    }
    let behind: Vec<Value> = rows("access_points").into_iter().filter(|point| point["current"] != true).collect();
    for point in &behind {
        println!("  {} runs {} ({})", point["name"].as_str().unwrap_or_default(),
            point["version"].as_str().unwrap_or("an unknown version"), point["path"].as_str().unwrap_or_default());
    }
    if result["updated"] == true || !behind.is_empty() {
        println!("Restart open agent sessions so their Everett tools use the new version.");
    }
}

pub fn run(options: &Options) -> i32 {
    match update(options) {
        Ok(_) if options.background => 0,
        Ok(result) => {
            if options.json { println!("{result}") } else { describe(&result) }
            0
        }
        Err(error) => {
            if !options.background {
                eprintln!("everett setup update: {}", error.message);
            }
            error.code
        }
    }
}

/// Notices when the file a long-running process was started from is replaced.
/// Windows cannot continue as another program, so nothing is watched there.
pub struct Replaced {
    program: PathBuf,
    identity: Option<(u64, u64)>,
}

impl Replaced {
    pub fn watch() -> Option<Self> {
        let program = PathBuf::from(std::env::args_os().next()?);
        let program = if program.is_absolute() { program } else { crate::install::launcher_path()?.0 };
        let identity = Self::identity(&program);
        identity.is_some().then_some(Self { program, identity })
    }

    #[cfg(unix)]
    fn identity(program: &Path) -> Option<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(program).ok().map(|metadata| (metadata.dev(), metadata.ino()))
    }

    #[cfg(windows)]
    fn identity(_: &Path) -> Option<(u64, u64)> {
        None
    }

    pub fn happened(&self) -> bool {
        let now = Self::identity(&self.program);
        now.is_some() && now != self.identity
    }

    /// Continue as the new binary with the same arguments, PID and supervisor.
    #[cfg(unix)]
    pub fn restart(&self) -> EverettError {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new(&self.program).args(std::env::args_os().skip(1)).exec();
        fail(format!("cannot start the updated {}: {error}", self.program.display()))
    }

    #[cfg(windows)]
    pub fn restart(&self) -> EverettError {
        fail("restart Everett to use the updated version")
    }
}
