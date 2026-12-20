use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use wait_timeout::ChildExt;

use crate::error::{EverettError, Result};
use crate::{inbox, registry, send, session};
use crate::storage::{private_dir, save, lock};

pub const BODY_CAP: usize = 64 * 1024;
const RESPONSE_CAP: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Serialize, Deserialize)]
pub struct Peer {
    pub address: String,
    pub port: u16,
    pub device_id: String,
    pub host_fingerprint: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sender {
    session: String,
    harness: String,
    card: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Hello,
    Ls {
        hours: f64,
        all: bool,
        harness: String,
    },
    Card {
        session: String,
        harness: String,
    },
    Send {
        session: String,
        harness: String,
        text: String,
        from: Sender,
        idempotency_key: String,
        hops: i64,
    },
    Status {
        message_id: String,
    },
    Revoke,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    client_id: String,
    public_key: String,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    sender: String,
    #[serde(default)]
    sender_harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::adapters::hermes::deserialize_stored_installation")]
    sender_installation: Option<crate::adapters::hermes::Installation>,
    harness: String,
    session: String,
}

fn bad(message: impl Into<String>) -> EverettError {
    EverettError::new(2, message)
}

fn io_error(error: std::io::Error) -> EverettError {
    bad(format!("peer storage: {error}"))
}

fn root() -> PathBuf {
    session::home().join(".everett/peer")
}

/// One ownership lock covers the SSH and Cloudflare alias registries. Holding it
/// across the final conflict check and commit prevents either transport from
/// silently shadowing the other.
fn alias_lock_at(shared: &Path) -> Result<File> {
    private_dir(shared)?;
    lock(&shared.join("peer-alias.lock"))
}

pub(crate) fn alias_lock() -> Result<File> {
    alias_lock_at(&session::home().join(".everett"))
}

/// Atomically check the other transport and commit this transport's alias.
/// Both SSH and Cloudflare use this path so neither can win a check-then-write race.
pub(crate) fn claim_alias<T>(
    name: &str,
    transport: &str,
    other_configured: impl FnOnce() -> Result<bool>,
    commit: impl FnOnce() -> Result<T>,
) -> Result<T> {
    claim_alias_at(
        &session::home().join(".everett"),
        name,
        transport,
        other_configured,
        commit,
    )
}

fn claim_alias_at<T>(
    shared: &Path,
    name: &str,
    transport: &str,
    other_configured: impl FnOnce() -> Result<bool>,
    commit: impl FnOnce() -> Result<T>,
) -> Result<T> {
    valid(name)?;
    let _guard = alias_lock_at(shared)?;
    if other_configured()? {
        return Err(bad(format!(
            "alias already selects {transport}; use a different alias"
        )));
    }
    commit()
}

pub(crate) fn assert_alias_unambiguous(name: &str) -> Result<()> {
    valid(name)?;
    if config_path(name)?.exists() && crate::relay::configured(name) {
        return Err(bad(
            "alias is configured for both SSH and Cloudflare; remove one binding explicitly before use",
        ));
    }
    Ok(())
}

fn valid(value: &str) -> Result<()> {
    if !inbox::valid_id(value) {
        return Err(bad(format!("invalid peer identifier: {value:?}")));
    }
    Ok(())
}

fn config_path(name: &str) -> Result<PathBuf> {
    valid(name)?;
    Ok(root().join(format!("{name}.json")))
}

fn known_hosts(name: &str) -> Result<PathBuf> {
    valid(name)?;
    Ok(root().join(format!("{name}.known_hosts")))
}

pub fn peers() -> Result<BTreeMap<String, Peer>> {
    if !root().exists() {
        return Ok(BTreeMap::new());
    }
    let mut peers = BTreeMap::new();
    for file in crate::paths::glob(&root(), "*.json") {
        let name = file
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let peer = serde_json::from_slice(&fs::read(&file).map_err(io_error)?)
            .map_err(|e| bad(format!("invalid peer config {}: {e}", file.display())))?;
        peers.insert(name, peer);
    }
    Ok(peers)
}

fn load(name: &str) -> Result<Peer> {
    let path = config_path(name)?;
    let raw =
        fs::read(path).map_err(|_| bad(format!("unknown peer {name:?}; use everett connect peer add")))?;
    serde_json::from_slice(&raw).map_err(|e| bad(format!("invalid peer config: {e}")))
}

pub fn listing() -> Result<Value> {
    let mut list: serde_json::Map<String, Value> = peers()?
        .into_iter()
        .map(|(name, peer)| serde_json::to_value(peer).map(|value| (name, value)))
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| bad(e.to_string()))?;
    let relay = crate::relay::list()?;
    let relay = relay
        .as_object()
        .ok_or_else(|| bad("invalid relay peer list"))?
        .clone();
    for name in relay.keys() {
        if list.contains_key(name) {
            return Err(bad("alias is configured for both SSH and Cloudflare; remove one binding explicitly before use"));
        }
    }
    list.extend(relay);
    Ok(Value::Object(list))
}

fn run(mut command: Command, input: Vec<u8>, cap: usize) -> Result<Vec<u8>> {
    command
        .env_clear()
        .envs(crate::execution::inherited_os_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|e| EverettError::new(7, format!("peer unreachable: {e}")))?;
    #[cfg(unix)]
    let pid = child.id() as i32;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take((cap + 1) as u64)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.take(8192).read_to_end(&mut bytes).map(|_| bytes)
    });
    let status = child.wait_timeout(TIMEOUT).map_err(io_error)?;
    // Kill descendants too: a wrapper must not keep our pipe readers alive after SSH exits.
    #[cfg(unix)]
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    if status.is_none() {
        #[cfg(windows)]
        let _ = child.kill();
        let _ = child.wait();
    }
    let written = writer.join().map_err(|_| bad("peer stdin writer failed"))?;
    let bytes = output
        .join()
        .map_err(|_| bad("peer stdout reader failed"))?
        .map_err(io_error)?;
    let errors = errors
        .join()
        .map_err(|_| bad("peer stderr reader failed"))?
        .map_err(io_error)?;
    match status {
        None => Err(EverettError::new(
            7,
            "peer unreachable: SSH request timed out after 20 seconds; no local queue",
        )),
        Some(status) if !status.success() => Err(EverettError::new(
            7,
            format!(
                "peer unreachable or SSH host-key mismatch: {}; no local queue",
                String::from_utf8_lossy(&errors).trim()
            ),
        )),
        Some(_) if bytes.len() > cap => Err(bad("peer response exceeds size limit")),
        Some(_) => {
            written.map_err(io_error)?;
            Ok(bytes)
        }
    }
}

fn key_fingerprint(path: &Path) -> Result<String> {
    let mut cmd = Command::new("ssh-keygen");
    cmd.args(["-l", "-E", "sha256", "-f"]).arg(path);
    let output = run(cmd, Vec::new(), 8192)?;
    let text = String::from_utf8_lossy(&output);
    let lines: Vec<_> = text.lines().collect();
    if lines.len() != 1 {
        return Err(bad("expected exactly one pinned Ed25519 host key"));
    }
    lines[0]
        .split_whitespace()
        .nth(1)
        .map(str::to_string)
        .ok_or_else(|| bad("invalid SSH fingerprint"))
}

pub fn identity() -> Result<Value> {
    private_dir(&root())?;
    let _guard = lock(&root().join("identity.lock"))?;
    let id_path = root().join("device_id");
    let device_id = if id_path.exists() {
        fs::read_to_string(&id_path).map_err(io_error)?
    } else {
        let id = uuid::Uuid::new_v4().to_string();
        save(&id_path, id.as_bytes())?;
        id
    };
    valid(&device_id)?;
    let key = root().join("id_ed25519");
    if !key.exists() {
        let mut cmd = Command::new("ssh-keygen");
        cmd.args(["-q", "-t", "ed25519", "-N", "", "-C"])
            .arg(format!("everett-peer:{device_id}"))
            .arg("-f")
            .arg(&key);
        run(cmd, Vec::new(), 8192)?;
    }
    #[cfg(unix)]
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).map_err(io_error)?;
    #[cfg(windows)]
    crate::storage::protect_file(&key).map_err(io_error)?;
    let public_key = fs::read_to_string(key.with_extension("pub")).map_err(io_error)?;
    Ok(
        json!({"device_id": device_id, "public_key": public_key.trim(), "fingerprint": key_fingerprint(&key)?}),
    )
}

fn address_valid(address: &str) -> Result<()> {
    if address.is_empty()
        || address.starts_with('-')
        || address.split('@').count() > 2
        || !address
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._-:[]".contains(&b))
    {
        return Err(bad(
            "--ssh must be a literal [user@]host, not a shell expression or SSH alias",
        ));
    }
    Ok(())
}

pub fn discover_address(name: &str, ssh: Option<&str>, port: Option<u16>) -> Result<(String, u16)> {
    valid(name)?;
    let address = ssh.ok_or_else(|| bad("SSH pairing requires --ssh user@host"))?;
    address_valid(address)?;
    let port = port.unwrap_or(22);
    if port == 0 {
        return Err(bad("SSH port must be between 1 and 65535"));
    }
    Ok((address.into(), port))
}

fn ssh(peer: &Peer, pin: &Path, restricted: bool, first: bool) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-F",
        "/dev/null",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "ConnectionAttempts=1",
        "-o",
        "GlobalKnownHostsFile=/dev/null",
        "-o",
        "HostKeyAlgorithms=ssh-ed25519",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ForwardX11=no",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
    ]);
    cmd.arg("-o")
        .arg(format!("UserKnownHostsFile={}", pin.display()));
    cmd.arg("-o").arg(if first {
        "StrictHostKeyChecking=accept-new"
    } else {
        "StrictHostKeyChecking=yes"
    });
    if restricted {
        cmd.args(["-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none", "-i"])
            .arg(root().join("id_ed25519"));
    }
    cmd.arg("-p")
        .arg(peer.port.to_string())
        .arg("--")
        .arg(&peer.address);
    cmd
}

fn frame(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).map_err(|e| bad(e.to_string()))?;
    bytes.push(b'\n');
    if bytes.len() > BODY_CAP {
        return Err(bad("peer request exceeds 64 KiB"));
    }
    Ok(bytes)
}

fn response(bytes: &[u8]) -> Result<Value> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| bad(format!("invalid peer response: {e}")))?;
    if let Some(error) = value.get("error") {
        return Err(EverettError::new(
            error["code"].as_i64().unwrap_or(2) as i32,
            error["message"].as_str().unwrap_or("peer request failed"),
        ));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| bad("peer response missing result"))
}

fn rpc(name: &str, request: &Request) -> Result<Value> {
    let input = frame(request)?;
    let peer = load(name)?;
    let pin = known_hosts(name)?;
    if key_fingerprint(&pin)? != peer.host_fingerprint {
        return Err(bad("pinned SSH host-key mismatch; remove and explicitly re-pair after verifying the new key"));
    }
    response(&run(ssh(&peer, &pin, true, false), input, RESPONSE_CAP)?)
}

pub fn add(
    name: &str,
    address: &str,
    port: u16,
    binary: &str,
    fingerprint: &str,
    device_fingerprint: &str,
) -> Result<Value> {
    valid(name)?;
    address_valid(address)?;
    if port == 0 || !Path::new(binary).is_absolute() || binary.chars().any(char::is_control) {
        return Err(bad(
            "use a nonzero port and --binary with the remote binary's absolute path",
        ));
    }
    if !fingerprint.starts_with("SHA256:") || fingerprint.split_whitespace().count() != 1 {
        return Err(bad(
            "--host-key requires the SHA256 fingerprint verified on the remote machine",
        ));
    }
    // Claim the alias before generating identity, probing/pinning hosts or
    // installing a remote key. The same lock remains held through commit.
    claim_alias(name, "Cloudflare", || Ok(crate::relay::configured(name)), || {
    let ident = identity()?;
    let _guard = lock(&root().join("pairing.lock"))?;
    let pin = known_hosts(name)?;
    let temporary = tempfile::NamedTempFile::new_in(root()).map_err(io_error)?;
    let mut peer = Peer {
        address: address.into(),
        port,
        device_id: String::new(),
        host_fingerprint: fingerprint.into(),
    };
    let mut expected_device = None;
    if config_path(name)?.exists() {
        let existing = load(name)?;
        if existing.address != address
            || existing.port != port
            || existing.host_fingerprint != fingerprint
        {
            return Err(bad(
                "peer already pinned; remove and explicitly re-pair to change its address or key",
            ));
        }
        expected_device = Some(existing.device_id);
    }
    // A pin without a saved peer config is left over from an earlier failed
    // pairing and protects nothing: rpc() refuses unknown peers. Start fresh
    // from the out-of-band --host-key instead of failing strict checking.
    let fresh = expected_device.is_none();
    let reuse_pin = !fresh && pin.exists();
    if reuse_pin {
        if key_fingerprint(&pin)? != fingerprint {
            return Err(bad("pinned SSH host-key mismatch"));
        }
        fs::copy(&pin, temporary.path()).map_err(io_error)?;
    }
    let mut probe = ssh(&peer, temporary.path(), false, !reuse_pin);
    probe.arg("true");
    run(probe, Vec::new(), 8192)?;
    if key_fingerprint(temporary.path())? != fingerprint {
        return Err(bad(
            "SSH host-key fingerprint mismatch; pairing refused before key installation",
        ));
    }
    save(&pin, &fs::read(temporary.path()).map_err(io_error)?)?;
    let result = (|| -> Result<Value> {
    let mut inspect = ssh(&peer, &pin, false, false);
    inspect.arg(format!(
        "{} peer identity",
        crate::proc::shlex_join(&[binary.into()])
    ));
    let remote_identity: Value =
        serde_json::from_slice(&run(inspect, Vec::new(), 8192)?).map_err(|e| bad(e.to_string()))?;
    if remote_identity["fingerprint"] != device_fingerprint {
        return Err(bad(
            "Everett device-key fingerprint mismatch; pairing refused before key installation",
        ));
    }
    let request = Install {
        client_id: ident["device_id"].as_str().unwrap().into(),
        public_key: ident["public_key"].as_str().unwrap().into(),
    };
    let mut setup = ssh(&peer, &pin, false, false);
    setup.arg(format!(
        "{} peer install",
        crate::proc::shlex_join(&[binary.into()])
    ));
    let installed = response(&run(setup, frame(&request)?, RESPONSE_CAP)?)?;
    peer.device_id = installed["device_id"]
        .as_str()
        .ok_or_else(|| bad("peer did not return a device id"))?
        .into();
    valid(&peer.device_id)?;
    if remote_identity["device_id"] != peer.device_id {
        return Err(bad("remote Everett device identity changed during pairing"));
    }
    if expected_device
        .as_ref()
        .is_some_and(|id| id != &peer.device_id)
    {
        return Err(bad(
            "remote Everett device identity changed; verify and explicitly re-pair",
        ));
    }
    let hello = response(&run(
        ssh(&peer, &pin, true, false),
        frame(&Request::Hello)?,
        RESPONSE_CAP,
    )?)?;
    if hello["device_id"] != peer.device_id {
        return Err(bad("peer device identity changed during pairing"));
    }
    save(
        &config_path(name)?,
        &serde_json::to_vec(&peer).map_err(|e| bad(e.to_string()))?,
    )?;
    Ok(json!({"peer": name, "device_id": peer.device_id, "host_fingerprint": fingerprint, "replies": "status polling"}))
    })();
    // A fresh pairing that fails after pinning must not leave the pin behind.
    if result.is_err() && fresh {
        let _ = fs::remove_file(&pin);
    }
    result
    })
}

pub fn local_device_id() -> Result<Option<String>> {
    match fs::read_to_string(root().join("device_id")) {
        Ok(id) => {
            valid(&id)?;
            Ok(Some(id))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(e)),
    }
}

fn tag(client: &str) -> String {
    format!("# everett-peer:{client}")
}

fn authorized(client: &str) -> Result<()> {
    valid(client)?;
    let raw = fs::read_to_string(session::home().join(".ssh/authorized_keys")).map_err(io_error)?;
    if !raw.lines().any(|line| line.ends_with(&tag(client))) {
        return Err(bad("peer client is not authorized or has been revoked"));
    }
    Ok(())
}

fn edit_authorized(client: &str, replacement: Option<&str>) -> Result<bool> {
    rewrite_authorized(client, None, replacement)
}

/// Drops lines tagged for `client` (only those carrying `key`, when given), then appends `replacement`.
fn rewrite_authorized(client: &str, key: Option<&str>, replacement: Option<&str>) -> Result<bool> {
    valid(client)?;
    let dir = session::home().join(".ssh");
    private_dir(&dir)?;
    let _guard = lock(&dir.join("everett-peer.lock"))?;
    let file = dir.join("authorized_keys");
    let raw = match fs::read(&file) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(io_error(e)),
    };
    let text = std::str::from_utf8(&raw)
        .map_err(|_| bad("authorized_keys is not UTF-8; refusing to rewrite"))?;
    let mut next: String = text
        .split_inclusive('\n')
        .filter(|line| {
            let line = line.trim_end_matches(['\r', '\n']);
            !(line.ends_with(&tag(client))
                && key.is_none_or(|key| line.split_whitespace().any(|field| field == key)))
        })
        .collect();
    if let Some(line) = replacement {
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(line);
        next.push('\n');
    }
    if next.as_bytes() == raw {
        return Ok(false);
    }
    if !raw.is_empty() {
        let backup = dir.join(format!(
            "authorized_keys.everett-{}.bak",
            uuid::Uuid::new_v4()
        ));
        save(&backup, &raw)?;
    }
    save(&file, next.as_bytes())?;
    Ok(true)
}

pub fn revoke(client: &str) -> Result<Value> {
    edit_authorized(client, None)?;
    Ok(json!({"revoked": client}))
}

fn install(request: Install) -> Result<Value> {
    valid(&request.client_id)?;
    let pieces: Vec<_> = request.public_key.split_whitespace().collect();
    if pieces.len() < 2
        || pieces[0] != "ssh-ed25519"
        || !pieces[1]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    {
        return Err(bad("expected an Ed25519 public key"));
    }
    let ident = identity()?;
    let mut check = tempfile::NamedTempFile::new_in(root()).map_err(io_error)?;
    writeln!(check, "{} {}", pieces[0], pieces[1]).map_err(io_error)?;
    key_fingerprint(check.path())?;
    let binary = crate::install::launcher::current()
        .map(|(path, _)| path)
        .ok_or_else(|| bad("could not resolve the Everett executable"))?;
    let command = crate::proc::shlex_join(&[
        binary.to_string_lossy().into(),
        "peer".into(),
        "serve".into(),
        "--client".into(),
        request.client_id.clone(),
    ]);
    let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
    let line = format!(
        "command=\"{escaped}\",no-pty,no-port-forwarding,no-agent-forwarding,no-X11-forwarding {} {} {}",
        pieces[0],
        pieces[1],
        tag(&request.client_id)
    );
    edit_authorized(&request.client_id, Some(&line))?;
    Ok(json!({"device_id": ident["device_id"], "client_id": request.client_id, "binary": binary}))
}

fn read_frame(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::io::BufReader::new(reader.take((BODY_CAP + 1) as u64))
        .read_until(b'\n', &mut bytes)
        .map_err(io_error)?;
    if bytes.len() > BODY_CAP {
        return Err(bad("peer request exceeds 64 KiB"));
    }
    if bytes.last() != Some(&b'\n') {
        return Err(bad(
            "peer request must be one newline-terminated JSON frame",
        ));
    }
    Ok(bytes)
}

pub fn serve(client: Option<&str>, setup: bool) -> i32 {
    let (finished, timeout) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if timeout.recv_timeout(TIMEOUT) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("everett: peer request timed out after 20 seconds");
            std::process::exit(7);
        }
    });
    let result = (|| {
        if !setup {
            authorized(client.ok_or_else(|| {
                bad("peer serve requires the forced command's --client identity")
            })?)?;
        }
        let bytes = read_frame(std::io::stdin().lock())?;
        if setup {
            let req = serde_json::from_slice(&bytes)
                .map_err(|e| bad(format!("invalid pairing request: {e}")))?;
            install(req)
        } else {
            let req = serde_json::from_slice(&bytes)
                .map_err(|e| bad(format!("invalid peer request: {e}")))?;
            dispatch(client.unwrap(), req)
        }
    })();
    let value = match result {
        Ok(result) => json!({"result": result}),
        Err(e) => json!({"error": {"code": e.code, "message": e.message}}),
    };
    let bytes = serde_json::to_vec(&value).unwrap();
    if bytes.len() > RESPONSE_CAP {
        println!(
            "{}",
            json!({"error":{"code":2,"message":"peer response exceeds 1 MiB; narrow the listing"}})
        );
    } else {
        println!("{}", String::from_utf8_lossy(&bytes));
    }
    let _ = finished.send(());
    0
}

fn dispatch(client: &str, request: Request) -> Result<Value> {
    match request {
        Request::Hello => Ok(json!({"device_id": identity()?["device_id"]})),
        Request::Revoke => revoke(client),
        Request::Ls {
            hours,
            all,
            harness,
        } => {
            if !hours.is_finite() || hours <= 0.0 {
                return Err(bad("hours must be positive and finite"));
            }
            Ok(json!(registry::scan(
                hours,
                all,
                Some(registry::CAP),
                &harness
            )))
        }
        Request::Card { session, harness } => {
            let target = remote_session(&session, &harness)?;
            Ok(
                json!({"card": target.card, "source": target.card_source, "updated": target.last_active}),
            )
        }
        req @ Request::Send { .. } => receive(client, req),
        Request::Status { message_id } => remote_status(client, &message_id),
    }
}

fn remote_session(id: &str, harness: &str) -> Result<session::Session> {
    valid(id)?;
    registry::scan(24.0 * 365.0, true, None, harness)
        .into_iter()
        .find(|s| s.id == id && s.harness == harness)
        .ok_or_else(|| bad("remote session not found"))
}

fn delivery_lock() -> Result<File> {
    private_dir(&root())?;
    lock(&root().join("delivery.lock"))
}

fn receive(client: &str, request: Request) -> Result<Value> {
    let digest = format!("{:x}", Sha256::digest(frame(&request)?));
    let Request::Send {
        session,
        harness,
        text,
        from,
        idempotency_key,
        hops,
    } = request
    else {
        unreachable!()
    };
    valid(&session)?;
    valid(&from.session)?;
    valid(&idempotency_key)?;
    if !(1..=inbox::WIRE_MAX_HOPS).contains(&hops) {
        return Err(EverettError::new(
            7,
            "cross-device hop count out of range",
        ));
    }
    let _guard = delivery_lock()?;
    for file in crate::paths::glob(&inbox::inbox_dir(), "*.jsonl") {
        for item in inbox::read(&file.file_stem().unwrap_or_default().to_string_lossy()) {
            if item.get("peer_client") == Some(&json!(client))
                && item.get("peer_key") == Some(&json!(idempotency_key))
            {
                if item.get("peer_digest") != Some(&json!(digest)) {
                    return Err(bad("idempotency key already used for a different request"));
                }
                return remote_status(client, item["id"].as_str().unwrap());
            }
        }
    }
    let target = remote_session(&session, &harness)?;
    let mut extra = Map::new();
    extra.insert("peer_client".into(), json!(client));
    extra.insert("peer_key".into(), json!(idempotency_key));
    extra.insert("peer_digest".into(), json!(digest));
    extra.insert("peer_sender".into(), json!(from.session));
    let recipient = crate::send::local_inbox_target(&target)?;
    let message = inbox::post_to(
        recipient,
        &text,
        &format!("{client}/{}/{}", from.harness, from.session),
        "message",
        "",
        hops,
        &from.harness,
        &from.card,
        Some(extra),
    )?;
    Ok(json!({"message_id": message["id"], "state": "queued"}))
}

fn remote_status(client: &str, message_id: &str) -> Result<Value> {
    valid(message_id)?;
    let original = inbox::find(message_id)
        .filter(|m| m.get("peer_client") == Some(&json!(client)))
        .ok_or_else(|| bad("no message for this peer client"))?;
    let reply = inbox::read(&format!("peer-{client}"))
        .into_iter()
        .find(|m| m.get("reply_to") == Some(&json!(message_id)));
    let Some(to) = original.get("to").and_then(Value::as_str) else {
        return Err(bad("malformed inbox record: missing recipient"));
    };
    let done = inbox::done_ids(to).contains(message_id);
    Ok(
        json!({"message_id": message_id, "state": if reply.is_some() { "replied" } else if done { "delivered" } else { "queued" }, "reply": reply}),
    )
}

pub(crate) fn retain_reply(
    original: &Map<String, Value>,
    text: &str,
    who: &Map<String, Value>,
    sender: inbox::Recipient<'_>,
    hops: i64,
) -> Result<Map<String, Value>> {
    if inbox::external(original)
        || inbox::relay_context_for(sender)?
            .as_ref()
            .is_some_and(inbox::external)
    {
        return Err(bad("external/untrusted replies require relay or local inbox; SSH cannot preserve this provenance"));
    }
    let client = original.get("peer_client")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("missing peer client"))?;
    valid(client)?;
    let _guard = delivery_lock()?;
    let destination = format!("peer-{client}");
    let mid = original["id"].as_str().unwrap();
    let message = if let Some(existing) = inbox::read(&destination)
        .into_iter()
        .find(|m| m.get("reply_to") == Some(&json!(mid)))
    {
        if existing.get("text") != Some(&json!(text.trim())) {
            return Err(bad(
                "a different reply is already retained for this message",
            ));
        }
        existing
    } else {
        inbox::post(
            &destination,
            text,
            who["sender"].as_str().unwrap_or(inbox::HUMAN),
            "reply",
            mid,
            hops,
            who["from_harness"].as_str().unwrap_or(""),
            who["from_card"].as_str().unwrap_or(""),
            None,
        )?
    };
    Ok(serde_json::from_value(json!({"mode":"peer-reply", "message_id":message["id"], "reply_to":mid, "to":original.get("from"), "pickup":"status polling"})).unwrap())
}

pub fn ls(name: &str, hours: f64, all: bool, harness: &str) -> Result<Value> {
    assert_alias_unambiguous(name)?;
    if crate::relay::configured(name) {
        return Err(bad(
            "Cloudflare peers use explicit session IDs; remote ls/card are SSH-only",
        ));
    }
    let mut rows = rpc(
        name,
        &Request::Ls {
            hours,
            all,
            harness: harness.into(),
        },
    )?;
    let rows_array = rows
        .as_array_mut()
        .ok_or_else(|| bad("peer listing is not an array"))?;
    for row in rows_array {
        let row = row
            .as_object_mut()
            .ok_or_else(|| bad("peer listing contains a non-session value"))?;
        let harness = row
            .get("harness")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("peer session missing harness"))?;
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("peer session missing id"))?;
        let prefixed = format!("{name}/{harness}/{id}");
        row.insert("device".into(), json!(name));
        row.insert("id".into(), json!(prefixed));
    }
    Ok(rows)
}

pub fn target(value: &str) -> Result<(&str, &str, &str)> {
    let parts: Vec<_> = value.split('/').collect();
    if parts.len() != 3 {
        return Err(bad("remote target must be PEER/HARNESS/SESSION"));
    }
    if parts[0].trim().is_empty()
        || parts[0].chars().count() > 160
        || parts[0].chars().any(char::is_control)
    {
        return Err(bad("invalid device name"));
    }
    for part in &parts[1..] {
        valid(part)?;
    }
    Ok((parts[0], parts[1], parts[2]))
}

pub fn card(value: &str) -> Result<Value> {
    let (name, harness, session) = target(value)?;
    assert_alias_unambiguous(name)?;
    if crate::relay::configured(name) {
        return Err(bad(
            "Cloudflare peers use explicit session IDs; remote ls/card are SSH-only",
        ));
    }
    rpc(
        name,
        &Request::Card {
            session: session.into(),
            harness: harness.into(),
        },
    )
}

fn receipt_path(name: &str, message_id: &str) -> Result<PathBuf> {
    valid(name)?;
    valid(message_id)?;
    let dir = root().join("outgoing");
    private_dir(&dir)?;
    Ok(dir.join(format!("{name}-{message_id}.json")))
}

pub(crate) fn uses_cloudflare(name: &str) -> Result<bool> {
    if !peers()?.contains_key(name) && crate::relay::same_owner_enabled() {
        return Ok(true);
    }
    assert_alias_unambiguous(name)?;
    Ok(crate::relay::configured(name))
}

pub fn send(value: &str, text: &str, key: Option<&str>, caller: Option<&str>) -> Result<Value> {
    send_as(value, text, key, caller, None)
}

pub fn send_as(
    value: &str,
    text: &str,
    key: Option<&str>,
    caller: Option<&str>,
    caller_harness: Option<&str>,
) -> Result<Value> {
    if crate::relay::inbox_address(value) {
        return crate::relay::send_address_as(value, text, key, caller, caller_harness);
    }
    let (name, harness, session) = target(value)?;
    if uses_cloudflare(name)? {
        return crate::relay::send_as(value, text, key, caller, caller_harness);
    }
    let who = send::sender_info_as(caller, caller_harness);
    let sender = inbox::Recipient::sender(&who);
    let sender_installation = sender.installation(true)?;
    let sender = sender.pinned(sender_installation.as_ref());
    sender.require_sender()?;
    let context = inbox::relay_context_for(sender)?;
    if context.as_ref().is_some_and(inbox::external) {
        return Err(bad("external/untrusted forwarding requires relay or local inbox; the independent SSH wire cannot preserve this provenance"));
    }
    let hops = send::remote_hops(sender, context.as_ref())?;
    let generated = uuid::Uuid::new_v4().to_string();
    let key = key.unwrap_or(&generated);
    // The SSH server deduplicates only by its wire key and sender fields.
    // Keep reuse of one explicit key inside the same verified installation.
    let installation_key = sender_installation.as_ref().map(|installation| {
        format!("hermes-{:x}", Sha256::digest(json!([key, installation]).to_string()))
    });
    let result = rpc(
        name,
        &Request::Send {
            session: session.into(),
            harness: harness.into(),
            text: text.into(),
            from: Sender {
                session: sender.id.into(),
                harness: who["from_harness"].as_str().unwrap_or("").into(),
                card: who["from_card"].as_str().unwrap_or("").into(),
            },
            idempotency_key: installation_key.as_deref().unwrap_or(key).into(),
            hops,
        },
    )?;
    let mid = result["message_id"]
        .as_str()
        .ok_or_else(|| bad("peer did not return a message id"))?;
    let receipt = Receipt {
        sender: sender.id.into(),
        sender_harness: who["from_harness"].as_str().unwrap_or("").into(),
        sender_installation,
        harness: harness.into(),
        session: session.into(),
    };
    save(
        &receipt_path(name, mid)?,
        &serde_json::to_vec(&receipt).unwrap(),
    )?;
    let mut result = result;
    result["peer"] = json!(name);
    result["idempotency_key"] = json!(key);
    result["pickup"] = json!("remote inbox polling or hook; check replies with everett status --peer <peer> <message-id>");
    Ok(result)
}

pub fn status(name: &str, message_id: &str) -> Result<Value> {
    if crate::relay::inbox_address(name) {
        return crate::relay::status(name, message_id);
    }
    if uses_cloudflare(name)? {
        return crate::relay::status(name, message_id);
    }
    let receipt: Receipt =
        serde_json::from_slice(&fs::read(receipt_path(name, message_id)?).map_err(io_error)?)
            .map_err(|e| bad(format!("invalid outgoing receipt: {e}")))?;
    if receipt.sender_harness == "hermes" {
        let identity = crate::host::caller_identity();
        let caller = inbox::Recipient::caller(&identity);
        let terminal = caller.id == inbox::HUMAN && caller.harness.is_empty();
        if !terminal && (caller.id != receipt.sender || caller.harness != "hermes"
            || receipt.sender_installation.is_none()
            || caller.installation(true)? != receipt.sender_installation)
        {
            return Err(bad("The peer request belongs to another Hermes installation."));
        }
    }
    let mut result = rpc(
        name,
        &Request::Status {
            message_id: message_id.into(),
        },
    )?;
    if let Some(reply) = result.get("reply").and_then(Value::as_object) {
        let id = reply
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("reply missing id"))?;
        valid(id)?;
        let hops = reply
            .get("hops")
            .and_then(Value::as_i64)
            .ok_or_else(|| bad("reply missing hops"))?;
        if !(1..=inbox::WIRE_MAX_HOPS).contains(&hops)
            || reply.get("reply_to") != Some(&json!(message_id))
        {
            return Err(bad("invalid peer reply correlation or hop count"));
        }
        let _guard = delivery_lock()?;
        let imported = inbox::read(&receipt.sender).into_iter().find(|m| {
            m.get("peer_reply_id") == Some(&json!(id)) && m.get("peer") == Some(&json!(name))
        });
        let message = if let Some(imported) = imported {
            imported
        } else {
            let mut extra = Map::new();
            extra.insert("peer_reply_id".into(), json!(id));
            extra.insert("peer".into(), json!(name));
            inbox::post_to(
                inbox::Recipient::new(&receipt.sender, &receipt.sender_harness)
                    .reply_destination(receipt.sender_installation.as_ref())?,
                reply
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| bad("reply missing text"))?,
                &format!("{name}/{}/{}", receipt.harness, receipt.session),
                "reply",
                message_id,
                hops,
                &receipt.harness,
                "",
                Some(extra),
            )?
        };
        result["local_reply_id"] = message["id"].clone();
    }
    Ok(result)
}

fn remove_ssh_locked(name: &str) -> Result<Value> {
    rpc(name, &Request::Revoke)?;
    forget_ssh_locked(name)?;
    Ok(json!({"removed": name, "remote_key_revoked": true}))
}

fn forget_pin(name: &str) -> Result<()> {
    match fs::remove_file(known_hosts(name)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(e)),
    }
}

fn forget_ssh_locked(name: &str) -> Result<()> {
    forget_pin(name)?;
    fs::remove_file(config_path(name)?).map_err(io_error)
}

pub(crate) fn forget_device_locked(device_id: &str) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    for (name, peer) in peers()? {
        if peer.device_id == device_id {
            forget_ssh_locked(&name)?;
            removed.push(name);
        }
    }
    Ok(removed)
}

/// Removing a duplicate alias is fail-closed unless a transport is named.
/// SSH removal keeps its remote key-revocation step; Cloudflare removal is local
/// trust only, with permanent backend revocation remaining an explicit action.
pub fn remove_scoped(name: &str, transport: Option<&str>) -> Result<Value> {
    valid(name)?;
    let _alias_guard = alias_lock()?;
    let ssh = config_path(name)?.exists();
    let cloudflare = crate::relay::configured(name);
    let orphan_scope = transport == Some("ssh") || (transport.is_none() && !cloudflare);
    if !ssh && orphan_scope && known_hosts(name)?.exists() {
        // Left over from a failed pairing (before add cleaned up after itself).
        forget_pin(name)?;
        return Ok(json!({"removed": name, "orphaned_pin": true}));
    }
    remove_alias_binding(
        ssh,
        cloudflare,
        transport,
        || remove_ssh_locked(name),
        || crate::relay::remove_locked(name),
    )
}

fn remove_alias_binding<T>(
    ssh: bool,
    cloudflare: bool,
    transport: Option<&str>,
    remove_ssh: impl FnOnce() -> Result<T>,
    remove_cloudflare: impl FnOnce() -> Result<T>,
) -> Result<T> {
    match transport {
        None if ssh && cloudflare => Err(bad(
            "alias is configured for both SSH and Cloudflare; remove one binding explicitly before use",
        )),
        None if cloudflare => remove_cloudflare(),
        None if ssh => remove_ssh(),
        None => Err(bad("unknown peer; use everett connect peer add")),
        Some("ssh") if ssh => remove_ssh(),
        Some("cloudflare") if cloudflare => remove_cloudflare(),
        Some("ssh") => Err(bad("alias has no SSH binding")),
        Some("cloudflare") => Err(bad("alias has no Cloudflare binding")),
        Some(_) => Err(bad("transport must be ssh or cloudflare")),
    }
}

pub fn remove(name: &str) -> Result<Value> {
    remove_scoped(name, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn ssh_receive_cannot_switch_generations_after_discovery() {
        if !crate::test_support::isolated("peer::tests::ssh_receive_cannot_switch_generations_after_discovery") {
            return;
        }
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::set_var("EVERETT_HOME", home.path());
        let database = home.path().join(".hermes/state.db");
        let replacement = home.path().join("replacement.db");
        crate::test_support::hermes_database(&database, "same", "original");
        crate::test_support::hermes_database(&replacement, "same", "replacement");

        // Session discovery invokes ps after reading the Hermes session snapshot.
        let ps = home.path().join("ps");
        let quote = |path: &Path| crate::proc::shlex_quote(&path.to_string_lossy());
        std::fs::write(&ps, format!("#!/bin/sh\nif [ -f {0} ]; then /bin/mv {0} {1}; fi\n",
            quote(&replacement), quote(&database))).unwrap();
        std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("PATH", home.path());
        let request = || Request::Send {
            session: "same".into(), harness: "hermes".into(), text: "for the selected owner".into(),
            from: Sender { session: "sender".into(), harness: "claude".into(), card: String::new() },
            idempotency_key: "key".into(), hops: 1,
        };
        let result = receive("remote", request());
        assert!(!replacement.exists(), "discovery fixture did not swap the database");
        assert_eq!(result.unwrap_err().code, 4);
        assert!(inbox::read("same").is_empty());
        receive("remote", request()).unwrap();
        assert_eq!(inbox::read("same").len(), 1);
    }

    #[test]
    fn shared_alias_lock_serializes_transport_claims() {
        let dir = tempfile::tempdir().unwrap();
        let held = alias_lock_at(dir.path()).unwrap();
        let path = dir.path().to_path_buf();
        let (sent, received) = std::sync::mpsc::channel();
        let contender = std::thread::spawn(move || {
            let _guard = alias_lock_at(&path).unwrap();
            sent.send(()).unwrap();
        });
        assert!(received
            .recv_timeout(std::time::Duration::from_millis(25))
            .is_err());
        drop(held);
        received
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        contender.join().unwrap();
    }

    #[test]
    fn shared_alias_claim_allows_exactly_one_competing_transport() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().to_path_buf();
        let claims = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let start = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut contenders = Vec::new();
        for (transport, other) in [("ssh", "cloudflare"), ("cloudflare", "ssh")] {
            let shared = shared.clone();
            let claims = claims.clone();
            let start = start.clone();
            contenders.push(std::thread::spawn(move || {
                start.wait();
                claim_alias_at(
                    &shared,
                    "shared-name",
                    other,
                    || Ok(claims.lock().unwrap().contains(other)),
                    || {
                        claims.lock().unwrap().insert(transport.to_string());
                        Ok(transport.to_string())
                    },
                )
            }));
        }
        let results: Vec<_> = contenders.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|r| r.is_err()).count(), 1);
        assert_eq!(claims.lock().unwrap().len(), 1);
        assert!(results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .all(|e| e.message.contains("alias already selects")));
    }

    #[test]
    fn duplicate_alias_removal_is_fail_closed_but_scope_repairs_one_binding() {
        let bindings = std::sync::Arc::new(std::sync::Mutex::new(
            ["ssh", "cloudflare"]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
        ));
        let ssh = || {
            let bindings = bindings.clone();
            move || {
                bindings.lock().unwrap().remove("ssh");
                Ok("ssh")
            }
        };
        let cloudflare = || {
            let bindings = bindings.clone();
            move || {
                bindings.lock().unwrap().remove("cloudflare");
                Ok("cloudflare")
            }
        };
        assert!(remove_alias_binding(true, true, None, ssh(), cloudflare()).is_err());
        assert_eq!(bindings.lock().unwrap().len(), 2);
        assert_eq!(
            remove_alias_binding(true, true, Some("ssh"), ssh(), cloudflare()).unwrap(),
            "ssh"
        );
        assert_eq!(
            bindings.lock().unwrap().iter().copied().collect::<Vec<_>>(),
            ["cloudflare"]
        );
    }
}
