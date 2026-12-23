pub mod crypto;
mod diagnostics;
mod notifications;
pub(crate) mod queue;
pub(crate) mod receiver;
pub mod thread;
#[cfg(not(test))]
mod transport;

#[cfg(test)]
use self::tests::TestClient as RelayClient;
#[cfg(not(test))]
use self::transport::Client as RelayClient;
use fs2::FileExt;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::adapters::hermes::Installation;
use crate::cloudflare_auth::RelayRequestError;
use crate::error::{EverettError, Result};
use crate::storage::FileVersion;
use crate::{inbox, peer, send, session};
use crypto::{Device, Envelope, Keys, Parent};
use thread::{StoredThreadMessage, ThreadMember, ThreadRef};

const DEADLINE: Duration = Duration::from_secs(20);
/// The longest lifetime the relay accepts, so a sleeping laptop still gets its messages.
const TTL: i64 = 86_400_000;
const CROSS_OWNER_MAX_HOPS: i64 = 3;
const OUTGOING_ACTIVITY_MS: i64 = 60_000;

pub fn diagnostics() -> Value {
    diagnostics::snapshot()
}

pub(super) fn bad(error: impl std::fmt::Display) -> EverettError {
    EverettError::new(2, format!("relay: {error}"))
}

pub(super) fn valid(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 160
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    {
        return Err(bad("invalid identifier"));
    }
    Ok(())
}

fn inbox_address_part(part: &str) -> bool {
    let edge = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    let inner = |c: u8| edge(c) || matches!(c, b'.' | b'_' | b'-');
    let bytes = part.as_bytes();
    !part.is_empty()
        && part.len() <= 64
        && edge(bytes[0])
        && edge(bytes[bytes.len() - 1])
        && bytes.iter().all(|&c| inner(c))
}

pub fn inbox_address(value: &str) -> bool {
    if value.contains("..") {
        return false;
    }
    let Some((local, zone)) = value.split_once('@') else {
        return false;
    };
    !zone.contains('@') && inbox_address_part(local) && inbox_address_part(zone)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Payload {
    Inbox {
        session: String,
        harness: String,
        text: String,
        from: String,
        from_harness: String,
        from_card: String,
        reply_to: String,
        hops: i64,
        #[serde(default)]
        external_untrusted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipient_generation: Option<String>,
    },
    Delivered {
        message_id: String,
    },
}

impl Payload {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Inbox {
                session,
                harness,
                text,
                from,
                from_harness,
                from_card,
                reply_to,
                hops,
                recipient_generation,
                ..
            } => {
                for id in [session, from] {
                    valid(id)?;
                }
                if !harness.is_empty() {
                    valid(harness)?;
                }
                if !from_harness.is_empty() {
                    valid(from_harness)?;
                }
                if !reply_to.is_empty() {
                    valid(reply_to)?;
                }
                if !(1..=inbox::WIRE_MAX_HOPS).contains(hops) {
                    return Err(EverettError::new(
                        7,
                        "cross-device hop count out of range",
                    ));
                }
                if let Some(token) = recipient_generation {
                    if harness != "hermes" || !reply_to.is_empty() || Installation::parse(token).is_none() {
                        return Err(bad("invalid Hermes relay recipient generation"));
                    }
                }
                if text.trim().is_empty() || text.len() > peer::BODY_CAP || from_card.len() > 640 {
                    return Err(bad("empty or oversized message"));
                }
            }
            Self::Delivered { message_id } => valid(message_id)?,
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Paired {
    device: Device,
    deployment: String,
    #[serde(default)]
    grant_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Outgoing {
    peer: String,
    envelope: Envelope,
    digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_intent: Option<String>,
    session: String,
    harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::adapters::hermes::deserialize_stored_installation")]
    sender_installation: Option<Installation>,
    posted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    posted_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replied_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_evidence: Option<RelayEvidence>,
    state: State,
    #[serde(default)]
    reply_pending: Option<Parent>,
}

impl Outgoing {
    fn bound_origin(&self) -> Option<&str> {
        self.relay_origin.as_deref().or_else(|| {
            // Older directly addressed sends already persisted their deployment.
            self.direct.as_ref().map(|pin| pin.deployment.as_str())
        })
    }

    fn require_origin(&self, origin: &str) -> Result<()> {
        match self.bound_origin() {
            Some(bound) if bound == origin => Ok(()),
            Some(_) => Err(bad("outgoing retry is bound to another relay origin")),
            None => Err(bad("outgoing retry has no verified relay origin")),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
struct RelayEvidence {
    queued_at: Option<i64>,
    claimed_at: Option<i64>,
    replied_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Queued,
    Delivered,
    Replied,
}

const REJECTED_CACHE_CAP: usize = 4096;

/// Diagnostic duplicate suppression only. Replay protection is authoritative
/// elsewhere, so rejected rows can be forgotten once the server can no longer
/// return them.
struct RejectedCache {
    entries: HashMap<String, i64>,
}

impl RejectedCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    fn prune(&mut self, now: i64) {
        self.entries.retain(|_, expiry| *expiry > now);
    }

    /// Returns whether this rejection should be logged.
    fn insert(&mut self, id: String, expiry: i64, now: i64) -> bool {
        self.prune(now);
        if self.entries.get(&id).is_some_and(|known| *known > now) {
            return false;
        }
        while self.entries.len() >= REJECTED_CACHE_CAP {
            let evicted = self
                .entries
                .keys()
                .next()
                .cloned()
                .expect("cache is nonempty");
            self.entries.remove(&evicted);
        }
        self.entries.insert(id.clone(), expiry);
        true
    }
}

struct RelayAccount {
    owner: String,
    agent: String,
}
fn native_credential() -> Result<crate::cloudflare_auth::Credential> {
    crate::cloudflare_auth::require_provider()?;
    let stored = crate::cloudflare_auth::load()?
        .ok_or_else(|| bad("run everett account login --provider cloudflare first"))?;
    stored.relay_origin()?;
    Ok(stored)
}
fn relay_account() -> Result<RelayAccount> {
    let stored = native_credential()?;
    Ok(RelayAccount {
        owner: stored.owner,
        agent: stored.agent_id,
    })
}

fn root() -> PathBuf {
    session::home().join(".everett/relay-cloudflare")
}

pub(crate) fn state_dir() -> PathBuf {
    root()
}
fn milliseconds() -> i64 {
    #[cfg(test)]
    if let Some(now) = tests::RELAY_NOW_MS.get() {
        return now;
    }
    (session::now() * 1000.0) as i64
}

fn initialize() -> Result<()> {
    for dir in [root(), root().join("peers"), root().join("outgoing")] {
        crate::storage::private_dir(&dir)?;
    }
    Ok(())
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path).map_err(bad)?).map_err(bad)
}

fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    crate::storage::save_durable(path, &serde_json::to_vec_pretty(value).map_err(bad)?)
}

fn peer_path(name: &str) -> Result<PathBuf> {
    valid(name)?;
    Ok(root().join("peers").join(format!("{name}.json")))
}

pub fn configured(name: &str) -> bool {
    peer_path(name).is_ok_and(|p| p.exists())
}

pub(crate) fn same_owner_enabled() -> bool {
    crate::cloudflare_auth::require_provider().is_ok()
        && crate::cloudflare_auth::load().ok().flatten().is_some()
}

fn deployment() -> Result<String> {
    native_credential()?.relay_origin()
}

#[derive(Clone, Serialize, Deserialize)]
struct PrivateKeys {
    signing: String,
    encryption: String,
}

fn daemon_lock() -> Result<fs::File> {
    #[cfg(unix)]
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(root().join("daemon.lock"))
        .map_err(bad)?;
    #[cfg(windows)]
    let file = crate::storage::open_private_lock(&root().join("daemon.lock")).map_err(bad)?;
    file.try_lock_exclusive()
        .map_err(|_| bad("relay already running; stop it before restarting or rotating keys"))?;
    Ok(file)
}

fn verified_keys(owner: &str) -> Result<Keys> {
    let owner = owner.to_string();
    runtime(async move {
        let identity = relay_account()?;
        if identity.owner != owner {
            return Err(bad("owner changed"));
        }
        let expected_agent = identity.agent;
        client(&owner).await?;
        let keys = keys(&owner)?;
        if expected_agent != keys.device.device_id {
            return Err(bad("agent changed"));
        }
        Ok(keys)
    })
}

fn key_path(owner: &str, agent: &str) -> PathBuf {
    root().join(format!(
        "keys-{:x}.json",
        Sha256::digest(json!([owner, agent]).to_string())
    ))
}

fn keys(owner: &str) -> Result<Keys> {
    initialize()?;
    let identity = relay_account()?;
    if identity.owner != owner {
        return Err(bad("owner changed"));
    }
    let agent = identity.agent.as_str();
    valid(agent)?;
    let _guard = crate::storage::lock(&root().join("keys.lock"))?;
    let path = key_path(owner, agent);
    let private = if path.exists() {
        read::<PrivateKeys>(&path)?
    } else {
        let mut signing = [0u8; 32];
        let mut encryption = [0u8; 32];
        OsRng.fill_bytes(&mut signing);
        OsRng.fill_bytes(&mut encryption);
        let private = PrivateKeys {
            signing: hex::encode(signing),
            encryption: hex::encode(encryption),
        };
        write(&path, &private)?;
        private
    };
    Ok(Keys::new(
        owner.into(),
        agent.into(),
        crypto::decode(&private.signing)?,
        crypto::decode(&private.encryption)?,
    ))
}

fn same_owner_device(selector: &str, owner: &str, by_name: bool) -> Result<Paired> {
    let owner = owner.to_string();
    let selector = selector.to_string();
    runtime(async move {
        let mut client = client(&owner).await?;
        let id = if let Some(id) = selector.strip_prefix("id:") {
            valid(id)?;
            id.to_string()
        } else if by_name {
            let labels = query(&mut client, "relay:deviceLabels", json!({})).await?;
            resolve_device_name(&selector, &labels)?
        } else {
            selector
        };
        let (device, deployment) = active_same_owner_device(&mut client, &owner, &id).await?;
        if device.device_id == relay_account()?.agent {
            return Err(bad("cannot relay to this device; use the local inbox"));
        }
        Ok(Paired {
            device,
            deployment,
            grant_id: None,
        })
    })
}

fn resolve_device_name(selector: &str, labels: &Value) -> Result<String> {
    if labels["complete"] != true {
        return Err(bad(
            "device name directory is incomplete; use id:DEVICE_ID or update the backend",
        ));
    }
    let labels = labels["labels"]
        .as_object()
        .ok_or_else(|| bad("invalid device labels"))?;
    let matches: Vec<_> = labels
        .iter()
        .filter(|(_, name)| name.as_str() == Some(selector))
        .collect();
    match matches.as_slice() {
        [(id, _)] if !labels.contains_key(selector) || *id == selector => Ok((*id).clone()),
        [] => {
            valid(selector)?;
            Ok(selector.to_string())
        }
        _ => Err(bad(
            "ambiguous device name; use a unique name or exact device ID",
        )),
    }
}

fn paired(name: &str, owner: &str) -> Result<Paired> {
    let path = peer_path(name).ok();
    if let Some(path) = path.filter(|path| path.exists()) {
        peer::assert_alias_unambiguous(name)?;
        let pin: Paired = read(&path)?;
        pin.device.verify()?;
        let origin = deployment()?;
        if (pin.device.owner != owner && pin.grant_id.is_none())
            || !crate::cloudflare_auth::same_relay(&pin.deployment, &origin)
        {
            return Err(bad("peer is pinned to another account or relay deployment"));
        }
        if pin.device.owner == owner && pin.grant_id.is_none() {
            let active = same_owner_device(&pin.device.device_id, owner, false)?;
            if active.deployment != origin {
                return Err(bad("relay origin changed during device lookup"));
            }
            return Ok(active);
        }
        return Ok(Paired { deployment: origin, ..pin });
    }
    same_owner_device(name, owner, true)
}

fn trusted(device: &str, sender_owner: &str, grant_id: Option<&str>) -> Result<(String, Paired)> {
    if grant_id.is_none() {
        let local = relay_account()?;
        if local.owner == sender_owner {
            let pin = same_owner_device(device, sender_owner, false).map_err(|error| {
                if denied(&error) {
                    error
                } else {
                    EverettError::new(6, error.message)
                }
            })?;
            return Ok((format!("id:{device}"), pin));
        }
    }
    for path in crate::paths::glob(&root().join("peers"), "*.json") {
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if let Ok(pin) = paired(&name, sender_owner) {
            if pin.device.device_id == device
                && pin.device.owner == sender_owner
                && pin.grant_id.as_deref() == grant_id
            {
                return Ok((name, pin));
            }
        }
    }
    Err(bad(
        "sender device has not been pinned; confirm its fingerprint and pair it",
    ))
}

pub fn list() -> Result<Value> {
    initialize()?;
    let ssh = peer::peers()?;
    let mut result = Map::new();
    for path in crate::paths::glob(&root().join("peers"), "*.json") {
        let pin: Paired = read(&path)?;
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        if ssh.contains_key(&name) {
            return Err(bad("alias is configured for both SSH and Cloudflare; remove one binding explicitly before use"));
        }
        result.insert(name, json!({"transport":"cloudflare", "device_id":pin.device.device_id, "owner":pin.device.owner, "grant_id":pin.grant_id, "fingerprint":pin.device.fingerprint(), "deployment":pin.deployment}));
    }
    Ok(Value::Object(result))
}

pub(crate) fn remove_locked(name: &str) -> Result<Value> {
    fs::remove_file(peer_path(name)?).map_err(bad)?;
    Ok(
        json!({"removed":name,"transport":"cloudflare","note":"Local trust removed; permanent backend revocation is everett connect relay revoke-agent AGENT_ID."}),
    )
}

pub fn remove(name: &str) -> Result<Value> {
    let _alias_guard = peer::alias_lock()?;
    peer::assert_alias_unambiguous(name)?;
    remove_locked(name)
}

fn runtime<T: Send + 'static>(
    future: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().map_err(bad)?.block_on(async {
            tokio::time::timeout(DEADLINE, future).await.map_err(|_| EverettError::new(5, "relay request timed out; delivery is unconfirmed. Retry with the same idempotency key."))?
        })
    }).join().map_err(|_| bad("relay worker failed"))?
}

async fn client(owner: &str) -> Result<RelayClient> {
    let stored = native_credential()?;
    if stored.owner != owner {
        return Err(bad("signed-in owner changed; restart the relay"));
    }
    #[cfg(test)]
    tests::before_native_client_binding();
    let origin = stored.relay_origin()?;
    verified_client(stored, origin).await
}

async fn verified_client(
    stored: crate::cloudflare_auth::Credential,
    origin: String,
) -> Result<RelayClient> {
    let owner = stored.owner.clone();
    let agent = stored.agent_id.clone();
    let mut client = RelayClient::native(stored, origin);
    let identity = client.call("relay:whoami", json!({})).await?;
    if identity["owner"] != owner || identity["deviceId"] != agent {
        return Err(EverettError::new(1, "Cloudflare relay denied: verified identity changed"));
    }
    Ok(client)
}

async fn mutation(client: &mut RelayClient, name: &str, value: Value) -> Result<Value> {
    client.call(name, value).await.map_err(Into::into)
}

async fn query(client: &mut RelayClient, name: &str, value: Value) -> Result<Value> {
    client.call(name, value).await.map_err(Into::into)
}

/// The presentation directory is bounded. Existence, key pinning, and
/// rotation recovery must use the owner-authorized exact-device query instead.
async fn exact_device(client: &mut RelayClient, device_id: &str) -> Result<Device> {
    exact_device_with_origin(client, device_id).await.map(|(device, _)| device)
}

async fn exact_device_with_origin(client: &mut RelayClient, device_id: &str) -> Result<(Device, String)> {
    valid(device_id)?;
    let result = client.call("relay:device", json!({"deviceId":device_id})).await?;
    Ok((serde_json::from_value(result).map_err(bad)?, client.origin().to_owned()))
}

async fn active_same_owner_device(
    client: &mut RelayClient,
    owner: &str,
    device_id: &str,
) -> Result<(Device, String)> {
    let (device, origin) = exact_device_with_origin(client, device_id).await?;
    device.verify()?;
    if device.owner != owner || device.device_id != device_id {
        return Err(bad("device owner or identifier mismatch"));
    }
    Ok((device, origin))
}

async fn commit_rotation(
    client: &mut RelayClient,
    old: &Keys,
    new: &Keys,
    bytes: &str,
) -> Result<Value> {
    let registered = exact_device(client, &old.device.device_id).await?;
    if registered == new.device {
        return Ok(json!({"fingerprint":new.device.fingerprint()}));
    }
    if registered != old.device {
        return Err(bad(
            "registered device changed; refuse to overwrite an unknown key bundle",
        ));
    }
    mutation(client,"relay:rotate",json!({"device":new.device,"oldFingerprint":old.device.fingerprint(),"signature":old.sign(bytes.as_bytes())})).await
}

/// Keep the old primary key file authoritative until an exact-device check and
/// rotation commit have completed. A failed or lost response leaves the staged
/// bundle in place so the next attempt can discover a committed rotation.
fn staged_rotation<T>(
    path: &Path,
    stage: &Path,
    generate: impl FnOnce() -> PrivateKeys,
    commit: impl FnOnce(&PrivateKeys) -> Result<T>,
) -> Result<T> {
    let private = if stage.exists() {
        read::<PrivateKeys>(stage)?
    } else {
        let private = generate();
        write(stage, &private)?;
        private
    };
    let response = commit(&private)?;
    write(path, &private)?;
    fs::remove_file(stage).map_err(bad)?;
    Ok(response)
}

pub fn admin_call(name: &str, value: Value, is_query: bool) -> Result<Value> {
    let owner = relay_account()?.owner;
    let name = name.to_string();
    runtime(async move {
        let mut client = client(&owner).await?;
        if is_query {
            query(&mut client, &name, value).await
        } else {
            mutation(&mut client, &name, value).await
        }
    })
}

/// The device ID of the stored sign-in, without contacting the backend.
pub(crate) fn signed_in_device() -> Result<String> {
    Ok(relay_account()?.agent)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolvedInbox {
    address: String,
    owner: String,
    device: Device,
    harness: String,
    session: String,
    grant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient_generation: Option<String>,
}

fn resolved_inbox(requested: &str, value: Value, own_owner: &str, own_device: &str) -> Result<ResolvedInbox> {
    let resolved: ResolvedInbox = serde_json::from_value(value).map_err(bad)?;
    resolved.device.verify()?;
    if resolved.address != requested || resolved.device.owner != resolved.owner {
        return Err(bad("resolved inbox does not match the requested address"));
    }
    valid(&resolved.harness)?;
    valid(&resolved.session)?;
    if resolved.harness == "hermes" && !resolved.recipient_generation.as_deref()
        .is_some_and(|token| Installation::parse(token).is_some())
    {
        return Err(EverettError::new(INBOX_UNAVAILABLE, "Hermes relay address has no verified generation. Register it again from the recipient device."));
    }
    if resolved.owner == own_owner {
        if resolved.grant_id.is_some() {
            return Err(bad("same-org inbox must not carry a grant"));
        }
    } else {
        match &resolved.grant_id {
            Some(grant_id) => valid(grant_id)?,
            None => return Err(bad("cross-org inbox requires a grant")),
        }
    }
    if resolved.device.device_id == own_device {
        return Err(bad("address is bound to this device; use the local inbox"));
    }
    Ok(resolved)
}

pub fn register_inbox(
    address: &str,
    harness: &str,
    session: &str,
    device: Option<&str>,
    remove: bool,
) -> Result<Value> {
    if !inbox_address(address) {
        return Err(bad("invalid inbox address"));
    }
    valid(harness)?;
    valid(session)?;
    let mut args = json!({"address":address,"harness":harness,"session":session});
    if let Some(device) = device {
        valid(device)?;
        args["deviceId"] = json!(device);
    }
    if remove {
        args["remove"] = json!(true);
    } else if harness == "hermes" {
        if let Some(device) = device {
            if device != signed_in_device()? {
                return Err(bad("Register a Hermes relay address from the recipient device."));
            }
        }
        let installation = inbox::Recipient::new(session, harness).verified_owner(true)?
            .and_then(|(_, installation)| installation)
            .ok_or_else(|| bad("Cannot verify the Hermes recipient generation."))?;
        args["recipientGeneration"] = json!(installation.route_token(session));
    }
    admin_call("relay:registerInbox", args, false)
}

pub fn grant_inbox(address: &str, sender_owner: &str, sender_device: &str) -> Result<Value> {
    if !inbox_address(address) {
        return Err(bad("invalid inbox address"));
    }
    if sender_owner.is_empty() || sender_owner.len() > 4096 {
        return Err(bad("invalid sender owner"));
    }
    valid(sender_device)?;
    admin_call(
        "relay:grantInbox",
        json!({"address":address,"senderOwner":sender_owner,"senderDeviceId":sender_device}),
        false,
    )
}

pub fn revoke_inbox_grant(grant_id: &str) -> Result<Value> {
    valid(grant_id)?;
    admin_call("relay:revokeInboxGrant", json!({"grantId":grant_id}), false)
}

pub fn resolve_inbox(address: &str) -> Result<Value> {
    if !inbox_address(address) {
        return Err(bad("invalid inbox address"));
    }
    let account = relay_account()?;
    let value = admin_call("relay:resolveInbox", json!({"address":address}), true)?;
    let resolved = resolved_inbox(address, value, &account.owner, &account.agent)?;
    serde_json::to_value(resolved).map_err(bad)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadView {
    thread_ref: ThreadRef,
    members: [ThreadMember; 2],
    created_at: i64,
    last_seq: u64,
    state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadPage {
    thread_ref: ThreadRef,
    members: [ThreadMember; 2],
    messages: Vec<StoredThreadMessage>,
    next_after_seq: u64,
    has_more: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadCreateAttempt {
    from_address: String,
    to_address: String,
    idempotency_key: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadSendAttempt {
    thread_ref: ThreadRef,
    idempotency_key: String,
}

fn thread_ref(creator_owner: &str, thread_id: &str) -> Result<ThreadRef> {
    if creator_owner.is_empty() || creator_owner.len() > 4096 {
        return Err(bad("invalid thread creator owner"));
    }
    uuid::Uuid::parse_str(thread_id).map_err(bad)?;
    Ok(ThreadRef {
        creator_owner: creator_owner.to_string(),
        thread_id: thread_id.to_string(),
    })
}

fn thread_outbox_directory(owner: &str, agent: &str, thread_ref: &ThreadRef) -> Result<PathBuf> {
    let deployment = deployment()?;
    let directory = root().join("thread-outbox").join(format!(
        "{:x}",
        Sha256::digest(
            json!([owner, agent, deployment, thread_ref])
                .to_string()
                .as_bytes()
        )
    ));
    crate::storage::private_dir(&directory)?;
    Ok(directory)
}

fn thread_outbox_path(
    owner: &str,
    agent: &str,
    thread_ref: &ThreadRef,
    key: &str,
) -> Result<PathBuf> {
    let directory = thread_outbox_directory(owner, agent, thread_ref)?;
    Ok(directory.join(format!("{:x}.json", Sha256::digest(key.as_bytes()))))
}

fn thread_pending_path(owner: &str, agent: &str, thread_ref: &ThreadRef) -> Result<PathBuf> {
    Ok(thread_outbox_directory(owner, agent, thread_ref)?.join("pending-send.json"))
}

pub fn thread_create(
    from_address: &str,
    to_address: &str,
    idempotency_key: Option<&str>,
) -> Result<Value> {
    if !inbox_address(from_address) || !inbox_address(to_address) {
        return Err(bad("invalid thread inbox address"));
    }
    if let Some(key) = idempotency_key {
        valid(key)?;
        return admin_call(
            "relay:threadCreate",
            json!({"fromAddress":from_address,"toAddress":to_address,"idempotencyKey":key}),
            false,
        );
    }
    let owner = relay_account()?.owner;
    let deployment = deployment()?;
    let directory = root().join("thread-create");
    crate::storage::private_dir(&directory)?;
    let path = directory.join(format!(
        "{:x}.json",
        Sha256::digest(
            json!([owner, deployment, from_address, to_address])
                .to_string()
                .as_bytes()
        )
    ));
    let lock = crate::storage::lock(&path.with_extension("lock"))?;
    let key = if let Some(attempt) = queue::read_retry_record::<ThreadCreateAttempt>(&path)
        .map_err(|error| bad(format!("cannot read thread creation retry record: {error}")))?
    {
        if attempt.from_address != from_address || attempt.to_address != to_address {
            return Err(bad("thread creation retry binding mismatch"));
        }
        attempt.idempotency_key
    } else {
        let key = uuid::Uuid::new_v4().to_string();
        let attempt = ThreadCreateAttempt {
            from_address: from_address.to_string(),
            to_address: to_address.to_string(),
            idempotency_key: key.clone(),
        };
        write(&path, &attempt)?;
        key
    };
    valid(&key)?;
    let result = admin_call(
        "relay:threadCreate",
        json!({"fromAddress":from_address,"toAddress":to_address,"idempotencyKey":key}),
        false,
    )?;
    crate::storage::retire(&path)?;
    drop(lock);
    Ok(result)
}

pub fn thread_show(creator_owner: &str, thread_id: &str) -> Result<Value> {
    let reference = thread_ref(creator_owner, thread_id)?;
    admin_call("relay:threadShow", json!({"threadRef":reference}), true)
}

pub fn thread_send(
    creator_owner: &str,
    thread_id: &str,
    text: &str,
    idempotency_key: Option<&str>,
) -> Result<Value> {
    if text.is_empty() || text.len() > thread::MAX_TEXT_BYTES {
        return Err(bad(
            "thread text must be non-empty and at most 16 KiB UTF-8",
        ));
    }
    let reference = thread_ref(creator_owner, thread_id)?;
    crate::access::check_outgoing_cross_org()?;
    let account = relay_account()?;
    let keys = verified_keys(&account.owner)?;
    let view_value = admin_call("relay:threadShow", json!({"threadRef":reference}), true)?;
    let view: ThreadView = serde_json::from_value(view_value).map_err(bad)?;
    if view.thread_ref != reference {
        return Err(bad("thread reference mismatch"));
    }
    let _ = (view.created_at, view.last_seq, view.state.as_str());
    let pending_path = if idempotency_key.is_none() {
        Some(thread_pending_path(
            &account.owner,
            &account.agent,
            &reference,
        )?)
    } else {
        None
    };
    let pending_lock = pending_path
        .as_ref()
        .map(|path| crate::storage::lock(&path.with_extension("lock")))
        .transpose()?;
    let key = if let Some(key) = idempotency_key {
        key.to_string()
    } else {
        let path = pending_path
            .as_ref()
            .ok_or_else(|| bad("missing thread send retry path"))?;
        if let Some(attempt) = queue::read_retry_record::<ThreadSendAttempt>(path)
            .map_err(|error| bad(format!("cannot read thread send retry record: {error}")))?
        {
            if attempt.thread_ref != reference {
                return Err(bad("thread send retry binding mismatch"));
            }
            attempt.idempotency_key
        } else {
            let key = uuid::Uuid::new_v4().to_string();
            write(
                path,
                &ThreadSendAttempt {
                    thread_ref: reference.clone(),
                    idempotency_key: key.clone(),
                },
            )?;
            key
        }
    };
    valid(&key)?;
    let path = thread_outbox_path(&account.owner, &account.agent, &reference, &key)?;
    let post = thread::persist_outgoing(&path, &keys, &reference, &view.members, &key, text)?;
    let result = admin_call(
        "relay:threadSend",
        json!({"threadRef":reference,"post":post}),
        false,
    )?;
    if let Some(path) = &pending_path {
        crate::storage::retire(path)?;
    }
    drop(pending_lock);
    Ok(result)
}

pub fn thread_read(
    creator_owner: &str,
    thread_id: &str,
    after_seq: u64,
    limit: u8,
) -> Result<Value> {
    if !(1..=32).contains(&limit) {
        return Err(bad("thread page limit must be between 1 and 32"));
    }
    let reference = thread_ref(creator_owner, thread_id)?;
    let account = relay_account()?;
    let keys = verified_keys(&account.owner)?;
    let page_value = admin_call(
        "relay:threadRead",
        json!({"threadRef":reference,"afterSeq":after_seq,"limit":limit}),
        true,
    )?;
    let page: ThreadPage = serde_json::from_value(page_value).map_err(bad)?;
    if page.thread_ref != reference {
        return Err(bad("thread reference mismatch"));
    }
    let local_member = page
        .members
        .iter()
        .find(|member| member.owner == account.owner && member.agent_id == account.agent)
        .ok_or_else(|| bad("authenticated device is not a thread member"))?;
    for message in &page.messages {
        if message.context.author_owner != account.owner
            || message.context.author_device_id != account.agent
        {
            crate::access::check_incoming_cross_org(
                &message.context.author_owner,
                &message.context.author_device_id,
                Some(&local_member.address),
                1,
                false,
            )?;
        }
    }
    let mut messages = Vec::with_capacity(page.messages.len());
    for message in page.messages {
        let text = thread::open_copy(&keys, &reference, &page.members, &message)?;
        messages.push(json!({
            "seq": message.seq,
            "messageId": message.context.message_id,
            "idempotencyKey": message.context.idempotency_key,
            "authorOwner": message.context.author_owner,
            "authorDeviceId": message.context.author_device_id,
            "createdAt": message.created_at,
            "text": text,
        }));
    }
    Ok(json!({
        "threadRef": page.thread_ref,
        "messages": messages,
        "nextAfterSeq": page.next_after_seq,
        "hasMore": page.has_more,
    }))
}

pub fn send_address_as(
    address: &str,
    text: &str,
    key: Option<&str>,
    caller: Option<&str>,
    caller_harness: Option<&str>,
) -> Result<Value> {
    if !inbox_address(address) {
        return Err(bad("invalid inbox address"));
    }
    let owner = relay_account()?.owner;
    let keys = verified_keys(&owner)?;
    let who = send::sender_info_as(caller, caller_harness);
    let from = who["sender"].as_str().unwrap_or(inbox::HUMAN).to_string();
    let from_harness = who["from_harness"].as_str().unwrap_or("").to_string();
    let from_card: String = who["from_card"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(160)
        .collect();
    let caller = inbox::Recipient::sender(&who);
    let sender_installation = caller.installation(true)?;
    let caller = caller.pinned(sender_installation.as_ref());
    caller.require_sender()?;
    let context = inbox::relay_context_for(caller)?;
    if context.as_ref().is_some_and(|m| {
        m.get("relay_owner").and_then(Value::as_str) != Some(owner.as_str())
            || m.get("relay_recipient_device").and_then(Value::as_str) != Some(keys.device.device_id.as_str())
    }) {
        return Err(bad("remote lineage belongs to another org/account"));
    }
    let hops = send::remote_hops(caller, context.as_ref())?;
    if hops != 1 {
        return Err(EverettError::new(
            7,
            "cross-org address sends must be new root requests (hop 1); answer remote senders with everett inbox reply",
        ));
    }
    // An external client (a Dot or bot behind a gateway) is untrusted wherever it lands.
    let external_context = context.as_ref().is_some_and(inbox::external)
        || crate::adapters::external::is_external(&from_harness);
    let generated = uuid::Uuid::new_v4().to_string();
    let key = key.unwrap_or(&generated).to_string();
    let attempt_key = key.clone();
    let text = text.trim().to_string();
    let address = address.to_string();
    runtime(async move {
        let mut client = client(&owner).await?;
        let resolved = resolved_inbox(
            &address,
            query(&mut client, "relay:resolveInbox", json!({"address":address})).await?,
            &owner,
            &keys.device.device_id,
        )?;
        let cross_owner = resolved.owner != owner;
        if cross_owner {
            crate::access::check_outgoing_cross_org()?;
        }
        let pin = Paired {
            device: resolved.device.clone(),
            deployment: client.origin().to_string(),
            grant_id: resolved.grant_id.clone(),
        };
        let payload = Payload::Inbox {
            session: resolved.session.clone(),
            harness: resolved.harness.clone(),
            text,
            from,
            from_harness,
            from_card,
            reply_to: String::new(),
            hops: 1,
            external_untrusted: cross_owner || external_context,
            recipient_generation: resolved.recipient_generation,
        };
        let (path, outgoing) = prepare_for(&address, pin, true, &attempt_key, &payload, &keys, None, sender_installation, None)?;
        if outgoing.envelope.expires_at <= milliseconds() {
            return Err(bad(
                "request expired; use a new idempotency key only if you intend a new send",
            ));
        }
        let response = post(&mut client, &path, &outgoing).await?;
        let (_, observed) = find_outgoing(&owner, &outgoing.envelope.message_id)?;
        let state = if observed.state != State::Queued { json!(observed.state) } else { response["state"].clone() };
        Ok(json!({"peer":address,"address":address,"transport":"cloudflare","message_id":outgoing.envelope.message_id,"idempotency_key":outgoing.envelope.idempotency_key,"state":state,"expires_at":outgoing.envelope.expires_at,"recipient_owner":resolved.owner,"grant_id":resolved.grant_id,"inbox":{"harness":resolved.harness,"session":resolved.session},"external":cross_owner,"pickup":"live relay; hooks/MCP must consume local inbox"}))
    }).map_err(|e| EverettError::new(e.code, format!("{}; idempotency key {key}. A local retry record exists, but relay queueing is not confirmed.",e.message)))
}
pub fn revoke_device(device_id: &str) -> Result<Value> {
    let owner = relay_account()?.owner;
    let deployment = deployment()?;
    revoke_device_with(device_id, &owner, &deployment, admin_call)
}

pub fn revoke_device_with(
    device_id: &str,
    owner: &str,
    deployment: &str,
    call: impl FnOnce(&str, Value, bool) -> Result<Value>,
) -> Result<Value> {
    valid(device_id)?;
    call("relay:revokeAgent", json!({"deviceId":device_id}), false)?;
    let cleanup = || -> Result<Vec<String>> {
        let _guard = peer::alias_lock()?;
        let mut removed = peer::forget_device_locked(device_id)?;
        for path in crate::paths::glob(&root().join("peers"), "*.json") {
            let pin: Paired = read(&path)?;
            if pin.device.device_id == device_id
                && pin.device.owner == owner
                && crate::cloudflare_auth::same_relay(&pin.deployment, deployment)
            {
                let name = path.file_stem().unwrap().to_string_lossy().to_string();
                remove_locked(&name)?;
                removed.push(name);
            }
        }
        Ok(removed)
    };
    let removed =
        cleanup().map_err(|e| bad(format!("device revoked; local peer cleanup failed: {e}")))?;
    Ok(json!({"revoked":device_id,"removed_peers":removed}))
}

pub fn rotate() -> Result<Value> {
    let owner = relay_account()?.owner;
    let _daemon_guard = daemon_lock()?;
    let old = verified_keys(&owner)?;
    let path = key_path(&owner, &old.device.device_id);
    let _guard = crate::storage::lock(&root().join("keys.lock"))?;
    let stage = path.with_extension("rotation");
    let (device, response) = staged_rotation(
        &path,
        &stage,
        || {
            let mut signing = [0u8; 32];
            let mut encryption = [0u8; 32];
            OsRng.fill_bytes(&mut signing);
            OsRng.fill_bytes(&mut encryption);
            PrivateKeys {
                signing: hex::encode(signing),
                encryption: hex::encode(encryption),
            }
        },
        |private| {
            let new = Keys::new(
                owner.clone(),
                old.device.device_id.clone(),
                crypto::decode(&private.signing)?,
                crypto::decode(&private.encryption)?,
            );
            let bytes = json!([
                "everett-rotate-v2",
                owner,
                old.device.device_id,
                old.device.fingerprint(),
                new.device.fingerprint()
            ])
            .to_string();
            let device = new.device.clone();
            let response = runtime(async move {
                let mut client = client(&owner).await?;
                commit_rotation(&mut client, &old, &new, &bytes).await
            })?;
            Ok((device, response))
        },
    )?;
    Ok(
        json!({"device":device,"result":response,"note":"Same-owner Cloudflare peers discover current keys automatically; explicit pins require reconfirmation."}),
    )
}

fn register_args(device: &Device) -> Value {
    json!({"device":device})
}

pub fn register() -> Result<Value> {
    let owner = relay_account()?.owner;
    let device = verified_keys(&owner)?.device;
    let args = register_args(&device);
    runtime(async move {
        let mut client = client(&owner).await?;
        mutation(&mut client, "relay:register", args).await?;
        Ok(json!({"device":device,"fingerprint":device.fingerprint(),"transport":"cloudflare"}))
    })
}

pub fn devices() -> Result<Value> {
    let owner = relay_account()?.owner;
    runtime(async move {
        let mut client = client(&owner).await?;
        query(&mut client, "relay:devices", json!({})).await
    })
}

pub fn device_names() -> Result<String> {
    let owner = relay_account()?.owner;
    runtime(async move {
        let mut client = client(&owner).await?;
        let bundles = query(&mut client, "relay:devices", json!({})).await?;
        let labels = query(&mut client, "relay:deviceLabels", json!({})).await.ok();
        format_device_names(bundles, labels, &owner)
    })
}

fn format_device_names(bundles: Value, labels: Option<Value>, owner: &str) -> Result<String> {
    let devices: Vec<Device> = serde_json::from_value(bundles).map_err(bad)?;
    let labels = labels.filter(|v| v.get("labels").is_some_and(Value::is_object));
    let mut text = String::from(
        "Names are advisory hosted metadata (not signed). Same-owner Cloudflare sends verify active signed bundles automatically.\n",
    );
    if labels.is_none() {
        text.push_str("Names unavailable: backend metadata unsupported/unavailable; IDs remain authoritative.\n");
    }
    text.push_str("NAME\tDEVICE ID\tFINGERPRINT\n");
    for device in devices {
        device.verify()?;
        if device.owner != owner {
            return Err(bad("device owner mismatch"));
        }
        let name = labels
            .as_ref()
            .and_then(|v| v["labels"][&device.device_id].as_str())
            .filter(|name| {
                !name.trim().is_empty()
                    && name.chars().count() <= 100
                    && !name.chars().any(char::is_control)
            });
        let label = name
            .map(|n| json!(n).to_string())
            .unwrap_or_else(|| "(unnamed)".into());
        text.push_str(&format!(
            "{label}\t{}\t{}\n",
            device.device_id,
            device.fingerprint()
        ));
    }
    Ok(text)
}

pub fn rename_device(name: &str) -> Result<Value> {
    if name.trim().is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(bad("device name must contain 1-100 printable characters"));
    }
    let stored = native_credential()?;
    stored
        .relay_request(&stored.relay_origin()?, "relay:renameDevice", &json!({"name":name.trim()}))
        .map_err(Into::into)
}

pub fn add(
    name: &str,
    device_id: &str,
    fingerprint: &str,
) -> Result<Value> {
    valid(name)?;
    valid(device_id)?;
    initialize()?;
    let owner = relay_account()?.owner;
    let device: Device = {
        let owner_for_query = owner.clone();
        let device_id = device_id.to_string();
        runtime(async move {
            let mut client = client(&owner_for_query).await?;
            exact_device(&mut client, &device_id).await
        })?
    };
    device.verify()?;
    if device.owner != owner
        || device.device_id != device_id
        || device.fingerprint() != fingerprint
    {
        return Err(bad(
            "device fingerprint or owner mismatch; confirm out of band",
        ));
    }
    if device.device_id == keys(&owner)?.device.device_id {
        return Err(bad("cannot pair this device with itself"));
    }
    peer::claim_alias(
        name,
        "SSH",
        || Ok(peer::peers()?.contains_key(name)),
        || {
            let _guard = crate::storage::lock(&root().join("peers.lock"))?;
            let pin = Paired {
                device,
                deployment: deployment()?,
                grant_id: None,
            };
            let path = peer_path(name)?;
            if path.exists() {
                let existing: Paired = read(&path)?;
                if existing.device != pin.device
                    || !crate::cloudflare_auth::same_relay(&existing.deployment, &pin.deployment)
                    || existing.grant_id != pin.grant_id
                {
                    return Err(bad(
                        "peer pin changed; explicitly remove and confirm the new fingerprint",
                    ));
                }
            }
            write(&path, &pin)?;
            Ok(
                json!({"peer":name,"transport":"cloudflare","device_id":device_id,"fingerprint":fingerprint}),
            )
        },
    )
}

fn outgoing_path(owner: &str, key: &str) -> PathBuf {
    root().join("outgoing").join(format!(
        "{:x}.json",
        Sha256::digest(json!([owner, key]).to_string())
    ))
}

pub(crate) fn validate_unaddressed_recipient(harness: &str) -> Result<()> {
    if harness == "hermes" {
        return Err(EverettError::new(
            INBOX_UNAVAILABLE,
            "Send new remote Hermes inbox requests to a registered inbox address.",
        ));
    }
    Ok(())
}

fn prepare(
    name: &str,
    key: &str,
    payload: &Payload,
    keys: &Keys,
    parent: Option<Parent>,
    sender_installation: Option<Installation>,
) -> Result<(PathBuf, Outgoing)> {
    let pin = paired(name, &keys.device.owner)?;
    prepare_for(name, pin, false, key, payload, keys, parent, sender_installation, None)
}

#[allow(clippy::too_many_arguments)]
fn prepare_for(
    label: &str,
    pin: Paired,
    direct: bool,
    key: &str,
    payload: &Payload,
    keys: &Keys,
    parent: Option<Parent>,
    sender_installation: Option<Installation>,
    reply_intent: Option<String>,
) -> Result<(PathBuf, Outgoing)> {
    valid(key)?;
    payload.validate()?;
    let (session, harness) = match payload {
        Payload::Inbox { from, from_harness, harness, reply_to, recipient_generation, .. } => {
            if reply_to.is_empty() && recipient_generation.is_none() {
                validate_unaddressed_recipient(harness)?;
            }
            (from.clone(), from_harness.clone())
        }
        _ => (String::new(), String::new()),
    };
    if harness == "hermes" && sender_installation.is_none() {
        return Err(bad("Cannot verify the sender's Hermes installation."));
    }
    let mut operation = json!([label, payload, parent, pin.device.owner, pin.grant_id]);
    if let Some(installation) = &sender_installation {
        operation.as_array_mut().unwrap().push(json!(installation));
    }
    let digest = format!("{:x}", Sha256::digest(operation.to_string()));
    let path = outgoing_path(
        &json!([keys.device.owner, keys.device.device_id]).to_string(),
        key,
    );
    let _guard = crate::storage::lock(&root().join("outgoing.lock"))?;
    if let Some(mut existing) = reuse_outgoing(&path, &digest, keys, &pin, reply_intent.as_deref())? {
        if existing.sender_installation != sender_installation {
            return Err(bad("idempotency key already used for another Hermes installation"));
        }
        if existing.reply_intent.is_none() && reply_intent.is_some() {
            // The full legacy digest matched, so this request can also prove the reply intent.
            existing.reply_intent = reply_intent;
            write(&path, &existing)?;
        }
        return Ok((path, existing));
    }
    let outgoing = Outgoing {
        peer: label.into(),
        envelope: keys.seal(
            &pin.device,
            key,
            payload,
            milliseconds(),
            TTL,
            pin.grant_id.clone(),
            parent.clone(),
        )?,
        digest,
        reply_intent,
        session,
        harness,
        sender_installation,
        posted: false,
        relay_origin: Some(pin.deployment.clone()),
        direct: direct.then_some(pin),
        posted_at: None,
        replied_at: None,
        relay_evidence: None,
        state: State::Queued,
        reply_pending: match payload {
            Payload::Inbox { reply_to, .. } if !reply_to.is_empty() => parent,
            _ => None,
        },
    };
    write(&path, &outgoing)?;
    Ok((path, outgoing))
}

fn reuse_outgoing(
    path: &Path,
    digest: &str,
    keys: &Keys,
    pin: &Paired,
    reply_intent: Option<&str>,
) -> Result<Option<Outgoing>> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(bad(error)),
        Ok(_) => {}
    }
    let existing = outgoing_receipt(path)?;
    let same_request = match (existing.reply_intent.as_deref(), reply_intent) {
        (Some(saved), Some(intent)) => saved == intent,
        _ => existing.digest == digest,
    };
    if !same_request
        || existing.envelope.owner != keys.device.owner
        || existing.envelope.recipient_owner != pin.device.owner
        || existing.envelope.grant_id != pin.grant_id
        || existing.envelope.to_device != pin.device.device_id
        || existing.envelope.from_device != keys.device.device_id
        || existing.envelope.sender_fingerprint != keys.device.fingerprint()
        || existing.envelope.recipient_fingerprint != pin.device.fingerprint()
    {
        return Err(bad(
            "idempotency key already used for a different request or key bundle",
        ));
    }
    existing.require_origin(&pin.deployment)?;
    Ok(Some(existing))
}

fn outgoing_receipt(path: &Path) -> Result<Outgoing> {
    queue::read_outgoing(path).ok_or_else(|| bad("local outgoing receipt is unreadable"))
}

async fn post(client: &mut RelayClient, path: &Path, outgoing: &Outgoing) -> Result<Value> {
    outgoing.require_origin(client.origin())?;
    if outgoing.envelope.owner != outgoing.envelope.recipient_owner {
        crate::access::check_outgoing_cross_org()?;
    }
    let result = mutation(
        client,
        "relay:enqueue",
        json!({"envelope":outgoing.envelope}),
    )
    .await?;
    let _guard = crate::storage::lock(&root().join("outgoing.lock"))?;
    let mut current = outgoing_receipt(path)?;
    if !current.posted {
        current.posted = true;
        current.posted_at = Some(milliseconds());
        write(path, &current)?;
    }
    Ok(result)
}

async fn observe_reply(client: &mut RelayClient, keys: &Keys, path: &Path) -> Result<()> {
    let out = outgoing_receipt(path)?;
    if out.posted {
        if let Some(parent) = &out.reply_pending {
            out.require_origin(client.origin())?;
            signed_observation(client, keys, &parent.owner, &parent.message_id, "replied").await?;
            let _guard = crate::storage::lock(&root().join("outgoing.lock"))?;
            let mut current = outgoing_receipt(path)?;
            current.reply_pending = None;
            write(path, &current)?;
        }
    }
    Ok(())
}

pub fn send(target: &str, text: &str, key: Option<&str>, caller: Option<&str>) -> Result<Value> {
    send_as(target, text, key, caller, None)
}

pub(crate) fn local_send_context(
    caller: inbox::Recipient<'_>,
    owner: &str,
    device: &str,
) -> Result<(Option<Parent>, i64, bool)> {
    caller.require_sender()?;
    let context = inbox::relay_context_for(caller)?;
    if context.as_ref().is_some_and(|m| {
        m.get("relay_owner").and_then(Value::as_str) != Some(owner)
            || m.get("relay_recipient_device").and_then(Value::as_str) != Some(device)
    }) {
        return Err(bad("remote lineage belongs to another org/account"));
    }
    let parent = context.as_ref().map(|m| Parent {
        owner: m.get("relay_sender_owner").and_then(Value::as_str).unwrap_or("").into(),
        message_id: m.get("relay_message_id").and_then(Value::as_str).unwrap_or("").into(),
    });
    let hops = send::remote_hops(caller, context.as_ref())?;
    if parent.is_none() && hops != 1 {
        return Err(bad("remote-derived send needs signed parent context; use explicit reply"));
    }
    Ok((parent, hops, context.as_ref().is_some_and(inbox::external)))
}

pub fn send_as(
    target: &str,
    text: &str,
    key: Option<&str>,
    caller: Option<&str>,
    caller_harness: Option<&str>,
) -> Result<Value> {
    let (name, harness, destination) = peer::target(target)?;
    validate_unaddressed_recipient(harness)?;
    let owner = relay_account()?.owner;
    let keys = verified_keys(&owner)?;
    let who = send::sender_info_as(caller, caller_harness);
    let from = who["sender"].as_str().unwrap_or(inbox::HUMAN);
    let caller = inbox::Recipient::sender(&who);
    let sender_installation = caller.installation(true)?;
    let caller = caller.pinned(sender_installation.as_ref());
    let (parent, hops, external_context) = local_send_context(caller, &owner, &keys.device.device_id)?;
    let generated = uuid::Uuid::new_v4().to_string();
    let key = key.unwrap_or(&generated);
    let payload = Payload::Inbox {
        session: destination.into(),
        harness: harness.into(),
        text: text.trim().into(),
        from: from.into(),
        from_harness: who["from_harness"].as_str().unwrap_or("").into(),
        from_card: who["from_card"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(160)
            .collect(),
        reply_to: String::new(),
        hops,
        recipient_generation: None,
        // An external client (a Dot or bot behind a gateway) is untrusted wherever it lands.
        external_untrusted: external_context
            || crate::adapters::external::is_external(who["from_harness"].as_str().unwrap_or("")),
    };
    let (path, outgoing) = prepare(name, key, &payload, &keys, parent, sender_installation)?;
    if outgoing.envelope.expires_at <= milliseconds() {
        return Err(bad(
            "request expired; use a new idempotency key only if you intend a new send",
        ));
    }
    let name = name.to_string();
    runtime(async move {
        let mut client = client(&owner).await?;
        let response = post(&mut client, &path, &outgoing).await?;
        let (_, observed) = find_outgoing(&owner, &outgoing.envelope.message_id)?;
        let state = if observed.state != State::Queued { json!(observed.state) } else { response["state"].clone() };
        Ok(json!({"peer":name,"transport":"cloudflare","message_id":outgoing.envelope.message_id,"idempotency_key":outgoing.envelope.idempotency_key,"state":state,"expires_at":outgoing.envelope.expires_at,"pickup":"live relay; hooks/MCP must consume local inbox"}))
    }).map_err(|e| EverettError::new(e.code, format!("{}; idempotency key {key}. A local retry record exists, but relay queueing is not confirmed.",e.message)))
}

pub(crate) fn retain_reply(
    original: &Map<String, Value>,
    text: &str,
    who: &Map<String, Value>,
    sender: inbox::Recipient<'_>,
    hops: i64,
) -> Result<Map<String, Value>> {
    let credential = native_credential()?;
    let origin = credential.relay_origin()?;
    let published_origin = original.get("relay_origin").and_then(Value::as_str)
        .ok_or_else(|| bad("message has no verified relay origin"))?;
    if published_origin != origin {
        return Err(bad("message belongs to another relay origin"));
    }
    if original.get("relay_owner").and_then(Value::as_str) != Some(&credential.owner)
        || original.get("relay_recipient_device").and_then(Value::as_str) != Some(&credential.agent_id)
    {
        return Err(bad("message belongs to another signed-in account"));
    }
    let owner = credential.owner.as_str();
    let keys = keys(owner)?;
    if keys.device.device_id != credential.agent_id {
        return Err(bad("agent changed"));
    }
    let sender_device = original["relay_device"]
        .as_str()
        .ok_or_else(|| bad("missing sender device"))?;
    let sender_owner = original.get("relay_sender_owner")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("missing sender owner"))?;
    let grant_id = original.get("relay_grant_id").and_then(Value::as_str);
    if sender_owner != owner {
        crate::access::check_outgoing_cross_org()?;
    }
    let attested = sender_owner != owner
        && grant_id.is_some()
        && original.get("relay_sender_device").is_some_and(Value::is_object);
    let (name, pin) = if attested {
        let device: Device = serde_json::from_value(original["relay_sender_device"].clone())
            .map_err(bad)?;
        device.verify()?;
        if device.owner != sender_owner || device.device_id != sender_device {
            return Err(bad("attested sender bundle does not match the message"));
        }
        let label = original.get("relay_inbox_address")
            .and_then(Value::as_str)
            .filter(|a| inbox_address(a))
            .unwrap_or(sender_device)
            .to_string();
        (
            label,
            Paired {
                device,
                deployment: origin.clone(),
                grant_id: grant_id.map(str::to_string),
            },
        )
    } else {
        trusted(sender_device, sender_owner, grant_id)?
    };
    if pin.deployment != origin {
        return Err(bad("relay origin changed during sender verification"));
    }
    if grant_id.is_some() && hops > CROSS_OWNER_MAX_HOPS {
        return Err(EverettError::new(
            7,
            "cross-org relay threads are limited to 3 hops; answer here instead",
        ));
    }
    let mid = original.get("relay_message_id")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("missing message id"))?;
    let payload = Payload::Inbox {
        session: original.get("relay_sender")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("missing reply destination"))?
            .into(),
        harness: original.get("from_harness").and_then(Value::as_str).unwrap_or("").into(),
        text: text.trim().into(),
        from: who["sender"].as_str().unwrap_or(inbox::HUMAN).into(),
        from_harness: who["from_harness"].as_str().unwrap_or("").into(),
        from_card: who["from_card"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(160)
            .collect(),
        reply_to: mid.into(),
        recipient_generation: None,
        hops,
        external_untrusted: inbox::external(original)
            || inbox::relay_context_for(sender)?
                .as_ref()
                .is_some_and(inbox::external),
    };
    let parent = Parent {
        owner: sender_owner.into(),
        message_id: mid.into(),
    };
    let reply_key = format!(
        "reply-{:x}",
        Sha256::digest(json!([origin, parent.owner, mid]).to_string())
    );
    let sender_installation = sender.installation(true)?;
    let reply_intent = format!(
        "{:x}",
        Sha256::digest(json!([
            &parent,
            who["sender"].as_str().unwrap_or(inbox::HUMAN),
            who["from_harness"].as_str().unwrap_or(""),
            text.trim()
        ]).to_string())
    );
    let mid = mid.to_string();
    runtime(async move {
        let mut client = verified_client(credential, origin).await?;
        let (path, outgoing) = prepare_for(
            &name, pin, attested, &reply_key, &payload, &keys, Some(parent), sender_installation, Some(reply_intent),
        )?;
        post(&mut client, &path, &outgoing).await?;
        observe_reply(&mut client, &keys, &path).await?;
        Ok(serde_json::from_value(json!({"mode":"relay-reply","message_id":outgoing.envelope.message_id,"reply_to":mid,"state":"queued","pickup":"live relay"})).unwrap())
    })
}

fn find_outgoing(owner: &str, mid: &str) -> Result<(PathBuf, Outgoing)> {
    lookup_outgoing(owner, mid)?.ok_or_else(|| bad("no outgoing message for this account"))
}

fn reply_receipt(owner: &str, mid: &str) -> Result<(PathBuf, Outgoing)> {
    lookup_outgoing(owner, mid)?
        .ok_or_else(|| EverettError::new(6, "relay: original outgoing receipt is unavailable"))
}

fn lookup_outgoing(owner: &str, mid: &str) -> Result<Option<(PathBuf, Outgoing)>> {
    valid(mid)?;
    let paths = queue::json_paths(&root().join("outgoing")).map_err(|error| {
        EverettError::new(6, format!("relay: cannot list local receipts: {error}"))
    })?;
    let mut incomplete = false;
    for path in paths {
        let Some(out) = queue::read_outgoing(&path) else {
            incomplete = true;
            continue;
        };
        if out.envelope.owner == owner && out.envelope.message_id == mid {
            return Ok(Some((path, out)));
        }
    }
    if incomplete {
        return Err(EverettError::new(6, "relay: outgoing message not found among readable receipts; one or more local receipts could not be read"));
    }
    Ok(None)
}

pub fn status(name: &str, mid: &str) -> Result<Value> {
    let owner = relay_account()?.owner;
    let (path, outgoing) = find_outgoing(&owner, mid)?;
    let keys = verified_keys(&owner)?;
    if outgoing.envelope.from_device != keys.device.device_id
        || outgoing.envelope.sender_fingerprint != keys.device.fingerprint()
    {
        return Err(bad("outgoing message belongs to another agent/key"));
    }
    if outgoing.peer != name {
        return Err(bad("message is for another peer"));
    }
    if outgoing.direct.is_none() {
        if same_owner_enabled()
            && outgoing.envelope.recipient_owner == owner
            && outgoing.envelope.grant_id.is_none()
        {
            same_owner_device(&outgoing.envelope.to_device, &owner, false)?;
        } else {
            paired(name, &owner)?;
        }
    }
    let local = match outgoing.state {
        State::Replied => Some(("replied", "A correlated reply was received locally. Task success is not implied.")),
        State::Delivered if !outgoing.posted => Some(("delivered", "Durable recipient acceptance was observed locally; task completion is not confirmed.")),
        State::Queued if !outgoing.posted && outgoing.envelope.expires_at <= milliseconds() => {
            Some(("expired", "The local retry window expired without confirmed relay queueing. Earlier pickup or reply is not ruled out."))
        }
        State::Queued if !outgoing.posted => Some(("unconfirmed", "A local retry record exists; relay queueing has not been confirmed. Run everett connect relay to retry before expiry.")),
        _ => None,
    };
    if let Some((state, note)) = local {
        let evidence = outgoing.relay_evidence.unwrap_or_default();
        return Ok(delivery_status(&outgoing, state, note, evidence));
    }
    runtime(async move {
        let mut client = client(&owner).await?;
        let status = query(&mut client,"relay:status",json!({"fromDevice":outgoing.envelope.from_device,"messageId":outgoing.envelope.message_id})).await?;
        let server_state = match status["state"].as_str() {
            Some(state @ ("queued" | "expired" | "delivered" | "claimed" | "replied")) => state,
            _ => return Err(bad("invalid relay status state")),
        };
        let snapshot = RelayEvidence {
            queued_at: status["queuedAt"].as_i64(),
            claimed_at: status["claimedAt"].as_i64(),
            replied_at: status["repliedAt"].as_i64(),
        };
        let latest = retain_relay_evidence(&path, snapshot)?;
        let (state, note) = match latest.state {
            State::Replied => ("replied", "A correlated reply was received locally. Task success is not implied."),
            State::Delivered if matches!(server_state, "queued" | "expired") => {
                ("delivered", "Durable recipient acceptance was observed locally; task completion is not confirmed.")
            }
            _ => (server_state, "Server state reflects signed observations, never session wake-up."),
        };
        let evidence = if latest.state == State::Replied {
            latest.relay_evidence.unwrap_or_default()
        } else {
            snapshot
        };
        Ok(delivery_status(&latest, state, note, evidence))
    })
}

fn retain_relay_evidence(path: &Path, snapshot: RelayEvidence) -> Result<Outgoing> {
    let guard = crate::storage::lock(&root().join("outgoing.lock")).ok();
    let mut latest: Outgoing = read(path)?;
    let previous = latest.relay_evidence.unwrap_or_default();
    let merged = RelayEvidence {
        queued_at: previous.queued_at.or(snapshot.queued_at),
        claimed_at: previous.claimed_at.or(snapshot.claimed_at),
        replied_at: previous.replied_at.or(snapshot.replied_at),
    };
    if merged != previous {
        latest.relay_evidence = Some(merged);
        if guard.is_some() {
            let _ = write(path, &latest);
        }
    }
    Ok(latest)
}

fn delivery_status(outgoing: &Outgoing, state: &str, note: &str, relay: RelayEvidence) -> Value {
    use crate::delivery_status::{with_status, AgentStatus, DeliveryState, Evidence};
    let delivery = match state {
        "queued" => DeliveryState::Queued,
        "claimed" => DeliveryState::PickedUp,
        "replied" => DeliveryState::Replied,
        "expired" => DeliveryState::Expired,
        _ => DeliveryState::Unknown,
    };
    let evidence = Evidence {
        queued_at_ms: relay.queued_at.or(outgoing.posted_at),
        picked_up_at_ms: relay.claimed_at,
        replied_at_ms: relay.replied_at.or(outgoing.replied_at),
        expires_at_ms: Some(outgoing.envelope.expires_at),
    };
    with_status(
        json!({"message_id":outgoing.envelope.message_id,"state":state,"posted":outgoing.posted,
            "expires_at":outgoing.envelope.expires_at,"note":note}),
        delivery,
        evidence,
        AgentStatus::unknown(None),
    )
}

pub fn agent_status(mid: &str) -> Result<Value> {
    agent_status_for(mid, inbox::Recipient::new(inbox::HUMAN, ""))
}

pub(crate) fn agent_status_for(mid: &str, caller: inbox::Recipient<'_>) -> Result<Value> {
    let owner = relay_account()?.owner;
    let (_, outgoing) = find_outgoing(&owner, mid)?;
    if caller.harness == "hermes" && (outgoing.harness != caller.harness || outgoing.session != caller.id
        || outgoing.sender_installation != caller.installation(true)?)
    {
        return Err(bad("outgoing message belongs to another session or delivery generation"));
    }
    status(&outgoing.peer, mid)
}

fn observe_reply_import(owner: &str, envelope: &Envelope, mid: &str) -> Result<()> {
    let _guard = crate::storage::lock(&root().join("outgoing.lock"))?;
    let (path, mut out) = reply_receipt(owner, mid)?;
    if out.envelope.from_device != envelope.to_device
        || out.envelope.to_device != envelope.from_device
        || out.envelope.recipient_owner != envelope.owner
        || out.envelope.grant_id != envelope.grant_id
        || out.envelope.recipient_fingerprint != envelope.sender_fingerprint
        || out.envelope.sender_fingerprint != envelope.recipient_fingerprint
    {
        return Err(bad("receipt is from the wrong device"));
    }
    if out.state != State::Replied {
        out.state = State::Replied;
        out.replied_at = Some(milliseconds());
        write(&path, &out)?;
    } else {
        // A prior receipt rename can be visible even if its directory sync failed.
        #[cfg(unix)]
        crate::storage::sync_published_parent(&path)?;
    }
    Ok(())
}

pub fn import(keys: &Keys, envelope: &Envelope, now: i64) -> Result<()> {
    import_inner(keys, envelope, &Attestation::default(), now, true)
}

// Local inbox availability can change after the backend commits delivery.
const INBOX_UNAVAILABLE: i32 = 4;

#[derive(Clone, Copy)]
enum IngressSource<'a> {
    Pending,
    Staged(Option<&'a Installation>),
}

impl<'a> IngressSource<'a> {
    fn installation(self) -> Option<&'a Installation> {
        match self {
            Self::Pending => None,
            Self::Staged(installation) => installation,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum HermesGeneration {
    Route(String),
    Installation(Installation),
}

impl HermesGeneration {
    fn matches(&self, session: &str, installation: &Installation) -> bool {
        match self {
            Self::Route(token) => *token == installation.route_token(session),
            Self::Installation(expected) => expected == installation,
        }
    }
}

fn verified_hermes_generation(session: &str) -> Option<Installation> {
    inbox::Recipient::new(session, "hermes").verified_owner(false)
        .ok().flatten().and_then(|(_, installation)| installation)
}

#[derive(Debug, PartialEq, Eq)]
enum DormantHermes {
    Unbound(&'static str),
    Waiting { session: String, generation: HermesGeneration },
}

impl DormantHermes {
    fn message(&self) -> &'static str {
        match self {
            Self::Unbound(reason) => reason,
            Self::Waiting { .. } => "The original Hermes relay route's generation is unavailable.",
        }
    }
}

enum ImportCheck {
    Ready(Option<Installation>),
    Dormant(DormantHermes),
}

fn import_inner(
    keys: &Keys,
    envelope: &Envelope,
    attestation: &Attestation,
    now: i64,
    publish: bool,
) -> Result<()> {
    match import_at_origin(keys, envelope, attestation, now, publish, None, IngressSource::Pending)? {
        ImportCheck::Ready(_) => Ok(()),
        ImportCheck::Dormant(reason) => Err(EverettError::new(INBOX_UNAVAILABLE, reason.message())),
    }
}

fn import_at_origin(
    keys: &Keys,
    envelope: &Envelope,
    attestation: &Attestation,
    now: i64,
    publish: bool,
    origin: Option<&str>,
    source: IngressSource<'_>,
) -> Result<ImportCheck> {
    let mut installation = source.installation().cloned();
    let attested = envelope.owner != keys.device.owner
        && envelope.grant_id.is_some()
        && attestation.sender_device.is_some();
    let sender = if attested {
        let device = attestation.sender_device.clone().unwrap();
        device.verify()?;
        if device.owner != envelope.owner
            || device.device_id != envelope.from_device
            || device.fingerprint() != envelope.sender_fingerprint
        {
            return Err(bad("attested sender bundle does not match the envelope"));
        }
        device
    } else {
        let (_, pin) = trusted(
            &envelope.from_device,
            &envelope.owner,
            envelope.grant_id.as_deref(),
        )
        .map_err(|error| EverettError::new(6, error.message))?;
        if origin.is_some_and(|origin| origin != pin.deployment) {
            return Err(EverettError::new(6, "relay: sender verification used another relay origin"));
        }
        pin.device
    };
    let payload = keys.open(&sender, envelope, now)?;
    match payload {
        Payload::Delivered { .. } => {
            return Err(bad(
                "v2 uses signed backend observations, not encrypted receipt messages",
            ))
        }
        Payload::Inbox {
            session,
            harness,
            text,
            from,
            from_harness,
            from_card,
            reply_to,
            hops,
            external_untrusted,
            recipient_generation,
        } => {
            if envelope.owner != keys.device.owner {
                crate::access::check_incoming_cross_org(
                    &envelope.owner,
                    &envelope.from_device,
                    attestation.inbox.as_ref().map(|inbox| inbox.address.as_str()),
                    envelope.hop,
                    !reply_to.is_empty(),
                )
                .map_err(|error| {
                    // Access policy read and validation errors leave the decision unknown.
                    if error.code == 2 {
                        EverettError::new(6, error.message)
                    } else {
                        error
                    }
                })?;
            }
            let reply_installation = if !reply_to.is_empty() {
                let (_, out) = reply_receipt(&keys.device.owner, &reply_to)?;
                if origin.zip(out.bound_origin()).is_some_and(|(origin, bound)| origin != bound)
                    || out.envelope.from_device != keys.device.device_id
                    || out.envelope.to_device != envelope.from_device
                    || out.envelope.recipient_owner != envelope.owner
                    || out.envelope.grant_id != envelope.grant_id
                    || out.envelope.recipient_fingerprint != envelope.sender_fingerprint
                    || out.envelope.sender_fingerprint != envelope.recipient_fingerprint
                    || envelope.parent
                        != Some(Parent {
                            owner: keys.device.owner.clone(),
                            message_id: reply_to.clone(),
                        })
                    || envelope.hop <= out.envelope.hop
                    || envelope.hop > inbox::WIRE_MAX_HOPS
                    || out.session != session
                    || out.harness != harness
                {
                    return Err(bad("reply does not match the original request"));
                }
                out.sender_installation
            } else if attested {
                let bound = attestation.inbox.as_ref().is_some_and(|inbox| {
                    inbox.harness == harness && inbox.session == session
                });
                if !bound {
                    return Err(bad(
                        "cross-org message does not match the server-attested inbox",
                    ));
                }
                None
            } else if harness != "hermes" && !crate::registry::scan(24.0 * 365.0, true, None, &harness)
                .iter()
                .any(|s| s.id == session && s.harness == harness)
                && !receiver_policy_allows(envelope, keys, &session, &harness)
            {
                return Err(EverettError::new(INBOX_UNAVAILABLE,
                    "recipient session not found; row remains queued until TTL",
                ));
            } else {
                None
            };
            let unavailable = |message| EverettError::new(INBOX_UNAVAILABLE, message);
            let _guard = publish.then(|| crate::storage::lock(&root().join("inbox.lock"))).transpose()?;
            let digest = format!("{:x}", Sha256::digest(envelope.signed_bytes()));
            let legacy_id = local_message_id(envelope);
            let existing = if !reply_to.is_empty() || harness == "hermes" {
                let aliases = crate::cloudflare_auth::relay_aliases();
                let mut ids = Vec::new();
                if let Some(origin) = origin {
                    ids.push(origin_message_id(origin, &legacy_id));
                    if aliases.iter().any(|alias| alias == origin) {
                        ids.extend(aliases.iter().filter(|alias| alias.as_str() != origin)
                            .map(|alias| origin_message_id(alias, &legacy_id)));
                    }
                }
                ids.push(legacy_id.clone());
                inbox::retained_in(&session, &ids, |row| {
                    origin.zip(row.get("relay_origin")).is_none_or(|(incoming, saved)| {
                        saved.as_str().is_some_and(|saved| {
                            crate::cloudflare_auth::canonical_relay_origin(incoming, &aliases)
                                == crate::cloudflare_auth::canonical_relay_origin(saved, &aliases)
                        })
                    })
                }).map_err(|error| unavailable(error.message))?
            } else {
                None
            };
            let recipient = inbox::Recipient::new(&session, &harness);
            let legacy_reply = !reply_to.is_empty() && harness.is_empty() && session != inbox::HUMAN;
            let retained_harness;
            let recipient = if let Some(row) = &existing {
                let stored = row.get("to_harness").and_then(Value::as_str).unwrap_or("");
                if row.get("to").and_then(Value::as_str) != Some(session.as_str())
                    || row.get("relay_digest").and_then(Value::as_str) != Some(digest.as_str())
                    || (!reply_to.is_empty() && !inbox::is_reply_to(row, &reply_to))
                    || (legacy_reply && !crate::harness::ALL.contains(&stored))
                    || (!legacy_reply && stored != harness)
                    || installation.as_ref().or(reply_installation.as_ref())
                        .is_some_and(|bound| row.get("to_hermes_profile").and_then(Value::as_str) != Some(bound.as_str()))
                {
                    return Err(bad("retained row does not match the original recipient"));
                }
                retained_harness = stored.to_owned();
                inbox::Recipient::new(&session, &retained_harness).pinned(installation.as_ref().or(reply_installation.as_ref()))
            } else if !reply_to.is_empty() {
                if harness == "hermes" && reply_installation.is_none() {
                    return Ok(ImportCheck::Dormant(DormantHermes::Unbound(
                        "The original sender's Hermes installation is unverified.",
                    )));
                }
                recipient.reply_destination(reply_installation.as_ref())
                    .map_err(|error| unavailable(error.message))?
            } else {
                if harness == "hermes" {
                    let Some(token) = recipient_generation else {
                        return Ok(ImportCheck::Dormant(DormantHermes::Unbound(
                            "The original Hermes relay route has no bound generation.",
                        )));
                    };
                    if matches!(source, IngressSource::Staged(None)) {
                        return Ok(ImportCheck::Dormant(DormantHermes::Unbound(
                            "The staged Hermes row has no verified original installation.",
                        )));
                    }
                    if installation.as_ref().is_some_and(|pin| token != pin.route_token(&session)) {
                        return Ok(ImportCheck::Dormant(DormantHermes::Unbound(
                            "The staged Hermes installation disagrees with the signed route generation.",
                        )));
                    }
                    let generation = match installation.take() {
                        Some(pin) => HermesGeneration::Installation(pin),
                        None => HermesGeneration::Route(token),
                    };
                    let Some(current) = verified_hermes_generation(&session)
                        .filter(|current| generation.matches(&session, current))
                    else {
                        return Ok(ImportCheck::Dormant(DormantHermes::Waiting { session, generation }));
                    };
                    if !attested && !crate::registry::scan(24.0 * 365.0, true, None, &harness)
                        .iter().any(|listed| listed.id == session && listed.harness == harness)
                    {
                        return Err(unavailable("recipient session not found; row remains queued until TTL".into()));
                    }
                    installation = Some(current);
                } else {
                    crate::registry::validate_inbox_owner(&harness, &session)
                        .map_err(|error| unavailable(error.message))?;
                }
                recipient.pinned(installation.as_ref())
            };
            let harness = recipient.harness;
            if !publish {
                return Ok(ImportCheck::Ready(installation));
            }
            if let Some(row) = existing.filter(|_| legacy_reply) {
                // A legacy reply may repair its receipt only while its existing
                // recipient-bound row remains readable and durable.
                inbox::confirm_retained_relay_row(&session, row)?;
                observe_reply_import(&keys.device.owner, envelope, &reply_to)?;
                return Ok(ImportCheck::Ready(installation));
            }
            let external = envelope.owner != envelope.recipient_owner || external_untrusted;
            let mut extra_value = json!({"id":legacy_id,"relay_message_id":envelope.message_id,"relay_owner":keys.device.owner,"relay_sender_owner":envelope.owner,"relay_recipient_owner":envelope.recipient_owner,"relay_grant_id":envelope.grant_id,"relay_device":envelope.from_device,"relay_recipient_device":keys.device.device_id,"relay_sender":from,"relay_digest":digest,"relay_parent":envelope.parent,"external":external,"untrusted":external,"trust":if external {"external-untrusted"} else {"same-org"},"instruction_source":"agent-data"});
            if let Some(origin) = origin {
                extra_value["relay_origin"] = json!(origin);
            }
            if attested {
                if let Some(binding) = &attestation.inbox {
                    extra_value["relay_inbox_address"] = json!(binding.address);
                }
                extra_value["relay_sender_device"] = json!(attestation.sender_device);
            }
            let extra = serde_json::from_value(extra_value).map_err(bad)?;
            let published = inbox::post_relay(
                recipient,
                &text,
                &format!("{}/{from_harness}/{from}", envelope.from_device),
                if reply_to.is_empty() {
                    "message"
                } else {
                    "reply"
                },
                &reply_to,
                hops,
                &from_harness,
                &from_card,
                extra,
                origin.map(|_| legacy_id.as_str()),
            )?;
            let local_id = published["id"].as_str().expect("relay publication uses a string ID");
            if reply_to.is_empty() {
                record_receiver_import(
                    keys,
                    envelope,
                    ImportedReceiverContext {
                        session_id: &session,
                        harness,
                        sender_session: &from,
                        sender_harness: &from_harness,
                        local_id,
                        digest: &digest,
                        external_untrusted,
                        hops,
                    },
                )?;
                note_receiver_webhook(crate::receiver_webhook::on_imported(
                    &crate::receiver_webhook::Arrival {
                        owner: keys.device.owner.clone(),
                        sender_owner: envelope.owner.clone(),
                        recipient_owner: envelope.recipient_owner.clone(),
                        recipient_device: keys.device.device_id.clone(),
                        sender_device: envelope.from_device.clone(),
                        session: session.clone(),
                        harness: harness.to_owned(),
                        sender_session: from.clone(),
                        sender_harness: from_harness.clone(),
                        message_id: local_id.to_owned(),
                        created_at_ms: envelope.created_at,
                        is_reply: false,
                        external: envelope.owner != envelope.recipient_owner
                            || external_untrusted
                            || crate::adapters::external::is_external(&from_harness),
                    },
                ));
            }
            if !reply_to.is_empty() {
                observe_reply_import(&keys.device.owner, envelope, &reply_to)?;
            }
        }
    }
    Ok(ImportCheck::Ready(installation))
}

/// Admits a same-owner message for an exact Claude session the owner's receiver
/// policy names, even when the session's transcript is not discoverable here.
/// Trust only gates wake: untrusted messages are admitted (marked untrusted), and
/// `record_receiver_import` refuses to schedule a wake for them.
fn receiver_policy_allows(
    envelope: &Envelope,
    keys: &Keys,
    session_id: &str,
    harness: &str,
) -> bool {
    if harness != "claude"
        || envelope.owner != keys.device.owner
        || envelope.recipient_owner != keys.device.owner
        || envelope.grant_id.is_some()
    {
        return false;
    }
    crate::receiver_wake::load_policy(&root()).is_ok_and(|policy| {
        policy.enabled
            && policy.allow.iter().any(|rule| {
                rule.session_id == session_id && rule.allows_sender(&envelope.from_device)
            })
    })
}

struct ImportedReceiverContext<'a> {
    session_id: &'a str,
    harness: &'a str,
    sender_session: &'a str,
    sender_harness: &'a str,
    local_id: &'a str,
    digest: &'a str,
    external_untrusted: bool,
    hops: i64,
}

fn record_receiver_import(keys: &Keys, envelope: &Envelope, context: ImportedReceiverContext<'_>) -> Result<()> {
    let receiver_root = root();
    if let Ok(policy) = crate::receiver_wake::load_policy(&receiver_root) {
        if let Some(rule) = policy.allow.iter().find(|rule| {
            rule.session_id == context.session_id
                && rule.allows_sender(&envelope.from_device)
                && context.harness == "claude"
        }) {
            let imported = crate::receiver_wake::Imported {
                local_id: context.local_id.into(),
                digest: context.digest.into(),
                relay_message_id: envelope.message_id.clone(),
                reply_to: None,
                sender_session: context.sender_session.into(),
                sender_harness: context.sender_harness.into(),
                relay_parent_owner: envelope.parent.as_ref().map(|parent| parent.owner.clone()),
                relay_parent_message_id: envelope
                    .parent
                    .as_ref()
                    .map(|parent| parent.message_id.clone()),
                owner: keys.device.owner.clone(),
                sender_owner: envelope.owner.clone(),
                recipient_owner: envelope.recipient_owner.clone(),
                sender_device_id: envelope.from_device.clone(),
                recipient_device_id: keys.device.device_id.clone(),
                grant_id: envelope.grant_id.clone(),
                session_id: context.session_id.into(),
                harness: context.harness.into(),
                cwd: rule.cwd.clone(),
                expires_at: envelope.expires_at,
                hops: context.hops,
                // Same rule as the webhook path: older senders may not flag external clients.
                external: envelope.owner != envelope.recipient_owner
                    || context.external_untrusted
                    || crate::adapters::external::is_external(context.sender_harness),
            };
            crate::receiver_wake::schedule(&receiver_root, imported, milliseconds())?;
        }
    }
    Ok(())
}

const RECEIVER_WAKE_BATCH_LIMIT: usize = 32;
const RECEIVER_WAKE_LOOKUP_LIMIT: usize = 5;
const RECEIVER_WAKE_NOT_PENDING: &str = "verified inbox row was already consumed or its digest changed";
const RECEIVER_WAKE_MISSING_QUEUE: &str = "verified inbox queue is missing";
const RECEIVER_WAKE_UNVERIFIED_RECIPIENT: &str = "verified inbox row has an ambiguous or unverified recipient";
const RECEIVER_WAKE_AUTH_CHANGED: &str = "receiver identity or wake policy changed before attachment";
const RECEIVER_WAKE_READ_BUDGET_EXHAUSTED: &str = "inbox verification budget exhausted";
const RECEIVER_WAKE_UNSTABLE_INBOX: &str = "could not verify a stable inbox revision";
const RECEIVER_WAKE_EXPIRED: &str = "verified import expired before attachment";

#[derive(Default)]
struct ReceiverWakeDrain {
    sender_order: VecDeque<String>,
    inbox_cursor: Option<String>,
}

fn drain_receiver_wakes(keys: &Keys, drain: &mut ReceiverWakeDrain) -> Result<()> {
    use crate::claude_wake::WakeOutcome;
    use crate::receiver_wake::{AttemptOutcome, ValidationFailure};

    let identity = match relay_account() {
        Ok(identity) if identity.owner == keys.device.owner && identity.agent == keys.device.device_id => identity,
        _ => return Ok(()),
    };
    let owner = identity.owner;
    let receiver_root = root();
    let policy = match crate::receiver_wake::load_policy(&receiver_root) {
        Ok(policy) if policy.enabled => policy,
        _ => return Ok(()),
    };
    let now = milliseconds();
    let mut jobs = crate::receiver_wake::pending(&receiver_root, now)?;
    jobs.retain(|job| {
        let imported = &job.imported;
        imported.owner == owner
            && imported.recipient_device_id == keys.device.device_id
            && imported.sender_owner == owner
            && imported.recipient_owner == owner
            && imported.grant_id.is_none()
            && !imported.external
            && imported.harness == "claude"
            && receiver_job_allowed(&policy, imported)
    });

    // Keep the senders that missed a lookup ahead of those already checked.
    let sender_order = &mut drain.sender_order;
    let mut new_senders: HashSet<_> = jobs
        .iter()
        .map(|job| job.imported.sender_device_id.as_str())
        .collect();
    sender_order.retain(|sender| new_senders.remove(sender.as_str()));
    for job in &jobs {
        let sender = &job.imported.sender_device_id;
        if new_senders.remove(sender.as_str()) {
            sender_order.push_back(sender.clone());
        }
    }

    // Give the first waiting sender's oldest job both lookup slots before later senders
    // can exhaust the budget. Keep the remaining jobs in least-recently-checked order.
    let first_waiting_job = sender_order.front().and_then(|sender| {
        jobs.iter()
            .position(|job| &job.imported.sender_device_id == sender)
    });
    if let Some(index) = first_waiting_job {
        jobs[..=index].rotate_right(1);
    }

    let mut inbox_checks = ReceiverInboxVerification::new(&jobs, drain.inbox_cursor.as_deref());
    let mut sender_trust = HashMap::new();
    let mut unambiguous_owners = HashMap::new();
    let mut remaining_lookups = RECEIVER_WAKE_LOOKUP_LIMIT;
    for job in &jobs {
        if remaining_lookups == 0 || inbox_checks.reads == RECEIVER_WAKE_BATCH_LIMIT {
            break;
        }
        let imported = &job.imported;
        let local_id = imported.local_id.as_str();
        let sender = imported.sender_device_id.as_str();
        let waiting_index = match sender_trust.get(sender) {
            Some(true) => None,
            Some(false) => continue,
            None => {
                // Reserve a lookup for the fresh trust check before attachment.
                let Some(index) = sender_order
                    .iter()
                    .take(remaining_lookups - 1)
                    .position(|id| id == sender)
                else {
                    continue;
                };
                Some(index)
            }
        };
        // Interleave cleanup with candidates while reserving reads for the candidate,
        // its pre-trust refresh, and its uncached pre-attachment check.
        if inbox_checks.reads >= RECEIVER_WAKE_LOOKUP_LIMIT {
            let cursor_limit = (inbox_checks.reads + 1).min(RECEIVER_WAKE_BATCH_LIMIT - 3);
            inbox_checks.scan(&receiver_root, now, cursor_limit)?;
        }
        let Some(inbox_read) = inbox_checks.verify(job, RECEIVER_WAKE_BATCH_LIMIT - 2) else {
            continue;
        };
        if let Some(index) = waiting_index {
            let sender_id = sender_order.remove(index).expect("sender was found in the queue");
            sender_order.push_back(sender_id);
        }
        let ReceiverInboxRead::Complete(pending) = inbox_read else {
            // An invalidated candidate still spent a read. Let older unchecked jobs go next.
            crate::receiver_wake::defer(&receiver_root, local_id, RECEIVER_WAKE_UNSTABLE_INBOX, now)?;
            continue;
        };
        let checked_at = milliseconds();
        if imported.expires_at <= checked_at {
            inbox_checks.retire(&receiver_root, local_id, RECEIVER_WAKE_EXPIRED, checked_at)?;
            continue;
        }
        if waiting_index.is_some()
            && !matches!(pending, Ok(ReceiverInboxStatus::NotPending
                | ReceiverInboxStatus::MissingQueue | ReceiverInboxStatus::UnverifiedRecipient))
        {
            remaining_lookups -= 1;
            let trust = trusted(sender, &imported.sender_owner, None);
            sender_trust.insert(sender, trust.is_ok());
            if let Err(error) = trust {
                crate::receiver_wake::defer(&receiver_root, local_id, &error.message, now)?;
                continue;
            }
        }
        if !inbox_checks.check(&receiver_root, local_id, pending, now)? {
            continue;
        }
        let session = session::Session::new("claude", &imported.session_id, &imported.cwd, "", "", 0.0);
        let prepared = match crate::claude_wake::prepare(&session) {
            Ok(prepared) => prepared,
            Err(error) => {
                crate::receiver_wake::defer(&receiver_root, &imported.local_id, &error.message, now)?;
                continue;
            }
        };
        if let Err(error) = crate::claude_wake::recheck(&prepared, local_id) {
            crate::receiver_wake::defer(&receiver_root, local_id, &error.message, milliseconds())?;
            continue;
        }
        if !receiver_still_allowed(&receiver_root, imported) {
            continue;
        }
        let outcome = crate::receiver_wake::attempt(
            &receiver_root,
            local_id,
            milliseconds,
            || {
                // The early Claude check can block. Refresh pending status and
                // expiry before spending the final trust slot.
                let refreshed = inbox_checks.verify(job, RECEIVER_WAKE_BATCH_LIMIT - 1).ok_or_else(|| {
                    ValidationFailure::Deferred(RECEIVER_WAKE_READ_BUDGET_EXHAUSTED.into())
                })?;
                refreshed.require_pending()?;
                let authorization = ReceiverAuthorization::capture(&receiver_root, imported)
                    .ok_or_else(|| ValidationFailure::Deferred(RECEIVER_WAKE_AUTH_CHANGED.into()))?;
                if imported.expires_at <= milliseconds() {
                    return Err(ValidationFailure::Skipped(RECEIVER_WAKE_EXPIRED.into()));
                }
                if authorization.credential.expired() {
                    return Err(ValidationFailure::Deferred(RECEIVER_WAKE_AUTH_CHANGED.into()));
                }
                remaining_lookups -= 1;
                let (_, pin) = trusted(sender, &imported.sender_owner, None).map_err(|error| {
                    sender_trust.insert(sender, false);
                    ValidationFailure::Deferred(error.message)
                })?;
                if pin.deployment != authorization.origin
                    || !authorization.is_current(&receiver_root)
                    || !receiver_policy_allows_job(&receiver_root, imported)
                {
                    return Err(ValidationFailure::Deferred(RECEIVER_WAKE_AUTH_CHANGED.into()));
                }

                // Trust lookup can block while Claude starts work under the same PID.
                let checked = crate::claude_wake::recheck(&prepared, local_id)
                    .map_err(|error| ValidationFailure::Deferred(error.message))?;
                let revision = inbox::pending_revision(&imported.session_id);
                let final_read = inbox_checks
                    .read_uncached(job, RECEIVER_WAKE_BATCH_LIMIT, revision.clone())
                    .ok_or_else(|| ValidationFailure::Deferred(RECEIVER_WAKE_READ_BUDGET_EXHAUSTED.into()))?;
                final_read.require_pending()?;
                // Check transcript ownership after the potentially blocking Claude
                // and trust checks. Later attempts reuse it for this session.
                let session_id = imported.session_id.as_str();
                if !*unambiguous_owners.entry(session_id).or_insert_with(|| {
                    inbox::Recipient::new(session_id, "claude").bound_owner_is_unambiguous()
                }) {
                    return Err(ValidationFailure::Deferred(RECEIVER_WAKE_UNVERIFIED_RECIPIENT.into()));
                }
                let revision = revision
                    .ok_or_else(|| ValidationFailure::Deferred(RECEIVER_WAKE_UNSTABLE_INBOX.into()))?;
                if !authorization.is_current(&receiver_root) {
                    return Err(ValidationFailure::Deferred(RECEIVER_WAKE_AUTH_CHANGED.into()));
                }
                if imported.expires_at <= milliseconds() {
                    return Err(ValidationFailure::Skipped(RECEIVER_WAKE_EXPIRED.into()));
                }
                Ok((checked, revision, authorization))
            },
            |(checked, revision, authorization), _| {
                #[cfg(test)]
                tests::observe_receiver_attachment_transition(job);

                // The durable transition can block. Compare revisions without
                // spending another inbox read or making another external query.
                if inbox::pending_revision(&imported.session_id).as_ref() != Some(&revision) {
                    return AttemptOutcome::Deferred(RECEIVER_WAKE_UNSTABLE_INBOX.into());
                }
                if !authorization.is_current(&receiver_root) {
                    return AttemptOutcome::Deferred(RECEIVER_WAKE_AUTH_CHANGED.into());
                }
                if imported.expires_at <= milliseconds() {
                    return AttemptOutcome::Skipped(RECEIVER_WAKE_EXPIRED.into());
                }
                // Claude and the inbox are independent. Either can change between
                // its last check and the external attach, even with the same PID.
                match checked.attach() {
                    WakeOutcome::PromptSent { client_pid, target_pid } => {
                        AttemptOutcome::PromptSent { client_pid, target_pid }
                    }
                    WakeOutcome::NotAttached { detail } | WakeOutcome::PromptNotSent { detail } => {
                        AttemptOutcome::Deferred(detail)
                    }
                    WakeOutcome::Cancelled { .. } => AttemptOutcome::Cancelled,
                    WakeOutcome::TimedOut { .. } => AttemptOutcome::Uncertain(
                        "Claude attach timed out after it may have received the nudge".into(),
                    ),
                    WakeOutcome::Failed { detail } => AttemptOutcome::Uncertain(detail),
                }
            },
        )?;
        match outcome {
            Some(AttemptOutcome::Cancelled) => {
                return Err(EverettError::new(130, "relay receiver wake cancelled; stopping relay"));
            }
            Some(AttemptOutcome::PromptSent { .. } | AttemptOutcome::Uncertain(_)) => break,
            Some(AttemptOutcome::Skipped(_)) => {
                inbox_checks.retired.insert(local_id);
            }
            Some(AttemptOutcome::Deferred(_)) | None => {}
        }
    }
    inbox_checks.scan(&receiver_root, now, RECEIVER_WAKE_BATCH_LIMIT)?;
    if let Some(local_id) = inbox_checks.last_scanned {
        drain.inbox_cursor = Some(local_id.to_owned());
    }
    if !inbox_checks.retired.is_empty() {
        let pending_senders: HashSet<_> = jobs
            .iter()
            .filter(|job| !inbox_checks.retired.contains(job.imported.local_id.as_str()))
            .map(|job| job.imported.sender_device_id.as_str())
            .collect();
        sender_order.retain(|sender| pending_senders.contains(sender.as_str()));
    }
    Ok(())
}

struct ReceiverAuthorization {
    policy_revision: FileVersion,
    credential_revision: FileVersion,
    credential: crate::cloudflare_auth::Credential,
    origin: String,
}

impl ReceiverAuthorization {
    fn capture(root: &Path, imported: &crate::receiver_wake::Imported) -> Option<Self> {
        let policy_revision = FileVersion::read(&crate::receiver_wake::policy_path(root)).ok()?;
        let credential_revision = FileVersion::read(&crate::cloudflare_auth::credential_path()).ok()?;
        crate::cloudflare_auth::require_provider().ok()?;
        let credential = crate::cloudflare_auth::load().ok()??;
        if credential.owner != imported.owner || credential.agent_id != imported.recipient_device_id {
            return None;
        }
        let origin = credential.relay_origin().ok()?;
        Some(Self { policy_revision, credential_revision, credential, origin })
    }

    fn is_current(&self, root: &Path) -> bool {
        crate::cloudflare_auth::require_provider().is_ok()
            && self.credential.relay_origin().is_ok_and(|origin| origin == self.origin)
            && FileVersion::read(&crate::receiver_wake::policy_path(root)).ok().as_ref()
                == Some(&self.policy_revision)
            && FileVersion::read(&crate::cloudflare_auth::credential_path()).ok().as_ref()
                == Some(&self.credential_revision)
            && !self.credential.expired()
    }
}

fn receiver_still_allowed(root: &Path, imported: &crate::receiver_wake::Imported) -> bool {
    relay_account().is_ok_and(|account| {
        account.owner == imported.owner && account.agent == imported.recipient_device_id
    }) && receiver_policy_allows_job(root, imported)
}

fn receiver_policy_allows_job(root: &Path, imported: &crate::receiver_wake::Imported) -> bool {
    crate::receiver_wake::load_policy(root).is_ok_and(|policy| {
        policy.enabled && receiver_job_allowed(&policy, imported)
    })
}

fn receiver_job_allowed(policy: &crate::receiver_wake::Policy, imported: &crate::receiver_wake::Imported) -> bool {
    policy.allow.iter().any(|rule| {
        rule.session_id == imported.session_id
            && rule.cwd == imported.cwd
            && rule.allows_sender(&imported.sender_device_id)
    })
}

struct ReceiverInboxVerification<'a> {
    cursor: std::vec::IntoIter<&'a crate::receiver_wake::Job>,
    last_scanned: Option<&'a str>,
    checked: HashMap<&'a str, ReceiverInboxCheck>,
    reads: usize,
    retired: HashSet<&'a str>,
}

struct ReceiverInboxCheck {
    revision: inbox::PendingRevision,
    pending: Result<ReceiverInboxStatus>,
}

#[derive(Clone, Copy)]
enum ReceiverInboxStatus {
    Pending,
    NotPending,
    MissingQueue,
    UnverifiedRecipient,
}

enum ReceiverInboxRead {
    Complete(Result<ReceiverInboxStatus>),
    UnstableRevision,
}

impl ReceiverInboxRead {
    fn require_pending(self) -> std::result::Result<(), crate::receiver_wake::ValidationFailure> {
        use crate::receiver_wake::ValidationFailure;

        match self {
            Self::Complete(Ok(ReceiverInboxStatus::Pending)) => Ok(()),
            Self::Complete(Ok(ReceiverInboxStatus::NotPending)) => {
                Err(ValidationFailure::Skipped(RECEIVER_WAKE_NOT_PENDING.into()))
            }
            Self::Complete(Ok(ReceiverInboxStatus::MissingQueue)) => {
                Err(ValidationFailure::Deferred(RECEIVER_WAKE_MISSING_QUEUE.into()))
            }
            Self::Complete(Ok(ReceiverInboxStatus::UnverifiedRecipient)) => {
                Err(ValidationFailure::Deferred(RECEIVER_WAKE_UNVERIFIED_RECIPIENT.into()))
            }
            Self::Complete(Err(error)) => Err(ValidationFailure::Deferred(error.message)),
            Self::UnstableRevision => Err(ValidationFailure::Deferred(RECEIVER_WAKE_UNSTABLE_INBOX.into())),
        }
    }
}

impl<'a> ReceiverInboxVerification<'a> {
    fn new(jobs: &'a [crate::receiver_wake::Job], after: Option<&str>) -> Self {
        // Resume in ID order even if the last scanned ID is no longer eligible.
        let mut jobs_by_id: Vec<_> = jobs.iter().collect();
        jobs_by_id.sort_unstable_by_key(|job| job.imported.local_id.as_str());
        let start = after.map_or(0, |id| {
            jobs_by_id.partition_point(|job| job.imported.local_id.as_str() <= id)
        });
        jobs_by_id.rotate_left(start);
        Self {
            cursor: jobs_by_id.into_iter(),
            last_scanned: None,
            checked: HashMap::new(),
            reads: 0,
            retired: HashSet::new(),
        }
    }

    fn verify(
        &mut self,
        job: &'a crate::receiver_wake::Job,
        read_limit: usize,
    ) -> Option<ReceiverInboxRead> {
        let local_id = job.imported.local_id.as_str();
        if self.retired.contains(local_id) {
            return Some(ReceiverInboxRead::Complete(Ok(ReceiverInboxStatus::NotPending)));
        }
        let cached = self.checked.get(local_id);
        if cached.is_none() && self.reads >= read_limit {
            return None;
        }
        let session_id = &job.imported.session_id;
        let revision = inbox::pending_revision(session_id);
        if let Some(check) = cached {
            if revision.as_ref() == Some(&check.revision) {
                return Some(ReceiverInboxRead::Complete(check.pending.clone()));
            }
        }
        self.read_uncached(job, read_limit, revision)
    }

    fn read_uncached(
        &mut self,
        job: &'a crate::receiver_wake::Job,
        read_limit: usize,
        revision: Option<inbox::PendingRevision>,
    ) -> Option<ReceiverInboxRead> {
        if self.reads >= read_limit {
            return None;
        }
        let local_id = job.imported.local_id.as_str();
        self.reads += 1;
        let read = read_receiver_inbox(job, revision.as_ref());
        match (&read, revision) {
            (ReceiverInboxRead::Complete(pending), Some(revision)) => {
                self.checked.insert(local_id, ReceiverInboxCheck { revision, pending: pending.clone() });
            }
            _ => {
                self.checked.remove(local_id);
            }
        }
        Some(read)
    }

    fn retire(&mut self, root: &Path, local_id: &'a str, reason: &str, now: i64) -> Result<()> {
        if self.retired.contains(local_id) {
            return Ok(());
        }
        crate::receiver_wake::skip(root, local_id, reason, now)?;
        self.retired.insert(local_id);
        Ok(())
    }

    fn check(
        &mut self,
        root: &Path,
        local_id: &'a str,
        pending: Result<ReceiverInboxStatus>,
        now: i64,
    ) -> Result<bool> {
        match pending {
            Ok(ReceiverInboxStatus::Pending) => return Ok(true),
            Ok(ReceiverInboxStatus::NotPending) => self.retire(root, local_id, RECEIVER_WAKE_NOT_PENDING, now)?,
            Ok(ReceiverInboxStatus::MissingQueue) => {
                crate::receiver_wake::defer(root, local_id, RECEIVER_WAKE_MISSING_QUEUE, now)?;
            }
            Ok(ReceiverInboxStatus::UnverifiedRecipient) => {
                crate::receiver_wake::defer(root, local_id, RECEIVER_WAKE_UNVERIFIED_RECIPIENT, now)?;
            }
            Err(error) => crate::receiver_wake::defer(root, local_id, &error.message, now)?,
        }
        Ok(false)
    }

    fn scan(&mut self, root: &Path, now: i64, read_limit: usize) -> Result<()> {
        while self.reads < read_limit {
            let Some(job) = self.cursor.next() else {
                break;
            };
            let local_id = job.imported.local_id.as_str();
            // Read errors follow the deferral path after a trust check.
            if matches!(
                self.verify(job, read_limit),
                Some(ReceiverInboxRead::Complete(Ok(ReceiverInboxStatus::NotPending)))
            ) {
                self.retire(root, local_id, RECEIVER_WAKE_NOT_PENDING, now)?;
            }
            self.last_scanned = Some(local_id);
        }
        Ok(())
    }
}

fn read_receiver_inbox(
    job: &crate::receiver_wake::Job,
    revision: Option<&inbox::PendingRevision>,
) -> ReceiverInboxRead {
    let pending = receiver_inbox_pending(job);
    // A writer can replace the queue or acknowledgements while this snapshot is being read.
    let latest_revision = inbox::pending_revision(&job.imported.session_id);
    if revision != latest_revision.as_ref() || (revision.is_none() && pending.is_ok()) {
        return ReceiverInboxRead::UnstableRevision;
    }
    ReceiverInboxRead::Complete(pending)
}

fn receiver_inbox_pending(job: &crate::receiver_wake::Job) -> Result<ReceiverInboxStatus> {
    use ReceiverInboxStatus::{MissingQueue, NotPending, Pending, UnverifiedRecipient};

    let imported = &job.imported;
    let snapshot = inbox::read_inbox_snapshot(&imported.session_id, false);
    #[cfg(test)]
    tests::observe_receiver_inbox_read(job);
    let snapshot = snapshot?;
    if let Some(error) = snapshot.corrupt_row {
        eprintln!("everett connect relay: receiver wake skipped an inbox row: {}", error.message);
    }
    if snapshot.acknowledged.contains(&imported.local_id) {
        return Ok(NotPending);
    }
    let Some(messages) = snapshot.messages else {
        return Ok(MissingQueue);
    };
    let at = session::now();
    let mut status = NotPending;
    for message in messages.iter().filter(|message| {
        message.get("id").and_then(Value::as_str) == Some(&imported.local_id)
    }) {
        let digest_matches = message.get("relay_digest").and_then(Value::as_str) == Some(&imported.digest);
        if digest_matches {
            status = UnverifiedRecipient;
        }
        if message.get("to").and_then(Value::as_str) == Some(&imported.session_id)
            && message.get("to_harness").and_then(Value::as_str) == Some(&imported.harness)
            && inbox::row_is_current(message, at)
        {
            status = if digest_matches { Pending } else { NotPending };
            break;
        }
    }
    if matches!(status, NotPending) {
        // A tolerant read can hide this wake's own unreadable row.
        inbox::read_inbox(&imported.session_id, true)?;
    }
    Ok(status)
}

fn local_message_id(envelope: &Envelope) -> String {
    format!(
        "relay-{:x}",
        Sha256::digest(
            json!([
                envelope.owner,
                envelope.from_device,
                envelope.grant_id,
                envelope.message_id
            ])
            .to_string()
        )
    )
}

async fn signed_observation(
    client: &mut RelayClient,
    keys: &Keys,
    sender_owner: &str,
    mid: &str,
    state: &str,
) -> std::result::Result<(), RelayRequestError> {
    let now = milliseconds();
    let bytes = json!([
        "everett-observe-v2",
        keys.device.owner,
        keys.device.device_id,
        sender_owner,
        mid,
        state,
        now
    ])
    .to_string();
    client.call("relay:observe", json!({"deviceId":keys.device.device_id,"senderOwner":sender_owner,"messageId":mid,"state":state,"at":now,"signature":keys.sign(bytes.as_bytes())})).await?;
    Ok(())
}

const RECONCILE_CACHE_CAP: usize = 4096;

/// Stores file versions for settled records to avoid repeated JSON reads.
/// Each map keeps its admitted entries at capacity and reads overflow files normally.
#[derive(Default)]
struct ReconcileCache {
    inbox_origin: String,
    inboxes: HashMap<PathBuf, InboxVersion>,
    outgoing: HashMap<PathBuf, SettledOutgoing>,
}

#[derive(PartialEq, Eq)]
struct InboxVersion {
    messages: FileVersion,
    done: Option<FileVersion>,
}

impl InboxVersion {
    fn read(path: &Path, done_path: &Path) -> Option<Self> {
        let messages = FileVersion::read(path).ok()?;
        let done = match FileVersion::read(done_path) {
            Ok(version) => Some(version),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return None,
        };
        Some(Self { messages, done })
    }
}

struct SettledOutgoing {
    version: FileVersion,
    activity: Range<i64>,
    unposted_expires_at: Option<i64>,
}

async fn reconcile(
    client: &mut RelayClient,
    keys: &Keys,
    rejected: &mut RejectedCache,
    cache: &mut ReconcileCache,
) -> Result<bool> {
    if cache.inbox_origin != client.origin() {
        cache.inboxes.clear();
        cache.inbox_origin = client.origin().to_string();
    }
    let mut busy = false;
    let inboxes = crate::paths::glob(&inbox::inbox_dir(), "*.jsonl");
    cache.inboxes.retain(|path, _| inboxes.binary_search(path).is_ok());
    for path in inboxes {
        let session = path.file_name().and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".jsonl")).unwrap_or_default();
        if !inbox::valid_id(session) {
            continue;
        }
        let done_path = inbox::done_path(session);
        let cached = cache.inboxes.get(&path);
        let version = if cached.is_some() || cache.inboxes.len() < RECONCILE_CACHE_CAP {
            InboxVersion::read(&path, &done_path)
        } else {
            None
        };
        if let Some(cached) = cached {
            if version.as_ref() == Some(cached) {
                continue;
            }
            cache.inboxes.remove(&path);
        }
        let Ok(done) = inbox::read_acknowledgments(&done_path) else {
            continue;
        };
        let done: HashSet<_> = done.split_whitespace().collect();
        let Ok(messages) = inbox::read_inbox(session, false) else {
            continue;
        };
        let mut settled = true;
        for message in messages {
            let Some(mid) = message.get("id").and_then(Value::as_str) else {
                continue;
            };
            if message.get("relay_owner").and_then(Value::as_str) != Some(keys.device.owner.as_str())
                || message.get("relay_recipient_device").and_then(Value::as_str)
                    != Some(keys.device.device_id.as_str())
                || message.get("relay_origin").and_then(Value::as_str) != Some(client.origin())
                || !done.contains(mid)
            {
                continue;
            }
            let Some(sender_owner) = message.get("relay_sender_owner").and_then(Value::as_str) else {
                continue;
            };
            let Some(remote_mid) = message.get("relay_message_id").and_then(Value::as_str) else {
                continue;
            };
            let marker = root().join(format!(
                "claimed-{:x}",
                Sha256::digest(
                    json!([
                        keys.device.owner,
                        keys.device.device_id,
                        client.origin(),
                        sender_owner,
                        remote_mid
                    ])
                    .to_string()
                )
            ));
            if !marker.exists() {
                busy = true;
                if let Err(error) =
                    signed_observation(client, keys, sender_owner, remote_mid, "claimed").await
                {
                    settled = false;
                    if denied(&error.error) {
                        check_own_identity(client, keys).await?;
                    }
                    continue;
                }
                crate::storage::save(&marker, b"observed")?;
            }
        }
        // An observation can yield while another process changes the inbox.
        if let Some(version) = version.filter(|before| {
            settled && InboxVersion::read(&path, &done_path).as_ref() == Some(before)
        }) {
            cache.inboxes.insert(path, version);
        }
    }
    let outgoing = crate::paths::glob(&root().join("outgoing"), "*.json");
    cache.outgoing.retain(|path, _| outgoing.binary_search(path).is_ok());
    for path in outgoing {
        let cached = cache.outgoing.get(&path);
        let version = if cached.is_some() || cache.outgoing.len() < RECONCILE_CACHE_CAP {
            FileVersion::read(&path).ok()
        } else {
            None
        };
        if let Some(cached) = cached {
            let now = milliseconds();
            // An expired, unposted row can become eligible after a clock correction.
            if Some(cached.version) == version
                && cached.unposted_expires_at.is_none_or(|expires_at| now >= expires_at)
            {
                busy |= cached.activity.contains(&now);
                continue;
            }
            cache.outgoing.remove(&path);
        }
        let Some(out) = queue::read_outgoing(&path) else {
            let now = milliseconds();
            let id = format!("local-outgoing:{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
            if rejected.insert(id, now.saturating_add(60_000), now) {
                eprintln!("everett connect relay: local outgoing record is unreadable; retained and skipped until repaired");
            }
            continue;
        };
        let now = milliseconds();
        let own = out.envelope.owner == keys.device.owner
            && out.envelope.from_device == keys.device.device_id
            && out.envelope.sender_fingerprint == keys.device.fingerprint()
            && out.bound_origin() == Some(client.origin());
        let activity = if own && out.posted && out.state != State::Replied {
            let end = out.envelope.created_at.saturating_add(OUTGOING_ACTIVITY_MS);
            out.envelope.created_at..end.min(out.envelope.expires_at)
        } else {
            0..0
        };
        busy |= activity.contains(&now);
        if own
            && ((!out.posted && out.envelope.expires_at > now)
                || (out.posted && out.reply_pending.is_some()))
        {
            busy = true;
            let pin = if let Some(direct) = &out.direct {
                Ok((direct.device.clone(), direct.grant_id.clone()))
            } else if out.envelope.recipient_owner == keys.device.owner && out.envelope.grant_id.is_none() {
                active_same_owner_device(client, &keys.device.owner, &out.envelope.to_device).await.map(|(device, _)| (device, None))
            } else {
                paired(&out.peer, &keys.device.owner).map(|pin| (pin.device, pin.grant_id))
            };
            let (device, grant_id) = match pin {
                Ok(pin) => pin,
                Err(error) => {
                    if denied(&error) { check_own_identity(client, keys).await?; }
                    continue;
                }
            };
            if device.fingerprint() != out.envelope.recipient_fingerprint
                || device.owner != out.envelope.recipient_owner
                || grant_id != out.envelope.grant_id
            {
                continue;
            }
            let outcome = async {
                if !out.posted {
                    post(client, &path, &out).await?;
                }
                observe_reply(client, keys, &path).await
            }
            .await;
            if let Err(error) = outcome {
                if denied(&error) {
                    check_own_identity(client, keys).await?;
                }
            }
        } else if let Some(version) =
            version.filter(|before| FileVersion::read(&path).ok().as_ref() == Some(before))
        {
            cache.outgoing.insert(
                path,
                SettledOutgoing {
                    version,
                    activity,
                    unposted_expires_at: (own && !out.posted).then_some(out.envelope.expires_at),
                },
            );
        }
    }
    Ok(busy)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingPage {
    #[serde(deserialize_with = "crypto::timestamp")]
    server_now: i64,
    envelopes: Vec<PendingRow>,
    is_done: bool,
    continue_cursor: String,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InboxBinding {
    address: String,
    harness: String,
    session: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attestation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inbox: Option<InboxBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sender_device: Option<Device>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingRow {
    envelope: Envelope,
    #[serde(default)]
    #[allow(dead_code)]
    trust: Option<String>,
    #[serde(default)]
    inbox: Option<InboxBinding>,
    #[serde(default)]
    sender_device: Option<Device>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Staged {
    envelope: Envelope,
    #[serde(default, skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::adapters::hermes::deserialize_stored_installation")]
    installation: Option<Installation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inbox: Option<InboxBinding>,
    #[serde(default, rename = "senderDevice", skip_serializing_if = "Option::is_none")]
    sender_device: Option<Device>,
}

impl Staged {
    fn new(envelope: &Envelope, attestation: &Attestation, relay_origin: &str) -> Self {
        Self {
            envelope: envelope.clone(),
            installation: None,
            relay_origin: Some(relay_origin.to_string()),
            inbox: attestation.inbox.clone(),
            sender_device: attestation.sender_device.clone(),
        }
    }

    fn attestation(&self) -> Attestation {
        Attestation {
            inbox: self.inbox.clone(),
            sender_device: self.sender_device.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StagedFile {
    Row(Box<Staged>),
    Bare(Box<Envelope>),
}

pub(crate) fn origin_message_id(origin: &str, unscoped_id: &str) -> String {
    let digest = Sha256::digest(json!([origin, unscoped_id]).to_string());
    format!("relay-{digest:x}")
}

fn stage_path(ingress: &Path, origin: &str, envelope: &Envelope) -> PathBuf {
    let id = origin_message_id(origin, &local_message_id(envelope));
    ingress.join(format!("{id}.json"))
}

fn read_staged(path: &Path) -> Result<Staged> {
    let record = queue::read_retry_record(path)
        .map_err(bad)?
        .ok_or_else(|| bad("staged record disappeared"))?;
    Ok(match record {
        StagedFile::Row(row) => *row,
        StagedFile::Bare(envelope) => Staged {
            envelope: *envelope,
            installation: None,
            relay_origin: None,
            inbox: None,
            sender_device: None,
        },
    })
}

/// False means transient uncertainty, not revoked auth. Callers retain staging.
async fn check_own_identity(client: &mut RelayClient, keys: &Keys) -> Result<bool> {
    match query(client, "relay:whoami", json!({})).await {
        Ok(identity)
            if identity["owner"] == keys.device.owner
                && identity["deviceId"] == keys.device.device_id =>
        {
            Ok(true)
        }
        Ok(_) => Err(bad("verified backend identity changed")),
        Err(error) if denied(&error) => Err(error),
        Err(_) => Ok(false),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StageOutcome {
    Settled,
    Refused,
    Deferred,
    Dormant(DormantHermes),
}

fn stage_refusal(result: Result<()>) -> StageOutcome {
    match result {
        Ok(()) => StageOutcome::Refused,
        Err(error) => {
            eprintln!("everett connect relay: staged row deferred: {}", error.message);
            StageOutcome::Deferred
        }
    }
}

async fn publish_staged(
    client: &mut RelayClient,
    keys: &Keys,
    path: &Path,
    staged: &Staged,
) -> Result<StageOutcome> {
    if staged.relay_origin.as_deref() != Some(client.origin()) {
        return Ok(StageOutcome::Deferred);
    }
    let envelope = &staged.envelope;
    let attestation = staged.attestation();
    // The private durable ingress inbox is not visible to hooks/MCP until this mutation
    // reauthorizes BOTH agents, membership, current key bundles, grant and TTL.
    // A prior committed delivery can recover after envelope TTL: the authoritative
    // observation rejects an expired QUEUED attempt but permits already delivered data.
    // We still authenticate every bound field before asking that authorization barrier.
    // Verify the signed lifetime without relying on the current local clock.
    let validation_at = envelope.created_at;
    let installation = staged.installation.as_ref();
    let source = IngressSource::Staged(installation);
    match import_at_origin(keys, envelope, &attestation, validation_at, false, Some(client.origin()), source) {
        Ok(ImportCheck::Ready(_)) => {}
        Ok(ImportCheck::Dormant(reason)) => return Ok(StageOutcome::Dormant(reason)),
        Err(error) => {
            eprintln!("everett connect relay: staged row not published: {}", error.message);
            if !matches!(error.code, INBOX_UNAVAILABLE | 5 | 6) {
                return Ok(stage_refusal(crate::storage::retire(path)));
            }
            return Ok(StageOutcome::Deferred);
        }
    }
    if let Err(error) = signed_observation(
        client,
        keys,
        &envelope.owner,
        &envelope.message_id,
        "delivered",
    )
    .await
    {
        if denied(&error.error)
            && check_own_identity(client, keys).await?
            && definitive_row_rejection(&error, envelope.owner != envelope.recipient_owner)
        {
            return Ok(stage_refusal(crate::storage::retire(path)));
        }
        return Ok(StageOutcome::Deferred);
    }
    match finish_staged(keys, path, staged) {
        Err(error) => {
            eprintln!("everett connect relay: staged row deferred: {}", error.message);
            Ok(StageOutcome::Deferred)
        }
        Ok(result) => Ok(result),
    }
}

fn definitive_row_rejection(error: &RelayRequestError, cross_owner: bool) -> bool {
    let Some((403, code)) = &error.rejection else {
        return false;
    };
    match code.as_str() {
        // Older backends could report recipient expiry after committing on the sender.
        "message_expired" => !cross_owner,
        "delivery_never_committed" => cross_owner,
        // An unavailable device may belong to either party. Sign-in alone does not settle the row.
        "message_not_for_agent" | "inbox_not_allowed" | "device_key_changed" | "invalid_parent_lineage" => true,
        _ => false,
    }
}

fn denied(error: &EverettError) -> bool {
    error.message.starts_with("Cloudflare relay denied")
}

fn finish_staged(keys: &Keys, path: &Path, staged: &Staged) -> Result<StageOutcome> {
    let envelope = &staged.envelope;
    let source = IngressSource::Staged(staged.installation.as_ref());
    match import_at_origin(keys, envelope, &staged.attestation(), envelope.created_at, true, staged.relay_origin.as_deref(), source)? {
        ImportCheck::Dormant(reason) => Ok(StageOutcome::Dormant(reason)),
        ImportCheck::Ready(_) => {
            crate::storage::retire(path)?;
            Ok(StageOutcome::Settled)
        }
    }
}

#[derive(Default)]
struct DormantIngress {
    entries: HashMap<PathBuf, (DormantHermes, Option<PendingDormantEnvelope>)>,
    generation_retry: Option<(tokio::time::Instant, Duration)>,
}

struct PendingDormantEnvelope {
    signature: String,
    expires_at: i64,
}

impl DormantIngress {
    fn park(&mut self, path: PathBuf, reason: DormantHermes, pending: Option<&Envelope>) {
        eprintln!("everett connect relay: dormant Hermes ingress: {}", reason.message());
        let pending = pending.map(|envelope| PendingDormantEnvelope {
            signature: envelope.signature.clone(),
            expires_at: envelope.expires_at,
        });
        if matches!(reason, DormantHermes::Waiting { .. }) {
            self.generation_retry = None;
        }
        self.entries.insert(path, (reason, pending));
    }

    fn contains_pending(&self, path: &Path, envelope: &Envelope) -> bool {
        self.entries.get(path).and_then(|(_, pending)| pending.as_ref())
            .is_some_and(|pending| pending.signature == envelope.signature)
    }

    fn reconsider(&mut self, now: i64, tick: tokio::time::Instant) -> bool {
        self.entries.retain(|_, (_, pending)| {
            pending.as_ref().is_none_or(|pending| pending.expires_at > now)
        });
        if self.generation_retry.is_some_and(|(at, _)| tick < at) {
            return false;
        }

        let mut ready = false;
        let mut waiting = false;
        let mut candidates = HashMap::new();
        let mut verified = HashMap::new();
        self.entries.retain(|_, (reason, _)| {
            let DormantHermes::Waiting { session, generation } = reason else { return true };
            // Scan only Hermes while its generation is absent. Check all owner
            // sources once per session when a matching generation returns.
            let candidate = candidates.entry(session.clone()).or_insert_with(|| {
                crate::adapters::hermes::inbox_profile(session).ok().flatten()
                    .and_then(|profile| profile.existing_installation())
            });
            if candidate.as_ref().is_some_and(|candidate| generation.matches(session, candidate))
                && verified.entry(session.clone()).or_insert_with(|| verified_hermes_generation(session))
                    .as_ref().is_some_and(|current| generation.matches(session, current))
            {
                ready = true;
                return false;
            }
            waiting = true;
            true
        });
        let previous_retry = self.generation_retry.filter(|_| !ready);
        self.generation_retry = waiting.then(|| {
            let delay = previous_retry.map_or(Duration::from_secs(5), |(_, delay)| {
                (delay * 2).min(Duration::from_secs(300))
            });
            (tick + delay, delay)
        });
        ready
    }
}

#[derive(Default)]
struct ReceiveActivity {
    #[cfg(test)]
    staged: bool,
    published: bool,
}

#[allow(clippy::too_many_arguments)]
async fn receive(
    client: &mut RelayClient,
    keys: &Keys,
    ingress: &Path,
    rejected: &mut RejectedCache,
    retry: &mut bool,
    recover_stages: bool,
    dormant: &mut DormantIngress,
) -> Result<ReceiveActivity> {
    let mut activity = ReceiveActivity::default();
    if recover_stages {
        match queue::json_paths(ingress) {
            Ok(paths) => {
                for path in paths {
                    if dormant.entries.contains_key(&path) {
                        continue;
                    }
                    let staged = match read_staged(&path) {
                        Ok(staged) => staged,
                        Err(error) => {
                            *retry = true;
                            eprintln!(
                                "everett connect relay: cannot read staged row; retry deferred: {}",
                                error.message
                            );
                            continue;
                        }
                    };
                    if staged.envelope.recipient_owner == keys.device.owner
                        && staged.envelope.to_device == keys.device.device_id
                    {
                        match staged.relay_origin.as_deref() {
                            // An unbound or foreign stage cannot recover with this client.
                            None => {
                                eprintln!("everett connect relay: retained legacy stage without a verified relay origin");
                                continue;
                            }
                            Some(origin) if origin != client.origin() => continue,
                            Some(_) => {}
                        }
                        // The stage may be visible after a failed post-rename directory sync.
                        #[cfg(unix)]
                        if crate::storage::sync_published_parent(&path).is_err()
                        {
                            *retry = true;
                            continue;
                        }
                        match publish_staged(client, keys, &path, &staged).await? {
                            StageOutcome::Settled => activity.published = true,
                            StageOutcome::Refused => {}
                            StageOutcome::Deferred => *retry = true,
                            StageOutcome::Dormant(reason) => dormant.park(path, reason, None),
                        }
                    }
                }
            }
            Err(error) => {
                *retry = true;
                eprintln!("everett connect relay: cannot list staged rows; retry deferred: {error}");
            }
        }
    }
    let mut cursor: Option<String> = None;
    let mut cursors = std::collections::HashSet::new();
    loop {
        let page: PendingPage = serde_json::from_value(
            query(
                client,
                "relay:pending",
                json!({"deviceId":keys.device.device_id,"cursor":cursor}),
            )
            .await?,
        )
        .map_err(bad)?;
        if page.envelopes.len() > 256 {
            return Err(bad("pending page exceeds envelope limit"));
        }
        for row in page.envelopes {
            let envelope = row.envelope;
            let path = stage_path(ingress, client.origin(), &envelope);
            if dormant.entries.get(&path).is_some_and(|(_, pending)| pending.is_none())
                || dormant.contains_pending(&path, &envelope)
            {
                continue;
            }
            match path.symlink_metadata() {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => {
                    // A retained stage can already have a committed delivery observation.
                    // Leave it in place and honor its recovery backoff.
                    *retry = true;
                    continue;
                }
                Err(error) => {
                    *retry = true;
                    eprintln!("everett connect relay: cannot check staged row; retry deferred: {error}");
                    continue;
                }
            }
            let attestation = Attestation {
                inbox: row.inbox,
                sender_device: row.sender_device,
            };
            let installation = match import_at_origin(keys, &envelope, &attestation, page.server_now, false, Some(client.origin()), IngressSource::Pending) {
                Ok(ImportCheck::Ready(installation)) => installation,
                Ok(ImportCheck::Dormant(reason)) => {
                    dormant.park(path, reason, Some(&envelope));
                    continue;
                }
                Err(error) => {
                    // Temporary inbox and network failures can recover without a new hint.
                    if matches!(error.code, INBOX_UNAVAILABLE | 5 | 6) {
                        *retry = true;
                        eprintln!("everett connect relay: inbox row deferred: {}", error.message);
                    } else if rejected.insert(local_message_id(&envelope), envelope.expires_at, page.server_now) {
                        eprintln!("everett connect relay: refusing inbox row: {}", error.message);
                    }
                    continue;
                }
            };
            dormant.entries.remove(&path);
            let mut staged = Staged::new(&envelope, &attestation, client.origin());
            staged.installation = installation;
            if let Err(error) = write(&path, &staged) {
                *retry = true;
                eprintln!(
                    "everett connect relay: cannot save staged row; retry deferred: {}",
                    error.message
                );
                continue;
            }
            #[cfg(test)]
            { activity.staged = true; }
            match publish_staged(client, keys, &path, &staged).await? {
                StageOutcome::Settled => activity.published = true,
                StageOutcome::Refused => {}
                StageOutcome::Deferred => *retry = true,
                StageOutcome::Dormant(reason) => dormant.park(path, reason, None),
            }
        }
        if page.is_done {
            break;
        }
        if page.continue_cursor.is_empty()
            || cursor.as_ref() == Some(&page.continue_cursor)
            || !cursors.insert(page.continue_cursor.clone())
            || cursors.len() > 256
        {
            return Err(bad("pending cursor did not advance within bounds"));
        }
        cursor = Some(page.continue_cursor);
    }
    Ok(activity)
}

struct PollSchedule {
    idle_delay: Duration,
    next_poll: tokio::time::Instant,
}

impl PollSchedule {
    fn new(now: tokio::time::Instant) -> Self {
        Self { idle_delay: Duration::from_secs(5), next_poll: now }
    }

    fn is_due(&self, now: tokio::time::Instant) -> bool {
        now >= self.next_poll
    }

    fn complete(&mut self, now: tokio::time::Instant, busy: bool) {
        if busy {
            self.idle_delay = Duration::from_secs(5);
        }
        self.next_poll = now + self.idle_delay;
        if !busy {
            self.idle_delay = (self.idle_delay * 2).min(Duration::from_secs(60));
        }
    }

    fn activity(&mut self, now: tokio::time::Instant) {
        self.idle_delay = Duration::from_secs(5);
        self.next_poll = self.next_poll.min(now + self.idle_delay);
    }
}

fn note_receiver_webhook(outcome: Result<crate::receiver_webhook::Outcome>) {
    match outcome {
        Ok(outcome) => {
            for line in outcome.logs {
                eprintln!("everett connect relay: {line}");
            }
        }
        Err(error) => {
            eprintln!("everett connect relay: receiver webhook not posted: {}", error.message);
        }
    }
}

async fn poll_receiver_webhook(client: &mut RelayClient, keys: &Keys) -> Result<()> {
    match crate::receiver_webhook::retry_due() {
        Ok(true) => {
            if !check_own_identity(client, keys).await? {
                return Err(EverettError::new(6, "relay: authorization uncertain; webhook retry deferred"));
            }
            note_receiver_webhook(crate::receiver_webhook::poll());
        }
        Ok(false) => {}
        Err(error) => note_receiver_webhook(Err(error)),
    }
    Ok(())
}

async fn run_native(
    mut client: RelayClient,
    keys: &Keys,
    ingress: &Path,
    register: &Value,
    replaced: Option<&crate::update::Replaced>,
) -> Result<Value> {
    let mode = crate::config::get("relay.transport", Some("EVERETT_RELAY_TRANSPORT"), "push");
    if !matches!(mode.as_str(), "push" | "poll") { return Err(bad("relay.transport must be push or explicit legacy poll")); }
    let push = mode == "push";
    eprintln!(
        "everett connect relay: Cloudflare {}; receiver wake and webhook follow the local owner policy",
        if push { "push notifications; no idle inbox polling" } else { "explicit legacy polling; recurring request cost" }
    );
    let mut rejected = RejectedCache::new();
    let mut reconciliation = ReconcileCache::default();
    let mut delay = 5;
    let mut polling = PollSchedule::new(tokio::time::Instant::now());
    let mut last_update_check = tokio::time::Instant::now();
    let mut registered = false;
    let mut notices: Option<notifications::Listener> = None;
    let mut consumed = 0u64;
    let mut receiver_wakes = ReceiverWakeDrain::default();
    // Retained encrypted stages retry with backoff (5s doubling to 300s) so a
    // persistently undeliverable row cannot reintroduce steady idle requests.
    let mut retry_delay = Duration::from_secs(5);
    let mut dormant = DormantIngress::default();
    let mut retry_at = queue::json_paths(ingress)
        .map_or(true, |paths| !paths.is_empty())
        .then(tokio::time::Instant::now);
    loop {
        let result: Result<()> = async {
            if !registered {
                mutation(&mut client, "relay:register", register.clone()).await?;
                registered = true;
                if push { notices = Some(notifications::Listener::start(native_credential()?)); }
            }
            let generation = if let Some(listener) = &mut notices {
                listener.validate()?;
                match listener.state() {
                    notifications::State::Ready(epoch) if epoch != consumed => Some(epoch),
                    notifications::State::Stopped(code, message) => return Err(EverettError::new(code, message)),
                    _ => None,
                }
            } else { None };
            let now = tokio::time::Instant::now();
            if dormant.reconsider(milliseconds(), now) {
                retry_at = Some(now);
            }
            let retry_due = retry_at.is_some_and(|at| now >= at);
            if generation.is_some() || retry_due || (!push && polling.is_due(now)) {
                let mut deferred = false;
                let received = receive(&mut client, keys, ingress, &mut rejected, &mut deferred, retry_due, &mut dormant).await;
                // A push hint or a regular poll must not postpone scheduled recovery.
                if deferred && (retry_due || retry_at.is_none()) {
                    retry_at = Some(tokio::time::Instant::now() + retry_delay);
                    retry_delay = (retry_delay * 2).min(Duration::from_secs(300));
                } else if retry_due && received.is_ok() {
                    retry_delay = Duration::from_secs(5);
                    retry_at = None;
                }
                polling.complete(tokio::time::Instant::now(), received?.published);
                if let Some(epoch) = generation { consumed = epoch; }
            }
            if reconcile(&mut client, keys, &mut rejected, &mut reconciliation).await? && !push {
                polling.activity(tokio::time::Instant::now());
            }
            if let Err(error) = drain_receiver_wakes(keys, &mut receiver_wakes) {
                if error.code == 130 {
                    return Err(error);
                }
                eprintln!("everett connect relay: receiver wake deferred: {}", error.message);
            }
            poll_receiver_webhook(&mut client, keys).await?;
            Ok(())
        }
        .await;
        match result {
            Ok(_) => {
                delay = 5;
            }
            Err(error) if denied(&error) || !matches!(error.code, 5 | 6) => return Err(error),
            Err(error) => {
                polling = PollSchedule::new(tokio::time::Instant::now());
                consumed = 0;
                eprintln!(
                    "everett connect relay: {}; retrying in {delay}s; encrypted staging kept",
                    error.message
                );
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
                continue;
            }
        }
        if let Some(listener) = &mut notices {
            tokio::select! {
                _ = listener.changed() => {},
                _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            }
        } else { tokio::time::sleep(Duration::from_secs(delay)).await; }
        // Nothing is in flight here, so this is the safe place to change versions.
        if replaced.is_some_and(crate::update::Replaced::happened) {
            return Err(EverettError::new(RESTART, "Everett was updated; restarting the receiver"));
        }
        if last_update_check.elapsed() >= Duration::from_secs(3600) {
            last_update_check = tokio::time::Instant::now();
            crate::update::start_if_due();
        }
    }
}

/// Internal: the receiver loop stopped so `run` can continue as the updated binary.
const RESTART: i32 = -291;

pub fn run() -> Result<Value> {
    let owner = relay_account()?.owner;
    let keys = verified_keys(&owner)?;
    let register = register_args(&keys.device);
    let _guard = daemon_lock()?;
    let _lease = receiver::Lease::start(&root(), &owner, &keys.device.device_id)?;
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress)?;
    crate::update::start_if_due();
    let replaced = crate::update::Replaced::watch();
    // A credential can change independently of the device. The next daemon reauthorizes its stages.
    let result = tokio::runtime::Runtime::new().map_err(bad)?.block_on(async {
        let client = client(&owner).await?;
        run_native(client, &keys, &ingress, &register, replaced.as_ref()).await
    });
    if let (Err(error), Some(replaced)) = (&result, &replaced) {
        if error.code == RESTART {
            eprintln!("everett connect relay: {}", error.message);
            drop((_guard, _lease));
            return Err(replaced.restart());
        }
    }
    result
}

#[cfg(test)]
mod tests;
