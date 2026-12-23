use super::*;
use crate::receiver_wake;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;

const FIXTURE_ORIGIN: &str = "https://relay.example";

fn has_stage(keys: &Keys, ingress: &Path, dormant: &DormantIngress) -> bool {
    crate::paths::glob(ingress, "*.json").iter().any(|path| {
        !dormant.entries.contains_key(path) && read_staged(path).is_ok_and(|staged| {
            staged.envelope.recipient_owner == keys.device.owner
                && staged.envelope.to_device == keys.device.device_id
                && staged.relay_origin.as_deref() == Some(FIXTURE_ORIGIN)
        })
    })
}

static NATIVE_DEVICES: Mutex<Vec<Device>> = Mutex::new(vec![]);
static NATIVE_SCRIPT: Mutex<std::collections::VecDeque<(&'static str, std::result::Result<Value, &'static str>)>> =
    Mutex::new(std::collections::VecDeque::new());
static NATIVE_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(vec![]);
static NATIVE_DEVICE_CALLS: Mutex<Vec<String>> = Mutex::new(vec![]);
static NATIVE_DENY_DEVICE_RECHECK: Mutex<Vec<&'static str>> = Mutex::new(vec![]);
static ON_NATIVE_DEVICE_RECHECK: Mutex<Option<fn()>> = Mutex::new(None);

static BEFORE_NATIVE_CLIENT_BINDING: Mutex<Option<fn()>> = Mutex::new(None);

pub(super) fn before_native_client_binding() {
    if let Some(callback) = *BEFORE_NATIVE_CLIENT_BINDING.lock().unwrap() {
        callback();
    }
}

fn configure(keys: &Keys, devices: Vec<Device>) {
    *NATIVE_DEVICES.lock().unwrap() = devices;
    NATIVE_SCRIPT.lock().unwrap().clear();
    NATIVE_CALLS.lock().unwrap().clear();
    NATIVE_DEVICE_CALLS.lock().unwrap().clear();
    NATIVE_DENY_DEVICE_RECHECK.lock().unwrap().clear();
    *ON_NATIVE_DEVICE_RECHECK.lock().unwrap() = None;
    *BEFORE_NATIVE_CLIENT_BINDING.lock().unwrap() = None;
    crate::storage::private_dir(crate::cloudflare_auth::credential_path().parent().unwrap()).unwrap();
    write(&crate::cloudflare_auth::credential_path(), &json!({
        "issuer":FIXTURE_ORIGIN, "agent_id":keys.device.device_id,
        "owner":keys.device.owner, "device_name":"fixture",
        "token":format!("evt_{}", "a".repeat(64)), "expires_at":u64::MAX
    })).unwrap();
}

static RECEIVER_ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn idle_poll_schedule_caps_at_sixty_seconds_and_resets_after_activity() {
    let mut now = tokio::time::Instant::now();
    let mut polling = PollSchedule::new(now);
    assert!(polling.is_due(now));
    for seconds in [5, 10, 20, 40, 60, 60] {
        polling.complete(now, false);
        assert!(!polling.is_due(now + Duration::from_secs(seconds - 1)));
        now += Duration::from_secs(seconds);
        assert!(polling.is_due(now));
    }
    polling.complete(now, true);
    assert!(!polling.is_due(now + Duration::from_secs(4)));
    now += Duration::from_secs(5);
    assert!(polling.is_due(now));
    polling.complete(now, false);
    now += Duration::from_secs(5);
    assert!(polling.is_due(now));
    polling.complete(now, false);
    assert!(!polling.is_due(now + Duration::from_secs(9)));
    assert!(polling.is_due(now + Duration::from_secs(10)));
}

#[test]
fn local_activity_brings_idle_poll_forward_without_postponing_a_due_poll() {
    let mut now = tokio::time::Instant::now();
    let mut polling = PollSchedule::new(now);
    for seconds in [5, 10, 20, 40] {
        polling.complete(now, false);
        now += Duration::from_secs(seconds);
    }
    polling.complete(now, false);
    polling.activity(now + Duration::from_secs(5));
    assert!(!polling.is_due(now + Duration::from_secs(9)));
    assert!(polling.is_due(now + Duration::from_secs(10)));
    polling.activity(now + Duration::from_secs(10));
    assert!(polling.is_due(now + Duration::from_secs(10)));
    let restarted = PollSchedule::new(now);
    assert!(restarted.is_due(now));
}

thread_local! {
    pub(super) static RELAY_NOW_MS: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
    static RECEIVER_INBOX_READS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static AFTER_RECEIVER_INBOX_READ: std::cell::Cell<Option<fn(&receiver_wake::Job)>> = const { std::cell::Cell::new(None) };
    static AFTER_RECEIVER_ATTACHMENT_TRANSITION: std::cell::Cell<Option<fn(&receiver_wake::Job)>> = const { std::cell::Cell::new(None) };
}

pub(super) fn observe_receiver_inbox_read(job: &receiver_wake::Job) {
    RECEIVER_INBOX_READS.with_borrow_mut(|reads| reads.push(job.imported.local_id.clone()));
    if let Some(after_read) = AFTER_RECEIVER_INBOX_READ.get() {
        after_read(job);
    }
}

pub(super) fn observe_receiver_attachment_transition(job: &receiver_wake::Job) {
    if let Some(after_transition) = AFTER_RECEIVER_ATTACHMENT_TRANSITION.take() {
        after_transition(job);
    }
}

#[cfg(unix)]
#[test]
fn stage_retirement_fsync_failure_restores_private_ciphertext_for_retry() {
    verify_stage_retirement_recovers_after_sync_failure();
}

#[cfg(unix)]
#[test]
fn stage_unlink_fsync_failure_restores_private_ciphertext_for_retry() {
    verify_stage_retirement_recovers_after_sync_failure();
}

#[cfg(unix)]
fn verify_stage_retirement_recovers_after_sync_failure() {
    let (a, b) = devices();
    let envelope = a
        .seal(&b.device, "synthetic", &payload(1), 1000, TTL, None, None)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ingress = dir.path().join("new/relay/ingress");
    crate::storage::private_dir(&ingress).unwrap();
    for child in [
        dir.path().join("new"),
        dir.path().join("new/relay"),
        ingress.clone(),
    ] {
        assert_eq!(
            fs::metadata(child).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let path = ingress.join("encrypted.json");
    write(&path, &envelope).unwrap();
    crate::storage::FAIL_RETIRE_SYNC.with(|f| f.set(true));
    assert!(crate::storage::retire(&path).is_err());
    assert!(path.exists());
    let recovered: Envelope = read(&path).unwrap();
    assert_eq!(recovered, envelope);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let stored = fs::read_to_string(&path).unwrap();
    assert!(!stored.contains("private message"));
    crate::storage::retire(&path).unwrap();
    assert!(!path.exists());
}

fn devices() -> (Keys, Keys) {
    let owner = json!(["https://issuer.example/", "org", "org-a"]).to_string();
    (
        Keys::new(owner.clone(), "agent-a".into(), [1; 32], [2; 32]),
        Keys::new(owner, "agent-b".into(), [3; 32], [4; 32]),
    )
}

fn payload(hops: i64) -> Payload {
    Payload::Inbox {
        session: "recipient".into(),
        harness: "codex".into(),
        text: "private message 日本語".into(),
        from: "sender".into(),
        from_harness: "claude".into(),
        from_card: String::new(),
        reply_to: String::new(),
        hops,
        external_untrusted: false,
        recipient_generation: None,
    }
}

#[test]
fn device_labels_are_advisory_duplicate_safe_and_legacy_compatible() {
    let (a, b) = devices();
    let bundles = json!([a.device, b.device]);
    let before = bundles.clone();
    let labels = json!({"labels":{"agent-a":"same name","agent-b":"same name"}});
    let text = format_device_names(bundles.clone(), Some(labels), &a.device.owner).unwrap();
    assert_eq!(text.matches("\"same name\"").count(), 2);
    assert!(text.contains("agent-a") && text.contains("agent-b"));
    assert!(text.contains(&a.device.fingerprint()) && text.contains(&b.device.fingerprint()));
    assert_eq!(before, bundles);
    let legacy = format_device_names(bundles.clone(), None, &a.device.owner).unwrap();
    assert!(legacy.contains("Names unavailable") && legacy.contains("(unnamed)"));
    let malformed = format_device_names(
        bundles.clone(),
        Some(json!({"labels": false})),
        &a.device.owner,
    )
    .unwrap();
    assert!(malformed.contains("Names unavailable"));
    let partial = format_device_names(
        bundles.clone(),
        Some(json!({"labels":{"agent-a":"new name"}})),
        &a.device.owner,
    )
    .unwrap();
    assert!(partial.contains("new name") && partial.contains("(unnamed)"));
    let hostile = format_device_names(
        bundles.clone(),
        Some(json!({"labels":{"agent-a":"\x1b[31m"}})),
        &a.device.owner,
    )
    .unwrap();
    assert!(!hostile.contains('\x1b'));
    assert!(format_device_names(bundles.clone(), None, "other owner").is_err());
    let mut tampered = bundles;
    tampered[0]["deviceId"] = json!("forged");
    assert!(format_device_names(tampered, None, &a.device.owner).is_err());
}

#[test]
fn encrypted_round_trip_and_ciphertext_only() {
    let (a, b) = devices();
    let p = payload(1);
    let e = a.seal(&b.device, "key", &p, 1000, TTL, None, None).unwrap();
    assert_eq!(b.open(&a.device, &e, 1001).unwrap(), p);
    let stored = serde_json::to_string(&e).unwrap();
    assert!(!stored.contains("private message"));
    assert!(!stored.contains("codex"));
}

#[test]
fn ciphertext_signature_routing_and_aead_tampering_rejected() {
    let (a, b) = devices();
    let original = a
        .seal(&b.device, "key", &payload(1), 1000, TTL, None, None)
        .unwrap();
    let mut e = original.clone();
    e.ciphertext.replace_range(
        0..2,
        if e.ciphertext.starts_with("00") {
            "01"
        } else {
            "00"
        },
    );
    assert!(b.open(&a.device, &e, 1001).is_err());
    e.signature = a.sign(&e.signed_bytes());
    assert!(b
        .open(&a.device, &e, 1001)
        .unwrap_err()
        .message
        .contains("authentication"));
    let value = serde_json::to_value(&original).unwrap();
    for (field, replacement) in [
        ("owner", json!("wrong-org")),
        ("recipientOwner", json!("wrong-org")),
        ("grantId", json!("other-grant")),
        ("fromDevice", json!("other")),
        ("toDevice", json!("other")),
        ("messageId", json!("other")),
        ("idempotencyKey", json!("other")),
        ("hop", json!(2)),
        ("parent", json!({"owner":"other","messageId":"other"})),
        ("createdAt", json!(999)),
        ("expiresAt", json!(3601001)),
        ("senderFingerprint", json!("00".repeat(32))),
        ("recipientFingerprint", json!("00".repeat(32))),
        ("ephemeralKey", json!("00".repeat(32))),
        ("nonce", json!("00".repeat(12))),
    ] {
        let mut tampered = value.clone();
        tampered[field] = replacement;
        let e: Envelope = serde_json::from_value(tampered).unwrap();
        assert!(b.open(&a.device, &e, 1001).is_err(), "{field}");
    }
}

#[test]
fn wrong_org_missing_grant_changed_keys_ttl_and_hops_rejected() {
    let (a, b) = devices();
    let other = Keys::new(
        json!(["https://issuer.example/", "org", "org-b"]).to_string(),
        "agent-b".into(),
        [3; 32],
        [4; 32],
    );
    assert!(a
        .seal(&other.device, "key", &payload(1), 1000, TTL, None, None)
        .is_err());
    assert!(a
        .seal(
            &b.device,
            "key",
            &payload(1),
            1000,
            TTL,
            Some("grant".into()),
            None
        )
        .is_err());
    let e = a
        .seal(&b.device, "key", &payload(1), 1000, TTL, None, None)
        .unwrap();
    assert!(other.open(&a.device, &e, 1001).is_err());
    assert!(a.open(&a.device, &e, 1001).is_err());
    assert!(b.open(&a.device, &e, e.expires_at).is_err());
    let rotated = Keys::new(
        a.device.owner.clone(),
        a.device.device_id.clone(),
        [9; 32],
        [10; 32],
    );
    assert!(b.open(&rotated.device, &e, 1001).is_err());
    assert!(a
        .seal(&b.device, "key", &payload(65), 1000, TTL, None, None)
        .is_err());
    let parent = Some(Parent {
        owner: b.device.owner.clone(),
        message_id: "previous".into(),
    });
    let e = a
        .seal(&b.device, "key", &payload(2), 1000, TTL, None, parent)
        .unwrap();
    assert_eq!(b.open(&a.device, &e, 1001).unwrap(), payload(2));
    let mut too_big = payload(1);
    if let Payload::Inbox { text, .. } = &mut too_big {
        *text = "x".repeat(peer::BODY_CAP + 1);
    }
    assert!(a
        .seal(&b.device, "key", &too_big, 1000, TTL, None, None)
        .is_err());
}

#[test]
fn javascript_v2_encryption_signatures_rotation_and_observation_match() {
    let wire: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/relay-wire.json")).unwrap();
    let device: Device = serde_json::from_value(wire["device"].clone()).unwrap();
    let recipient: Device = serde_json::from_value(wire["recipient"].clone()).unwrap();
    let a = Keys::new(
        device.owner.clone(),
        device.device_id.clone(),
        [1; 32],
        [2; 32],
    );
    let b = Keys::new(
        recipient.owner.clone(),
        recipient.device_id.clone(),
        [3; 32],
        [4; 32],
    );
    assert_eq!(device, a.device);
    assert_eq!(recipient, b.device);
    assert_eq!(
        String::from_utf8(device.signed_bytes()).unwrap(),
        wire["deviceSignedUtf8"]
    );
    assert_eq!(device.fingerprint(), wire["fingerprint"]);
    let e: Envelope = serde_json::from_value(wire["envelope"].clone()).unwrap();
    assert_eq!(String::from_utf8(e.aad()).unwrap(), wire["aadUtf8"]);
    assert_eq!(
        String::from_utf8(e.signed_bytes()).unwrap(),
        wire["envelopeSignedUtf8"]
    );
    assert_eq!(a.sign(&e.signed_bytes()), e.signature);
    assert_eq!(
        String::from_utf8(b.open_bytes(&device, &e, 1001).unwrap()).unwrap(),
        wire["plaintextUtf8"]
    );
    assert_eq!(
        b.sign(wire["observationSignedUtf8"].as_str().unwrap().as_bytes()),
        wire["observation"]["signature"]
    );
    assert_eq!(
        a.sign(wire["rotationSignedUtf8"].as_str().unwrap().as_bytes()),
        wire["rotation"]["signature"]
    );
    let round_trip = serde_json::to_value(&e).unwrap();
    let decoded: Envelope = serde_json::from_value(round_trip).unwrap();
    assert_eq!(e, decoded);
    assert_eq!(e.signed_bytes(), decoded.signed_bytes());
}

#[test]
fn per_agent_key_paths_and_exact_idempotent_ciphertext_retry() {
    let (a, b) = devices();
    assert_ne!(
        key_path(&a.device.owner, &a.device.device_id),
        key_path(&b.device.owner, &b.device.device_id)
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retry.json");
    let pin = Paired {
        device: b.device.clone(),
        deployment: "https://relay.example".into(),
        grant_id: None,
    };
    let out = Outgoing {
        reply_intent: None,
        peer: "peer".into(),
        envelope: a
            .seal(&b.device, "key", &payload(1), 1000, TTL, None, None)
            .unwrap(),
        digest: "digest".into(),
        session: "sender".into(),
        harness: "claude".into(),
        sender_installation: None,
        posted: false,
        relay_origin: Some(FIXTURE_ORIGIN.into()),
        direct: None,
        posted_at: None,
        replied_at: None,
        relay_evidence: None,
        state: State::Queued,
        reply_pending: None,
    };
    write(&path, &out).unwrap();
    assert_eq!(
        reuse_outgoing(&path, "digest", &a, &pin, None)
            .unwrap()
            .unwrap()
            .envelope,
        out.envelope
    );
    assert!(reuse_outgoing(&path, "different-body", &a, &pin, None).is_err());
    let rotated = Keys::new(
        a.device.owner.clone(),
        a.device.device_id.clone(),
        [9; 32],
        [10; 32],
    );
    assert!(reuse_outgoing(&path, "digest", &rotated, &pin, None).is_err());
    let mut legacy = Outgoing { relay_origin: None, ..out.clone() };
    write(&path, &legacy).unwrap();
    let error = reuse_outgoing(&path, "digest", &a, &pin, None).err().unwrap();
    assert!(error.message.contains("no verified relay origin"));
    legacy.direct = Some(pin.clone());
    write(&path, &legacy).unwrap();
    assert_eq!(reuse_outgoing(&path, "digest", &a, &pin, None).unwrap().unwrap().envelope, out.envelope);
    let mut changed = pin;
    changed.deployment = "https://second-relay.example".into();
    assert!(reuse_outgoing(&path, "digest", &a, &changed, None).is_err());
    changed.grant_id = Some("changed-grant".into());
    assert!(reuse_outgoing(&path, "digest", &a, &changed, None).is_err());
}

#[test]
fn denied_agent_or_grant_observation_drops_cached_staging_before_publication() {
    if !crate::test_support::isolated("relay::tests::denied_agent_or_grant_observation_drops_cached_staging_before_publication") {
        return;
    }
    let (_home, recipient, path, _) = publication_fixture();
    let staged = read_staged(&path).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    for (reason, code) in [
        ("Cloudflare relay denied: revoked agent", "message_not_for_agent"),
        ("Cloudflare relay denied: revoked grant", "inbox_not_allowed"),
        ("Cloudflare relay denied: changed key", "device_key_changed"),
        ("Cloudflare relay denied: wrong org", "invalid_parent_lineage"),
    ] {
        write(&path, &staged).unwrap();
        let mut client = TestClient::fake(vec![
            ("relay:observe", Err(reason)),
            ("relay:whoami", Ok(json!({"owner":recipient.device.owner,"deviceId":recipient.device.device_id}))),
        ]);
        client.observation_rejection = Some((403, code));
        assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &path)).unwrap(), StageOutcome::Refused);
        assert!(!path.exists(), "{reason} must retire the cached encrypted row");
        assert!(inbox::read("recipient").is_empty());
    }
    write(&path, &staged).unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Err("Cloudflare mutation timed out"))]);
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &path)).unwrap(), StageOutcome::Deferred);
    assert!(path.exists(), "an uncertain commit keeps the encrypted row");
    assert!(inbox::read("recipient").is_empty());
}

#[test]
fn empty_filtered_page_still_carries_cursor_and_requires_pagination() {
    let page: PendingPage = serde_json::from_value(
        json!({"serverNow":1000.0,"envelopes":[],"isDone":false,"continueCursor":"next-page"}),
    )
    .unwrap();
    assert!(!page.is_done);
    assert_eq!(page.continue_cursor, "next-page");
}

#[test]
fn unsafe_wire_numbers_are_rejected() {
    let wire: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/relay-wire.json")).unwrap();
    for field in ["createdAt", "expiresAt", "hop"] {
        for invalid in [json!(1.5), json!(9007199254740992_f64)] {
            let mut value = wire["envelope"].clone();
            value[field] = invalid;
            assert!(serde_json::from_value::<Envelope>(value).is_err());
        }
    }
}

#[test]
fn exact_device_query_recovers_a_committed_rotation_without_directory_scanning() {
    let (old, _) = devices();
    let new = Keys::new(
        old.device.owner.clone(),
        old.device.device_id.clone(),
        [9; 32],
        [10; 32],
    );
    let mut client = TestClient::fake(vec![("relay:device", Ok(json!(new.device.clone())))]);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let recovered = rt
        .block_on(commit_rotation(
            &mut client,
            &old,
            &new,
            "synthetic rotation",
        ))
        .unwrap();
    assert_eq!(recovered["fingerprint"], json!(new.device.fingerprint()));
    assert_eq!(
        client.calls.len(),
        1,
        "committed staged keys must not rotate again"
    );
    assert_eq!(client.calls[0].0, "relay:device");
    assert_eq!(
        client.calls[0].1,
        json!({"deviceId":old.device.device_id.clone()})
    );

    let mut client = TestClient::fake(vec![
        ("relay:device", Ok(json!(old.device.clone()))),
        ("relay:rotate", Ok(json!({"rotated":true}))),
    ]);
    assert_eq!(
        rt.block_on(commit_rotation(
            &mut client,
            &old,
            &new,
            "synthetic rotation"
        ))
        .unwrap()["rotated"],
        true
    );
    assert_eq!(client.calls[1].0, "relay:rotate");
    assert!(client.calls.iter().all(|(name, _)| name != "relay:devices"));
}

#[test]
fn staged_rotation_keeps_old_primary_on_errors_and_promotes_committed_stage() {
    let (old, _) = devices();
    let new = Keys::new(
        old.device.owner.clone(),
        old.device.device_id.clone(),
        [9; 32],
        [10; 32],
    );
    let old_private = PrivateKeys {
        signing: hex::encode([1; 32]),
        encryption: hex::encode([2; 32]),
    };
    let staged = PrivateKeys {
        signing: hex::encode([9; 32]),
        encryption: hex::encode([10; 32]),
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.json");
    let stage = path.with_extension("rotation");
    write(&path, &old_private).unwrap();

    for failure in ["lost response", "unknown registered key bundle"] {
        let result: Result<()> =
            staged_rotation(&path, &stage, || staged.clone(), |_| Err(bad(failure)));
        assert!(result.is_err());
        assert_eq!(
            read::<PrivateKeys>(&path).unwrap().signing,
            old_private.signing
        );
        assert_eq!(read::<PrivateKeys>(&stage).unwrap().signing, staged.signing);
    }

    let mut client = TestClient::fake(vec![("relay:device", Ok(json!(new.device.clone())))]);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (device, response) = staged_rotation(
        &path,
        &stage,
        || panic!("a saved stage must be reused"),
        |private| {
            let recovered = Keys::new(
                old.device.owner.clone(),
                old.device.device_id.clone(),
                crypto::decode(&private.signing)?,
                crypto::decode(&private.encryption)?,
            );
            let response = rt.block_on(commit_rotation(
                &mut client,
                &old,
                &recovered,
                "synthetic rotation",
            ))?;
            Ok((recovered.device, response))
        },
    )
    .unwrap();
    assert_eq!(device, new.device);
    assert_eq!(response["fingerprint"], new.device.fingerprint());
    assert_eq!(read::<PrivateKeys>(&path).unwrap().signing, staged.signing);
    assert!(!stage.exists());
    assert_eq!(
        client.calls.len(),
        1,
        "committed stage must not rotate again"
    );
    assert_eq!(client.calls[0].0, "relay:device");
}

#[test]
fn rejected_cache_is_bounded_and_expires_duplicate_suppression() {
    let mut rejected = RejectedCache::new();
    assert!(rejected.insert("long-lived".into(), i64::MAX, 1));
    assert!(!rejected.insert("long-lived".into(), i64::MAX, 2));
    // Reinsert one short-lived row thousands of times behind a live entry. The
    // old queue implementation accumulated stale versions without bound here.
    for now in 1..=(REJECTED_CACHE_CAP as i64 * 3) {
        assert!(rejected.insert("short-lived".into(), now, now));
        assert!(rejected.entries.len() <= REJECTED_CACHE_CAP);
    }
    rejected.prune(REJECTED_CACHE_CAP as i64 * 3);
    assert_eq!(rejected.entries.len(), 1);
    assert!(rejected.entries.contains_key("long-lived"));
    for i in 0..(REJECTED_CACHE_CAP + 8) {
        assert!(rejected.insert(format!("id-{i}"), i64::MAX, 2));
    }
    assert!(rejected.entries.len() <= REJECTED_CACHE_CAP);
    rejected.prune(i64::MAX);
    assert!(rejected.entries.is_empty());
    assert!(
        rejected.insert("duplicate".into(), 200, 101),
        "expired IDs must log again"
    );
}

pub(super) struct TestClient {
    origin: String,
    native: Option<crate::cloudflare_auth::Credential>,
    responses: std::collections::VecDeque<(&'static str, std::result::Result<Value, &'static str>)>,
    calls: Vec<(String, Value)>,
    before_response: Option<fn(&str)>,
    on_request: Option<Box<TestRelayRequest>>,
    observation_rejection: Option<(u16, &'static str)>,
}

type TestRelayRequest = dyn FnMut(&str, &Value) + Send;

impl TestClient {
    fn fake(responses: Vec<(&'static str, std::result::Result<Value, &'static str>)>) -> Self {
        Self { origin: FIXTURE_ORIGIN.into(), native: None, responses: responses.into(), calls: vec![], before_response: None, on_request: None, observation_rejection: None }
    }

    pub fn native(stored: crate::cloudflare_auth::Credential, origin: String) -> Self {
        Self { native: Some(stored), origin, ..Self::fake(vec![]) }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub async fn call(&mut self, name: &str, value: Value) -> std::result::Result<Value, RelayRequestError> {
        if let Some(stored) = &self.native {
            if stored.relay_origin()? != self.origin {
                return Err(EverettError::new(1, "Cloudflare relay denied: relay origin changed; restart the relay").into());
            }
            if name == "relay:whoami" {
                return Ok(json!({"owner":stored.owner,"deviceId":stored.agent_id}));
            }
            if name == "relay:device" {
                let device = value["deviceId"].as_str().unwrap();
                let mut calls = NATIVE_DEVICE_CALLS.lock().unwrap();
                let recheck = calls.iter().any(|id| id == device);
                calls.push(device.into());
                drop(calls);
                if recheck && NATIVE_DENY_DEVICE_RECHECK.lock().unwrap().contains(&device) {
                    return Err(EverettError::new(1, "Cloudflare relay denied device (HTTP 403)").into());
                }
                if recheck {
                    let on_recheck = ON_NATIVE_DEVICE_RECHECK.lock().unwrap().take();
                    if let Some(on_recheck) = on_recheck {
                        on_recheck();
                    }
                }
                if self.origin() == "https://alternate-relay.example" {
                    let device = NATIVE_DEVICES.lock().unwrap().iter()
                        .find(|device| value["deviceId"] == device.device_id).cloned().unwrap();
                    let alternate = Keys::new(device.owner, device.device_id, [51; 32], [52; 32]);
                    return Ok(json!(alternate.device));
                }
                let scripted = NATIVE_SCRIPT
                    .lock()
                    .unwrap()
                    .front()
                    .is_some_and(|(next, _)| *next == name);
                if !scripted {
                    let device = json!(NATIVE_DEVICES.lock().unwrap().iter().find(|d| value["deviceId"] == d.device_id));
                    return Ok(device);
                }
            }
            let (expected, result) = NATIVE_SCRIPT
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected native fixture request: {name}"));
            assert_eq!(name, expected);
            NATIVE_CALLS.lock().unwrap().push((name.to_string(), value));
            return result.map_err(|e| EverettError::new(1, e).into());
        }
        if let Some(callback) = self.before_response.take() {
            callback(name);
        }
        if let Some(callback) = &mut self.on_request {
            callback(name, &value);
        }
        let (expected, result) = self.responses.pop_front().expect("unexpected relay request");
        assert_eq!(name, expected);
        self.calls.push((name.to_string(), value));
        result.map_err(|e| RelayRequestError {
            error: EverettError::new(1, e),
            rejection: if name == "relay:observe" {
                self.observation_rejection.map(|(status, code)| (status, code.into()))
            } else {
                None
            },
        })
    }
}

async fn publish_fixture(client: &mut TestClient, keys: &Keys, path: &Path) -> Result<StageOutcome> {
    let stage = read_staged(path)?;
    publish_staged(client, keys, path, &stage).await
}

fn queued_webhook_retry(keys: &Keys) -> PathBuf {
    crate::storage::private_dir(&root()).unwrap();
    let bearer = root().join("webhook-test.key");
    crate::storage::save(&bearer, b"synthetic-webhook-test-key").unwrap();
    write(&root().join("receiver-webhook.json"), &json!({
        "version":1,"enabled":true,"activated_at":1,"rules":[{
            "id":"retry-rule","owner":keys.device.owner,"recipient_device":keys.device.device_id,
            "session":"ext-webhook-test","harness":"grok-bot","cooldown_seconds":30,
            "url":"https://webhook-test.invalid/routine","bearer_file":bearer
        }]
    })).unwrap();
    let ledger = root().join("receiver-webhook/ledger.json");
    crate::storage::private_dir(ledger.parent().unwrap()).unwrap();
    let last = milliseconds() / 1000 - 31;
    write(&ledger, &json!({"version":1,"rules":{"retry-rule":last},"messages":{
        "retry-message":{"rule_id":"retry-rule","session":"ext-webhook-test","harness":"grok-bot",
            "state":"pending","attempts":1,"at":last}
    }})).unwrap();
    ledger
}

#[test]
fn due_webhook_retry_requires_authorization_during_an_idle_poll_gap() {
    if !crate::test_support::isolated("relay::tests::due_webhook_retry_requires_authorization_during_an_idle_poll_gap") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    let ledger = queued_webhook_retry(&b);
    let before = fs::read(&ledger).unwrap();
    let _capture = crate::receiver_webhook::testing_begin(200);
    let now = tokio::time::Instant::now();
    let mut polling = PollSchedule::new(now);
    polling.complete(now, false);
    assert!(!polling.is_due(now + Duration::from_secs(1)));
    let mut denied = TestClient::fake(vec![("relay:whoami", Err("Cloudflare relay denied: revoked receiver"))]);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let error = rt.block_on(poll_receiver_webhook(&mut denied, &b)).unwrap_err();
    assert!(super::denied(&error));
    assert_eq!(denied.calls.len(), 1);
    assert!(crate::receiver_webhook::testing_posts().is_empty());
    assert_eq!(fs::read(&ledger).unwrap(), before);
    let mut changed = TestClient::fake(vec![("relay:whoami", Ok(json!({"owner":"another-owner","deviceId":b.device.device_id})))]);
    let error = rt.block_on(poll_receiver_webhook(&mut changed, &b)).unwrap_err();
    assert_eq!(error.code, 2);
    assert!(crate::receiver_webhook::testing_posts().is_empty());
    assert_eq!(fs::read(ledger).unwrap(), before);
}

#[test]
fn webhook_maintenance_defers_uncertain_auth_without_spending_attempts() {
    if !crate::test_support::isolated("relay::tests::webhook_maintenance_defers_uncertain_auth_without_spending_attempts") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    let ledger = queued_webhook_retry(&b);
    let _capture = crate::receiver_webhook::testing_begin(200);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut saved: Value = read(&ledger).unwrap();
    saved["rules"]["retry-rule"] = json!(milliseconds() / 1000);
    write(&ledger, &saved).unwrap();
    let mut quiet = TestClient::fake(vec![]);
    rt.block_on(poll_receiver_webhook(&mut quiet, &b)).unwrap();
    assert!(quiet.calls.is_empty());
    assert!(crate::receiver_webhook::testing_posts().is_empty());
    let ledger = queued_webhook_retry(&b);
    let before = fs::read(&ledger).unwrap();
    let mut uncertain = TestClient::fake(vec![("relay:whoami", Err("network"))]);
    let error = rt.block_on(poll_receiver_webhook(&mut uncertain, &b)).unwrap_err();
    assert_eq!(error.code, 6);
    assert!(!super::denied(&error));
    assert_eq!(fs::read(&ledger).unwrap(), before);
    assert!(crate::receiver_webhook::testing_posts().is_empty());
    let mut recovered = TestClient::fake(vec![("relay:whoami", Ok(json!({"owner":b.device.owner,"deviceId":b.device.device_id})))]);
    rt.block_on(poll_receiver_webhook(&mut recovered, &b)).unwrap();
    assert_eq!(crate::receiver_webhook::testing_posts().len(), 1);
    let saved: Value = read(&ledger).unwrap();
    assert_eq!(saved["messages"]["retry-message"]["state"], "posted");
    assert_eq!(saved["messages"]["retry-message"]["attempts"], 2);
    rt.block_on(poll_receiver_webhook(&mut quiet, &b)).unwrap();
    assert!(quiet.calls.is_empty());
    assert_eq!(crate::receiver_webhook::testing_posts().len(), 1);
}

#[test]
fn webhook_metadata_errors_remain_nonfatal_and_do_not_authenticate() {
    if !crate::test_support::isolated("relay::tests::webhook_metadata_errors_remain_nonfatal_and_do_not_authenticate") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    let _capture = crate::receiver_webhook::testing_begin(200);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![]);
    let ledger = queued_webhook_retry(&b);
    crate::storage::save(&ledger, b"{").unwrap();
    rt.block_on(poll_receiver_webhook(&mut client, &b)).unwrap();
    queued_webhook_retry(&b);
    crate::storage::save(&root().join("receiver-webhook.json"), b"{").unwrap();
    rt.block_on(poll_receiver_webhook(&mut client, &b)).unwrap();
    let ledger = queued_webhook_retry(&b);
    let before = fs::read(&ledger).unwrap();
    fs::remove_file(root().join("webhook-test.key")).unwrap();
    rt.block_on(poll_receiver_webhook(&mut client, &b)).unwrap();
    assert_eq!(fs::read(ledger).unwrap(), before);
    assert!(client.calls.is_empty());
    assert!(crate::receiver_webhook::testing_posts().is_empty());
}

#[test]
fn webhook_retry_reloads_after_authorization_without_holding_the_ledger_lock() {
    if !crate::test_support::isolated("relay::tests::webhook_retry_reloads_after_authorization_without_holding_the_ledger_lock") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    let ledger = queued_webhook_retry(&b);
    let _capture = crate::receiver_webhook::testing_begin(200);
    fn consume_retry(name: &str) {
        assert_eq!(name, "relay:whoami");
        let directory = root().join("receiver-webhook");
        let lock = fs::OpenOptions::new().read(true).write(true).open(directory.join("ledger.lock")).unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).expect("ledger lock held while awaiting authorization");
        let path = directory.join("ledger.json");
        let mut saved: Value = read(&path).unwrap();
        saved["messages"]["retry-message"]["state"] = json!("posted");
        saved["messages"]["retry-message"]["attempts"] = json!(2);
        write(&path, &saved).unwrap();
    }
    let mut client = TestClient::fake(vec![("relay:whoami", Ok(json!({"owner":b.device.owner,"deviceId":b.device.device_id})))]);
    client.before_response = Some(consume_retry);
    tokio::runtime::Runtime::new().unwrap().block_on(poll_receiver_webhook(&mut client, &b)).unwrap();
    assert_eq!(client.calls.len(), 1);
    assert!(crate::receiver_webhook::testing_posts().is_empty());
    let saved: Value = read(&ledger).unwrap();
    assert_eq!(saved["messages"]["retry-message"]["state"], "posted");
    assert_eq!(saved["messages"]["retry-message"]["attempts"], 2);
}

#[test]
fn polling_activity_counts_only_successful_ingress_publication() {
    if crate::test_support::isolated("relay::tests::polling_activity_counts_only_successful_ingress_publication") {
        verify_polling_activity_during_ingress_recovery();
    }
}

#[test]
fn polling_activity_ignores_rejected_rows_and_keeps_uncertain_ingress_active() {
    if crate::test_support::isolated(
        "relay::tests::polling_activity_ignores_rejected_rows_and_keeps_uncertain_ingress_active",
    ) {
        verify_polling_activity_during_ingress_recovery();
    }
}

fn verify_polling_activity_during_ingress_recovery() {
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_NOTIFY", "none");
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let transcript = home.path().join(".codex/sessions/2026/10/12/recipient.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(transcript, include_str!("../../tests/fixtures/codex.jsonl").replace("x-1", "recipient")).unwrap();
    let now = milliseconds();
    let envelope = a.seal(&b.device, "polling-activity", &payload(1), now, TTL, None, None).unwrap();
    let mut invalid = envelope.clone();
    invalid.signature = "00".repeat(64);
    let page = |rows: Vec<Envelope>, done: bool| json!({
        "serverNow":now, "envelopes":rows.into_iter().map(|envelope| json!({"envelope":envelope})).collect::<Vec<_>>(),
        "isDone":done, "continueCursor":"next"
    });
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut rejected = RejectedCache::new();
    let mut invalid_client = TestClient::fake(vec![("relay:pending", Ok(page(vec![invalid], true)))]);
    let mut deferred = false;
    assert!(!rt.block_on(receive(&mut invalid_client, &b, &ingress, &mut rejected, &mut deferred, true, &mut DormantIngress::default())).unwrap().published);
    assert!(!deferred, "a forged signature is permanent, not a transient retry");
    let mut uncertain = TestClient::fake(vec![
        ("relay:pending", Ok(page(vec![], false))),
        ("relay:pending", Ok(page(vec![envelope.clone()], true))),
        ("relay:observe", Err("network")),
    ]);
    let mut dormant = DormantIngress::default();
    let activity = rt.block_on(receive(
        &mut uncertain, &b, &ingress, &mut rejected, &mut deferred, true, &mut dormant,
    )).unwrap();
    assert!(activity.staged, "new uncertain ingress is durable activity");
    assert!(!activity.published, "an uncertain delivery cannot reset the publication poll cadence");
    assert!(deferred, "uncertain delivery needs a scheduled recovery");
    let path = stage_path(&ingress, FIXTURE_ORIGIN, &envelope);
    assert!(path.exists() && has_stage(&b, &ingress, &dormant));
    assert!(inbox::read("recipient").is_empty());
    let mut early_poll = TestClient::fake(vec![("relay:pending", Ok(page(vec![envelope], true)))]);
    let mut still_deferred = false;
    assert!(!rt.block_on(receive(&mut early_poll, &b, &ingress, &mut rejected, &mut still_deferred, false, &mut DormantIngress::default())).unwrap().published);
    assert!(still_deferred);
    assert!(path.exists());
    let mut recovered = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:pending", Ok(page(vec![], true))),
    ]);
    assert!(rt.block_on(receive(&mut recovered, &b, &ingress, &mut rejected, &mut false, true, &mut DormantIngress::default())).unwrap().published);
    assert!(!path.exists());
    assert_eq!(inbox::read("recipient").len(), 1);
    let mut idle = TestClient::fake(vec![("relay:pending", Ok(page(vec![], true)))]);
    assert!(!rt.block_on(receive(&mut idle, &b, &ingress, &mut rejected, &mut false, true, &mut DormantIngress::default())).unwrap().published);
}

#[test]
fn daemon_recovers_local_publication_failures_without_restarting() {
    if !crate::test_support::isolated(
        "relay::tests::daemon_recovers_local_publication_failures_without_restarting",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    std::env::set_var("EVERETT_RELAY_TRANSPORT", "poll");
    std::env::set_var("EVERETT_NOTIFY", "none");

    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    initialize().unwrap();
    let now = milliseconds();
    let wake_session = "38cab978-79c0-4f42-9aee-5c30d8aa6e4c";
    let fixtures = [
        ("inbox-failure", "codex"),
        (wake_session, "claude"),
        ("retirement-failure", "codex"),
        ("independent-row", "codex"),
    ];
    let envelopes = fixtures.map(|(session, harness)| {
        let Payload::Inbox {
            text,
            from,
            from_harness,
            from_card,
            reply_to,
            hops,
            external_untrusted,
            ..
        } = payload(1)
        else {
            unreachable!()
        };
        a.seal(
            &b.device,
            session,
            &Payload::Inbox {
                session: session.into(),
                harness: harness.into(),
                text,
                from,
                from_harness,
                from_card,
                reply_to,
                hops,
                external_untrusted,
                recipient_generation: None,
            },
            now,
            TTL,
            None,
            None,
        )
        .unwrap()
    });
    let transcript_dir = home.path().join(".codex/sessions/2026/10/12");
    fs::create_dir_all(&transcript_dir).unwrap();
    for (session, harness) in fixtures {
        if harness == "codex" {
            fs::write(
                transcript_dir.join(format!("{session}.jsonl")),
                include_str!("../../tests/fixtures/codex.jsonl").replace("x-1", session),
            )
            .unwrap();
        }
    }
    let cwd = fs::canonicalize(home.path()).unwrap();
    write(
        &root().join("receiver-wake.json"),
        &json!({"version":1,"enabled":true,"allow":[{"session_id":wake_session,"cwd":cwd,"sender_device_id":a.device.device_id}]}),
    ).unwrap();
    let inbox_obstruction = inbox::path("inbox-failure").unwrap();
    crate::storage::private_dir(inbox_obstruction.parent().unwrap()).unwrap();
    fs::create_dir(&inbox_obstruction).unwrap();
    let ledger_obstruction = root().join("receiver-wake/jobs");
    crate::storage::private_dir(ledger_obstruction.parent().unwrap()).unwrap();
    fs::write(&ledger_obstruction, "not a directory").unwrap();

    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let stage_paths = envelopes
        .each_ref()
        .map(|row| stage_path(&ingress, FIXTURE_ORIGIN, row));
    #[cfg(windows)]
    let retirement_obstruction = stage_paths[2].with_extension("json.retired");
    #[cfg(windows)]
    fs::create_dir(&retirement_obstruction).unwrap();

    let mut retained = stage_paths[..3].to_vec();
    retained.sort();
    let mut script = vec![
        ("relay:register", Ok(json!({}))),
        (
            "relay:pending",
            Ok(pending_page(
                envelopes
                    .iter()
                    .map(|row| json!({"envelope":row}))
                    .collect(),
                now,
            )),
        ),
    ];
    script.extend((0..4).map(|_| ("relay:observe", Ok(json!({})))));
    script.extend((0..3).map(|_| ("relay:observe", Ok(json!({})))));
    script.extend([
        ("relay:pending", Ok(pending_page(vec![], now))),
        (
            "relay:pending",
            Err("Cloudflare relay denied: end daemon fixture"),
        ),
    ]);
    let mut client = TestClient::fake(script);
    let retire_id = envelopes[2].message_id.clone();
    let mut observations = 0;
    let mut first_attempt_at = None;
    client.on_request = Some(Box::new(move |name, args| {
        if name != "relay:observe" {
            return;
        }
        observations += 1;
        if observations == 1 {
            first_attempt_at = Some(tokio::time::Instant::now());
        }
        #[cfg(unix)]
        if observations == 3 {
            assert_eq!(args["messageId"], retire_id);
            crate::storage::FAIL_RETIRE_SYNC.set(true);
        }
        #[cfg(windows)]
        let _ = (&retire_id, args);
        if observations == 5 {
            assert!(first_attempt_at.unwrap().elapsed() >= Duration::from_secs(5));
            assert_eq!(crate::paths::glob(&ingress, "*.json"), retained);
            assert_eq!(inbox::read("independent-row").len(), 1);
            assert!(inbox::read("inbox-failure").is_empty());
            assert_eq!(inbox::read(wake_session).len(), 1);
            assert_eq!(inbox::read("retirement-failure").len(), 1);
            fs::remove_dir(&inbox_obstruction).unwrap();
            fs::remove_file(&ledger_obstruction).unwrap();
            #[cfg(windows)]
            fs::remove_dir(&retirement_obstruction).unwrap();
        }
    }));
    let ingress = root().join("ingress");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let error = rt
        .block_on(run_native(client, &b, &ingress, &json!({}), None))
        .unwrap_err();
    assert_eq!(error.message, "Cloudflare relay denied: end daemon fixture");
    assert!(crate::paths::glob(&ingress, "*.json").is_empty());
    for (session, _) in fixtures {
        assert_eq!(inbox::read(session).len(), 1, "{session}");
    }
    assert_eq!(receiver_wake::pending(&root(), now).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn recovery_requires_stage_directory_sync_before_observing_delivery() {
    if !crate::test_support::isolated(
        "relay::tests::recovery_requires_stage_directory_sync_before_observing_delivery",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_NOTIFY", "none");
    let (a, b) = cross_org_devices();
    configure(&b, vec![]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let now = milliseconds();
    let envelope = a
        .seal(&b.device, "stage-sync", &payload(1), now, TTL, Some(grant()), None)
        .unwrap();
    let stage = stage_path(&ingress, FIXTURE_ORIGIN, &envelope);
    let row = json!({
        "envelope": envelope,
        "inbox": {"address":"codex@nuc.10461", "harness":"codex", "session":"recipient"},
        "senderDevice": a.device,
    });
    let mut first = TestClient::fake(vec![("relay:pending", Ok(pending_page(vec![row], now)))]);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut rejected = RejectedCache::new();
    let mut retry = false;
    crate::storage::FAIL_SAVE_SYNC.set(true);
    rt.block_on(receive(&mut first, &b, &ingress, &mut rejected, &mut retry, true, &mut DormantIngress::default())).unwrap();
    assert!(retry && stage.exists(), "the failed sync follows a visible rename");

    let mut blocked = TestClient::fake(vec![("relay:pending", Ok(pending_page(vec![], now)))]);
    blocked.on_request = Some(Box::new(|name, _| {
        assert_ne!(name, "relay:observe", "delivery was acknowledged with an unsynced stage");
    }));
    retry = false;
    crate::storage::FAIL_SAVE_SYNC.set(true);
    rt.block_on(receive(&mut blocked, &b, &ingress, &mut rejected, &mut retry, true, &mut DormantIngress::default())).unwrap();
    assert!(retry && stage.exists());
    assert!(inbox::read("recipient").is_empty());

    let mut ready = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:pending", Ok(pending_page(vec![], now))),
    ]);
    retry = false;
    rt.block_on(receive(&mut ready, &b, &ingress, &mut rejected, &mut retry, true, &mut DormantIngress::default())).unwrap();
    assert!(!retry && !stage.exists());
    assert_eq!(inbox::read("recipient").len(), 1);
}

#[test]
fn recovery_retains_accepted_stage_while_recipient_transcript_is_unavailable() {
    if !crate::test_support::isolated(
        "relay::tests::recovery_retains_accepted_stage_while_recipient_transcript_is_unavailable",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    std::env::set_var("EVERETT_NOTIFY", "none");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let transcript = home.path().join(".codex/sessions/2026/10/12/recipient.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(
        &transcript,
        include_str!("../../tests/fixtures/codex.jsonl").replace("x-1", "recipient"),
    )
    .unwrap();
    let target = inbox::path("recipient").unwrap();
    crate::storage::private_dir(target.parent().unwrap()).unwrap();
    fs::create_dir(&target).unwrap();

    let now = milliseconds();
    let envelope = a
        .seal(&b.device, "unavailable-recipient", &payload(1), now, TTL, None, None)
        .unwrap();
    let stage = stage_path(&ingress, FIXTURE_ORIGIN, &envelope);
    let mut first = TestClient::fake(vec![
        ("relay:pending", Ok(pending_page(vec![json!({"envelope":envelope})], now))),
        ("relay:observe", Ok(json!({}))),
    ]);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut rejected = RejectedCache::new();
    let mut retry = false;
    rt.block_on(receive(&mut first, &b, &ingress, &mut rejected, &mut retry, true, &mut DormantIngress::default())).unwrap();
    assert!(first.responses.is_empty(), "the backend must have accepted delivery");
    assert!(retry && stage.exists() && inbox::read("recipient").is_empty());

    let moved = home.path().join("recipient-inaccessible.jsonl");
    fs::rename(&transcript, &moved).unwrap();
    fs::remove_dir(&target).unwrap();
    retry = false;
    let mut blocked = TestClient::fake(vec![("relay:pending", Ok(pending_page(vec![], now)))]);
    rt.block_on(receive(&mut blocked, &b, &ingress, &mut rejected, &mut retry, true, &mut DormantIngress::default())).unwrap();
    assert!(stage.exists(), "an undiscoverable recipient lost its accepted encrypted stage");
    assert!(retry && inbox::read("recipient").is_empty());

    fs::rename(&moved, &transcript).unwrap();
    retry = false;
    let mut ready = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:pending", Ok(pending_page(vec![], now))),
    ]);
    rt.block_on(receive(&mut ready, &b, &ingress, &mut rejected, &mut retry, true, &mut DormantIngress::default())).unwrap();
    assert!(!retry && !stage.exists());
    assert_eq!(inbox::pending("recipient", None).len(), 1);
}

#[test]
fn staged_retry_repairs_a_short_inbox_append_before_retirement() {
    if !crate::test_support::isolated(
        "relay::tests::staged_retry_repairs_a_short_inbox_append_before_retirement",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    std::env::set_var("EVERETT_NOTIFY", "none");

    let (a, b) = cross_org_devices();
    configure(&b, vec![]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let mut payload = payload(1);
    if let Payload::Inbox { text, .. } = &mut payload {
        *text = "short append fixture".into();
    }
    let envelope = a
        .seal(
            &b.device,
            "short-inbox-append",
            &payload,
            milliseconds(),
            TTL,
            Some(grant()),
            None,
        )
        .unwrap();
    let stage = stage_path(&ingress, FIXTURE_ORIGIN, &envelope);
    let attestation = Attestation {
        inbox: Some(InboxBinding {
            address: "codex@nuc.10461".into(),
            harness: "codex".into(),
            session: "recipient".into(),
        }),
        sender_device: Some(a.device.clone()),
    };
    write(
        &stage,
        &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN),
    )
    .unwrap();
    let earlier = inbox::post(
        "recipient",
        "earlier row",
        "",
        "message",
        "",
        0,
        "",
        "",
        None,
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    inbox::SHORT_APPEND_AT.set(Some(13));
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(
        rt.block_on(publish_fixture(
            &mut client,
            &b,
            &stage))
        .unwrap(),
        StageOutcome::Deferred,
    );
    assert!(client.responses.is_empty());
    assert!(stage.exists());
    let target = inbox::path("recipient").unwrap();
    assert!(!fs::read(&target).unwrap().ends_with(b"\n"));
    assert_eq!(inbox::read("recipient"), std::slice::from_ref(&earlier));

    let policy = crate::access::default_path();
    crate::storage::save_durable(&policy, b"incomplete policy").unwrap();
    let mut unavailable = TestClient::fake(vec![]);
    assert_eq!(
        rt.block_on(publish_fixture(&mut unavailable, &b, &stage)).unwrap(),
        StageOutcome::Deferred,
    );
    assert!(stage.exists(), "unreadable access policy must retain the accepted stage");
    assert!(unavailable.calls.is_empty());
    fs::remove_file(policy).unwrap();

    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    rt.block_on(publish_fixture(
        &mut client,
        &b,
        &stage))
    .unwrap();
    assert!(!stage.exists());
    let rows = inbox::read_inbox("recipient", true).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], earlier);
    assert_eq!(rows[1]["relay_message_id"], envelope.message_id);

    // A torn UTF-8 tail can also follow a previously delivered row. Recovery
    // rediscovers that row, repairs the suffix, and does not append it again.
    write(
        &stage,
        &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN),
    )
    .unwrap();
    let mut corrupt = fs::read(&target).unwrap();
    corrupt.extend_from_slice(b"{\"text\":\"\xe6");
    crate::storage::save_durable(&target, &corrupt).unwrap();
    assert_eq!(inbox::pending("recipient", None), rows, "a torn tail hid complete pending rows");
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(
        rt.block_on(publish_fixture(
            &mut client,
            &b,
            &stage))
        .unwrap(),
        StageOutcome::Settled,
    );
    assert!(!stage.exists());
    assert_eq!(inbox::read_inbox("recipient", true).unwrap(), rows);

    let mut legacy = fs::read(&target).unwrap();
    assert_eq!(legacy.pop(), Some(b'\n'));
    crate::storage::save_durable(&target, &legacy).unwrap();
    inbox::post("recipient", "next row", "", "message", "", 0, "", "", None).unwrap();
    let with_next = inbox::read_inbox("recipient", true).unwrap();
    assert_eq!(&with_next[..2], rows);
    assert_eq!(with_next[2]["text"], "next row");
}

#[test]
fn staged_publication_checks_the_intended_inbox() {
    if !crate::test_support::isolated("relay::tests::staged_publication_checks_the_intended_inbox") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (sender, recipient) = cross_org_devices();
    configure(&recipient, vec![]);
    let now = milliseconds();
    let envelope = sender
        .seal(&recipient.device, "intended-inbox", &payload(1), now, TTL, Some(grant()), None)
        .unwrap();
    let local_id = origin_message_id(FIXTURE_ORIGIN, &local_message_id(&envelope));
    let digest = format!("{:x}", Sha256::digest(envelope.signed_bytes()));
    let attestation = Attestation {
        inbox: Some(InboxBinding {
            address: "codex@nuc.10461".into(),
            harness: "codex".into(),
            session: "recipient".into(),
        }),
        sender_device: Some(sender.device.clone()),
    };
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let stage = ingress.join(format!("{local_id}.json"));
    write(&stage, &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN)).unwrap();
    inbox::post(
        "sibling", "sibling row", "", "message", "", 0, "", "",
        Some(serde_json::from_value(json!({"id":local_id,"relay_digest":digest})).unwrap()),
    ).unwrap();
    inbox::post("recipient", "unrelated row", "", "message", "", 0, "", "", None).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(
        rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(),
        StageOutcome::Settled,
    );
    let rows = inbox::pending("recipient", None);
    assert!(rows.iter().any(|row| row["id"] == local_id && row["relay_digest"] == digest),
        "the stage settled without the intended inbox row");
    assert!(!stage.exists());
}

#[cfg(windows)]
#[test]
fn reconciliation_recovers_legacy_group_owned_outgoing() {
    if !crate::test_support::isolated(
        "relay::tests::reconciliation_recovers_legacy_group_owned_outgoing",
    ) {
        return;
    }
    if !crate::storage::legacy_owner_fixture_capable() {
        eprintln!("Administrators is not owner-capable in this token; skipping legacy outgoing fixture");
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_HOME", home.path());
    let dir = root().join("outgoing");
    crate::storage::private_dir(&dir).unwrap();
    let (sender, recipient) = devices();

    let mut paths = Vec::new();
    for (key, posted, shared) in [
        ("a-unposted", false, false),
        ("b-reply", true, false),
        ("c-shared", false, true),
    ] {
        let envelope = sender
            .seal(&recipient.device, key, &payload(1), milliseconds(), TTL, None, None)
            .unwrap();
        let id = envelope.message_id.clone();
        let out = Outgoing {
            sender_installation: None,
            reply_intent: None,
            peer: "id:agent-b".into(),
            envelope,
            digest: "fixture".into(),
            session: "sender".into(),
            harness: "claude".into(),
            posted,
            relay_origin: Some(FIXTURE_ORIGIN.into()),
            direct: None,
            posted_at: None,
            replied_at: None,
            relay_evidence: None,
            state: State::Queued,
            reply_pending: (!shared).then(|| Parent {
                owner: recipient.device.owner.clone(),
                message_id: format!("parent-{key}"),
            }),
        };
        let path = dir.join(format!("{key}.json"));
        let bytes = serde_json::to_vec(&out).unwrap();
        crate::storage::write_legacy_outgoing_fixture(&path, &bytes, shared);
        assert!(!crate::storage::path_is_private(&path), "fixture must have a group owner");
        paths.push((path, id, bytes, shared));
    }

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut client = TestClient::fake(vec![
        ("relay:device", Ok(json!(recipient.device))),
        ("relay:enqueue", Ok(json!({}))),
        ("relay:observe", Ok(json!({}))),
        ("relay:device", Ok(json!(recipient.device))),
        ("relay:observe", Ok(json!({}))),
    ]);
    let mut rejected = RejectedCache::new();
    let mut cache = ReconcileCache::default();
    assert!(rt.block_on(reconcile(&mut client, &sender, &mut rejected, &mut cache)).unwrap());
    assert!(client.responses.is_empty());
    assert_eq!(client.calls[1].1["envelope"]["messageId"], paths[0].1);
    assert_eq!(client.calls[2].1["messageId"], "parent-a-unposted");
    assert_eq!(client.calls[2].1["state"], "replied");
    assert_eq!(client.calls[4].1["messageId"], "parent-b-reply");
    assert_eq!(client.calls[4].1["state"], "replied");

    for (path, id, bytes, shared) in paths {
        assert_eq!(crate::storage::path_is_private(&path), !shared);
        if shared {
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(find_outgoing(&sender.device.owner, &id).is_err());
        } else {
            let (found_path, persisted) = find_outgoing(&sender.device.owner, &id).unwrap();
            assert_eq!(found_path, path);
            assert!(persisted.posted);
            assert!(persisted.reply_pending.is_none());
        }
    }
}

#[test]
fn idle_reconciliation_reads_history_only_on_the_first_tick() {
    use std::fmt::Write;

    if !crate::test_support::isolated(
        "relay::tests::idle_reconciliation_reads_history_only_on_the_first_tick",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    let (a, b) = devices();
    const INBOXES: usize = 8;
    const OUTGOING: usize = 16;
    const TICKS: usize = 720;
    crate::storage::private_dir(&inbox::inbox_dir()).unwrap();
    crate::storage::private_dir(&root().join("outgoing")).unwrap();
    for number in 0..INBOXES {
        let session = format!("session-{number}");
        let mut body = String::new();
        for row in 0..16 {
            writeln!(
                body,
                "{}",
                json!({"id":format!("message-{row}"),"text":"inbox history"}),
            ).unwrap();
        }
        crate::storage::save(&inbox::path(&session).unwrap(), body.as_bytes()).unwrap();
    }
    for number in 0..OUTGOING {
        let id = format!("posted-{number}");
        let out = Outgoing {
            sender_installation: None,
            reply_intent: None,
            peer: "id:agent-b".into(),
            envelope: a.seal(&b.device, &id, &payload(1), milliseconds() - TTL, TTL, None, None).unwrap(),
            digest: "fixture".into(),
            session: "sender".into(),
            harness: "claude".into(),
            posted: true,
            relay_origin: Some(FIXTURE_ORIGIN.into()),
            direct: None,
            posted_at: None,
            replied_at: None,
            relay_evidence: None,
            state: State::Queued,
            reply_pending: None,
        };
        crate::storage::save(
            &root().join("outgoing").join(format!("{id}.json")),
            &serde_json::to_vec(&out).unwrap(),
        )
        .unwrap();
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![]);
    let mut rejected = RejectedCache::new();
    let mut cache = ReconcileCache::default();
    inbox::JSON_FILE_READS.set(0);
    queue::JSON_FILE_READS.set(0);
    assert!(!rt.block_on(reconcile(&mut client, &a, &mut rejected, &mut cache)).unwrap());
    let first_tick = (inbox::JSON_FILE_READS.get(), queue::JSON_FILE_READS.get());
    assert_eq!(first_tick, (INBOXES, OUTGOING));
    for _ in 1..TICKS {
        assert!(!rt.block_on(reconcile(&mut client, &a, &mut rejected, &mut cache)).unwrap());
    }
    assert!(client.calls.is_empty());
    let total = (inbox::JSON_FILE_READS.get(), queue::JSON_FILE_READS.get());
    eprintln!("{TICKS} ticks: {} inbox and {} outgoing JSON file reads (first tick: {}, {})",
        total.0, total.1, first_tick.0, first_tick.1);
    assert_eq!(total, first_tick);
}

#[test]
fn reconciliation_caps_outgoing_history_without_evicting_cached_records() {
    if !crate::test_support::isolated(
        "relay::tests::reconciliation_caps_outgoing_history_without_evicting_cached_records",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_HOME", home.path());
    let (sender, recipient) = devices();
    let outgoing = root().join("outgoing");
    crate::storage::private_dir(&outgoing).unwrap();
    let envelope = sender
        .seal(&recipient.device, "fixture", &payload(1), milliseconds(), TTL, None, None)
        .unwrap();
    let mut record = Outgoing {
        sender_installation: None,
        reply_intent: None,
        peer: "id:agent-b".into(),
        envelope,
        digest: "fixture".into(),
        session: "sender".into(),
        harness: "claude".into(),
        posted: true,
        relay_origin: Some(FIXTURE_ORIGIN.into()),
        direct: None,
        posted_at: None,
        replied_at: None,
        relay_evidence: None,
        state: State::Replied,
        reply_pending: None,
    };
    let settled = serde_json::to_vec(&record).unwrap();
    for index in 0..RECONCILE_CACHE_CAP {
        crate::storage::save(&outgoing.join(format!("seed-{index}.json")), &settled).unwrap();
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![]);
    let mut rejected = RejectedCache::new();
    let mut cache = ReconcileCache::default();
    let mut tick = |cache: &mut ReconcileCache| {
        queue::JSON_FILE_READS.set(0);
        let busy = rt.block_on(reconcile(&mut client, &sender, &mut rejected, cache)).unwrap();
        (busy, queue::JSON_FILE_READS.get())
    };
    assert_eq!(tick(&mut cache), (false, RECONCILE_CACHE_CAP));
    assert_eq!(cache.outgoing.len(), RECONCILE_CACHE_CAP);

    // These sort before the cached records and must not displace them.
    const OVERFLOW: usize = 64;
    for index in 0..OVERFLOW {
        crate::storage::save(&outgoing.join(format!("excess-{index}.json")), &settled).unwrap();
    }
    for _ in 0..3 {
        let result = tick(&mut cache);
        eprintln!("{} records retained, {} JSON reads", cache.outgoing.len(), result.1);
        assert_eq!(cache.outgoing.len(), RECONCILE_CACHE_CAP);
        assert_eq!(result, (false, OVERFLOW));
    }

    // An uncached record still contributes to polling activity.
    record.envelope = sender
        .seal(&recipient.device, "active", &payload(1), milliseconds(), TTL, None, None)
        .unwrap();
    record.state = State::Queued;
    crate::storage::save(&outgoing.join("excess-0.json"), &serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(tick(&mut cache), (true, OVERFLOW));

    fs::remove_file(outgoing.join("seed-0.json")).unwrap();
    assert_eq!(tick(&mut cache), (true, OVERFLOW));
    assert_eq!(cache.outgoing.len(), RECONCILE_CACHE_CAP);
    assert_eq!(tick(&mut cache), (true, OVERFLOW - 1));
    assert!(client.calls.is_empty());
}

#[test]
fn reconciliation_caps_inbox_history_without_evicting_cached_inboxes() {
    if !crate::test_support::isolated(
        "relay::tests::reconciliation_caps_inbox_history_without_evicting_cached_inboxes",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_HOME", home.path());
    let (sender, receiver) = devices();
    crate::storage::private_dir(&inbox::inbox_dir()).unwrap();
    crate::storage::private_dir(&root()).unwrap();
    const CAP: usize = 4096;
    for index in 0..CAP {
        // Compacted inboxes can outlive all their messages.
        crate::storage::save(&inbox::path(&format!("seed-{index}")).unwrap(), b"").unwrap();
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    let mut rejected = RejectedCache::new();
    let mut cache = ReconcileCache::default();
    let mut tick = |cache: &mut ReconcileCache| {
        inbox::JSON_FILE_READS.set(0);
        let busy = rt
            .block_on(reconcile(&mut client, &receiver, &mut rejected, cache))
            .unwrap();
        (busy, inbox::JSON_FILE_READS.get())
    };
    assert_eq!(tick(&mut cache), (false, CAP));
    assert_eq!(cache.inboxes.len(), CAP);

    // These sort before any admitted inbox.
    let session = "excess-active";
    let path = inbox::path(session).unwrap();
    let row = json!({
        "id": "local-id",
        "text": "fixture",
        "relay_owner": receiver.device.owner,
        "relay_sender_owner": sender.device.owner,
        "relay_recipient_device": receiver.device.device_id,
        "relay_message_id": "remote-id",
        "relay_origin": FIXTURE_ORIGIN,
    });
    crate::storage::save(&path, row.to_string().as_bytes()).unwrap();
    crate::storage::save(&inbox::path("excess-empty").unwrap(), b"").unwrap();
    for _ in 0..2 {
        let result = tick(&mut cache);
        assert_eq!(cache.inboxes.len(), CAP);
        assert!(!cache.inboxes.contains_key(&path));
        assert_eq!(result, (false, 2));
    }

    crate::storage::save(&inbox::done_path(session), b"local-id\n").unwrap();
    assert_eq!(tick(&mut cache), (true, 2));
    assert_eq!(tick(&mut cache), (false, 2));
    assert_eq!(cache.inboxes.len(), CAP);
    assert!(!cache.inboxes.contains_key(&path));

    fs::remove_file(inbox::path("seed-0").unwrap()).unwrap();
    assert_eq!(tick(&mut cache), (false, 2));
    assert_eq!(cache.inboxes.len(), CAP);
    assert!(cache.inboxes.contains_key(&path));
    assert_eq!(tick(&mut cache), (false, 1));
    assert_eq!(client.calls.len(), 1);
    let (operation, args) = &client.calls[0];
    assert_eq!(operation, "relay:observe");
    assert_eq!(args["state"], "claimed");
    assert_eq!(args["messageId"], "remote-id");
}

#[test]
fn reconciliation_retries_claims_and_detects_inbox_replacements() {
    if !crate::test_support::isolated(
        "relay::tests::reconciliation_retries_claims_and_detects_inbox_replacements",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    let (sender, receiver) = devices();
    crate::storage::private_dir(&inbox::inbox_dir()).unwrap();
    crate::storage::private_dir(&root()).unwrap();

    let session = "receiver";
    let path = inbox::path(session).unwrap();
    let row = |remote_id| json!({
        "id": "local-id", "text": "fixture", "relay_owner": receiver.device.owner,
        "relay_sender_owner": sender.device.owner, "relay_recipient_device": receiver.device.device_id,
        "relay_message_id": remote_id, "relay_origin": FIXTURE_ORIGIN,
    });
    let first = row("remote-a").to_string();
    crate::storage::save(&path, first.as_bytes()).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![
        ("relay:observe", Err("network")),
        ("relay:observe", Ok(json!({}))),
        ("relay:observe", Ok(json!({}))),
    ]);
    let mut rejected = RejectedCache::new();
    let mut cache = ReconcileCache::default();
    let tick = |client: &mut TestClient, rejected: &mut RejectedCache, cache: &mut ReconcileCache| {
        rt.block_on(reconcile(client, &receiver, rejected, cache)).unwrap()
    };

    assert!(!tick(&mut client, &mut rejected, &mut cache));
    assert!(!tick(&mut client, &mut rejected, &mut cache));
    assert!(client.calls.is_empty());
    crate::storage::save(&inbox::done_path(session), b"local-id\n").unwrap();
    assert!(tick(&mut client, &mut rejected, &mut cache));
    assert!(tick(&mut client, &mut rejected, &mut cache));
    inbox::JSON_FILE_READS.set(0);
    assert!(!tick(&mut client, &mut rejected, &mut cache));
    assert_eq!(inbox::JSON_FILE_READS.get(), 0);
    assert_eq!(client.calls.len(), 2);

    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let replacement = row("remote-b").to_string();
    assert_eq!(replacement.len(), first.len());
    crate::storage::save(&path, replacement.as_bytes()).unwrap();
    fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert!(tick(&mut client, &mut rejected, &mut cache));
    assert!(!tick(&mut client, &mut rejected, &mut cache));
    assert_eq!(inbox::JSON_FILE_READS.get(), 1);
    let observed: Vec<_> = client.calls.iter().map(|(_, args)| {
        assert_eq!(args["state"], "claimed");
        assert_eq!(args["senderOwner"], sender.device.owner);
        args["messageId"].as_str().unwrap()
    }).collect();
    assert_eq!(observed, ["remote-a", "remote-a", "remote-b"]);
}

#[test]
fn newly_posted_local_requests_keep_polling_active_without_reposting() {
    if !crate::test_support::isolated("relay::tests::newly_posted_local_requests_keep_polling_active_without_reposting") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (a, b) = devices();
    configure(&a, vec![a.device.clone(), b.device.clone()]);
    let path = root().join("outgoing/posted.json");
    crate::storage::private_dir(path.parent().unwrap()).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut cache = ReconcileCache::default();
    for (age, state, active) in [
        (0, State::Queued, true),
        (61_000, State::Queued, false),
        (0, State::Replied, false),
        (TTL + 1, State::Queued, false),
    ] {
        let out = Outgoing {
            sender_installation: None,
            reply_intent: None,
            peer: "id:agent-b".into(),
            envelope: a.seal(&b.device, "posted-activity", &payload(1), milliseconds() - age, TTL, None, None).unwrap(),
            digest: "fixture".into(), session: "sender".into(), harness: "claude".into(),
            posted: true, relay_origin: Some(FIXTURE_ORIGIN.into()), direct: None, posted_at: None, replied_at: None, relay_evidence: None, state, reply_pending: None,
        };
        write(&path, &out).unwrap();
        let before = fs::read(&path).unwrap();
        let mut client = TestClient::fake(vec![]);
        let mut rejected = RejectedCache::new();
        queue::JSON_FILE_READS.set(0);
        for _ in 0..2 {
            assert_eq!(rt.block_on(reconcile(&mut client, &a, &mut rejected, &mut cache)).unwrap(), active);
        }
        assert_eq!(queue::JSON_FILE_READS.get(), 1);
        assert!(client.calls.is_empty());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
}

#[test]
fn relay_transport_denied_row_does_not_block_allowed_and_own_revocation_stops() {
    if !crate::test_support::isolated("relay::tests::relay_transport_denied_row_does_not_block_allowed_and_own_revocation_stops") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());

    std::env::set_var("EVERETT_NOTIFY", "none");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    crate::storage::private_dir(&root().join("peers")).unwrap();
    crate::storage::private_dir(&root().join("ingress")).unwrap();
    write(
        &peer_path("peer").unwrap(),
        &Paired {
            device: a.device.clone(),
            deployment: "https://relay.example".into(),
            grant_id: None,
        },
    )
    .unwrap();
    let transcript = home.path().join(".codex/sessions/2026/10/12/x.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(transcript, include_str!("../../tests/fixtures/codex.jsonl")).unwrap();
    let incoming = |key, created_at| {
        a.seal(
            &b.device,
            key,
            &Payload::Inbox {
                session: "x-1".into(),
                harness: "codex".into(),
                text: "synthetic relay message".into(),
                from: "remote-session".into(),
                from_harness: "claude".into(),
                from_card: String::new(),
                reply_to: String::new(),
                hops: 1,
                external_untrusted: false,
                recipient_generation: None,
            },
            created_at,
            TTL,
            None,
            None,
        )
        .unwrap()
    };
    let denied_row = incoming("deny", milliseconds());
    let allowed_row = incoming("allow", milliseconds());
    let denied_path = root().join("ingress/deny.json");
    let allowed_path = root().join("ingress/allow.json");
    write(&denied_path, &Staged::new(&denied_row, &Attestation::default(), FIXTURE_ORIGIN)).unwrap();
    write(&allowed_path, &Staged::new(&allowed_row, &Attestation::default(), FIXTURE_ORIGIN)).unwrap();
    let mut client = TestClient::fake(vec![
        ("relay:observe", Err("Cloudflare relay denied: changed sender key")),
        (
            "relay:whoami",
            Ok(json!({"owner":b.device.owner,"deviceId":b.device.device_id})),
        ),
        ("relay:observe", Ok(json!({}))),
    ]);
    client.observation_rejection = Some((403, "device_key_changed"));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        publish_fixture(&mut client, &b, &denied_path)
            .await
            .unwrap();
        publish_fixture(&mut client, &b, &allowed_path)
            .await
            .unwrap();
    });
    assert!(!denied_path.exists());
    assert!(!allowed_path.exists());
    assert_eq!(inbox::read("x-1").len(), 1);
    assert_eq!(
        inbox::read("x-1")[0]["relay_message_id"],
        allowed_row.message_id
    );
    assert_eq!(client.calls[0].1["state"], "delivered");
    assert_eq!(client.calls[0].1["senderOwner"], a.device.owner);
    assert_eq!(client.calls[0].1["messageId"], denied_row.message_id);
    for (own_response, terminal) in [
        (Err("network"), false),
        (Err("Cloudflare relay denied: revoked own agent"), true),
        (
            Ok(json!({"owner":"changed","deviceId":b.device.device_id})),
            true,
        ),
    ] {
        write(&denied_path, &Staged::new(&denied_row, &Attestation::default(), FIXTURE_ORIGIN)).unwrap();
        let mut client = TestClient::fake(vec![
            ("relay:observe", Err("Cloudflare relay denied: revoked grant")),
            ("relay:whoami", own_response),
        ]);
        client.observation_rejection = Some((403, "inbox_not_allowed"));
        let outcome = rt.block_on(publish_fixture(&mut client, &b, &denied_path));
        assert_eq!(outcome.is_err(), terminal);
        assert!(
            denied_path.exists(),
            "uncertainty/own revocation must not delete the sole ciphertext inside publisher"
        );
    }
    for rejection in [
        (400, "invalid_signature"),
        (401, "invalid_token"),
        (403, "device_unavailable"),
        (403, "unrecognized_error"),
    ] {
        let mut client = TestClient::fake(vec![
            ("relay:observe", Err("Cloudflare relay denied: uncertain delivery")),
            ("relay:whoami", Ok(json!({"owner":b.device.owner,"deviceId":b.device.device_id}))),
        ]);
        client.observation_rejection = Some(rejection);
        assert_eq!(
            rt.block_on(publish_fixture(&mut client, &b, &denied_path)).unwrap(),
            StageOutcome::Deferred,
            "{rejection:?}",
        );
        assert!(denied_path.exists());
    }
    let mut transient = TestClient::fake(vec![
        ("relay:observe", Err("network")),
        ("relay:pending", Ok(json!({"serverNow":milliseconds(),"envelopes":[],"isDone":true,"continueCursor":""}))),
    ]);
    let ingress = denied_path.parent().unwrap();
    let mut dormant = DormantIngress::default();
    let mut deferred = false;
    assert!(!rt.block_on(receive(
        &mut transient, &b, ingress, &mut RejectedCache::new(), &mut deferred, true, &mut dormant,
    )).unwrap().published, "failed publication must not count as relay activity");
    assert!(denied_path.exists() && has_stage(&b, ingress, &dormant));
    let future = incoming("future", milliseconds() + 600_000);
    let future_path = root().join("ingress/future.json");
    write(&future_path, &Staged::new(&future, &Attestation::default(), FIXTURE_ORIGIN)).unwrap();
    let mut skewed = TestClient::fake(vec![
        ("relay:observe", Err("Cloudflare relay denied: stale observation")),
        ("relay:whoami", Ok(json!({"owner":b.device.owner,"deviceId":b.device.device_id}))),
    ]);
    skewed.observation_rejection = Some((400, "stale_observation"));
    assert_eq!(
        rt.block_on(publish_fixture(&mut skewed, &b, &future_path)).unwrap(),
        StageOutcome::Deferred,
    );
    assert!(skewed.responses.is_empty() && future_path.exists());
    // Failure publishing to the inbox after the backend deleted the row must
    // retain encrypted staging. An invalid inbox path is deterministic offline.
    let blocked = incoming("blocked", milliseconds());
    let blocked_path = root().join("ingress/blocked.json");
    write(&blocked_path, &Staged::new(&blocked, &Attestation::default(), FIXTURE_ORIGIN)).unwrap();
    fs::remove_file(inbox::path("x-1").unwrap()).unwrap();
    fs::create_dir(inbox::path("x-1").unwrap()).unwrap();
    let mut committed = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt
        .block_on(publish_fixture(&mut committed, &b, &blocked_path))
        .unwrap(), StageOutcome::Deferred);
    assert!(blocked_path.exists());
    fs::remove_dir(inbox::path("x-1").unwrap()).unwrap();
    let mut retry = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    rt.block_on(publish_fixture(&mut retry, &b, &blocked_path))
        .unwrap();
    assert!(!blocked_path.exists());
    // Claimed observations use the remote ID and remote sender owner, not the
    // independently generated local inbox ID. Reconcile retries idempotently.
    inbox::take_for(inbox::Recipient::new("x-1", "codex"), &Default::default());
    assert_eq!(
        inbox::relay_context_for(inbox::Recipient::new("x-1", "codex")).unwrap().unwrap()["relay_message_id"],
        blocked.message_id
    );
    let mut claims = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    let mut cache = ReconcileCache::default();
    let mut rejected = RejectedCache::new();
    assert!(rt.block_on(reconcile(&mut claims, &b, &mut rejected, &mut cache)).unwrap());
    assert_eq!(claims.calls[0].1["state"], "claimed");
    assert_eq!(claims.calls[0].1["messageId"], blocked.message_id);
    assert_eq!(claims.calls[0].1["senderOwner"], a.device.owner);
    assert!(!rt.block_on(reconcile(&mut claims, &b, &mut rejected, &mut cache)).unwrap());
    assert!(claims.responses.is_empty());
    let mut replies = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    rt.block_on(signed_observation(
        &mut replies,
        &b,
        &a.device.owner,
        &blocked.message_id,
        "replied",
    ))
    .unwrap();
    for request in [&claims.calls[0].1, &replies.calls[0].1] {
        assert_eq!(request["messageId"], blocked.message_id);
        assert_eq!(request["senderOwner"], a.device.owner);
        assert_eq!(request["deviceId"], b.device.device_id);
        let bytes = json!([
            "everett-observe-v2",
            b.device.owner,
            b.device.device_id,
            a.device.owner,
            blocked.message_id,
            request["state"],
            request["at"].as_f64().unwrap() as i64
        ])
        .to_string();
        crypto::verify(
            &b.device.signing_key,
            request["signature"].as_str().unwrap(),
            bytes.as_bytes(),
        )
        .unwrap();
        let wrong = bytes.replace(&blocked.message_id, "unrelated-message");
        assert!(crypto::verify(
            &b.device.signing_key,
            request["signature"].as_str().unwrap(),
            wrong.as_bytes()
        )
        .is_err());
    }

    crate::storage::private_dir(&root().join("outgoing")).unwrap();
    let reply = Payload::Inbox {
        session: "remote-session".into(),
        harness: "claude".into(),
        text: "synthetic reply".into(),
        from: "x-1".into(),
        from_harness: "codex".into(),
        from_card: String::new(),
        reply_to: blocked.message_id.clone(),
        hops: 2,
        external_untrusted: false,
        recipient_generation: None,
    };
    let (path, outgoing) = prepare(
        "peer",
        "retry-reply",
        &reply,
        &b,
        Some(Parent {
            owner: a.device.owner.clone(),
            message_id: blocked.message_id.clone(),
        }),
        None,
    )
    .unwrap();
    // Prime the cache with a settled record at the same path before queuing the reply.
    let mut settled = outgoing.clone();
    settled.posted = true;
    settled.state = State::Replied;
    settled.reply_pending = None;
    write(&path, &settled).unwrap();
    assert!(!rt.block_on(reconcile(&mut claims, &b, &mut rejected, &mut cache)).unwrap());
    write(&path, &outgoing).unwrap();

    let mut unavailable = TestClient::fake(vec![("relay:enqueue", Err("network"))]);
    assert!(rt
        .block_on(post(&mut unavailable, &path, &outgoing))
        .is_err());
    assert!(!read::<Outgoing>(&path).unwrap().posted);
    let mut retry_enqueue = TestClient::fake(vec![
        ("relay:device", Ok(json!(a.device))),
        ("relay:enqueue", Err("network")),
    ]);
    assert!(rt.block_on(reconcile(&mut retry_enqueue, &b, &mut rejected, &mut cache)).unwrap());
    assert_eq!(retry_enqueue.calls.len(), 2);
    assert!(!read::<Outgoing>(&path).unwrap().posted);
    let mut lost_observation = TestClient::fake(vec![
        ("relay:device", Ok(json!(a.device))),
        ("relay:enqueue", Ok(json!({}))),
        ("relay:observe", Err("network")),
    ]);
    rt.block_on(reconcile(&mut lost_observation, &b, &mut rejected, &mut cache)).unwrap();
    let persisted: Outgoing = read(&path).unwrap();
    assert!(persisted.posted && persisted.reply_pending.is_some());
    let mut recovered = TestClient::fake(vec![
        ("relay:device", Ok(json!(a.device))),
        ("relay:observe", Ok(json!({}))),
    ]);
    rt.block_on(reconcile(&mut recovered, &b, &mut rejected, &mut cache)).unwrap();
    assert_eq!(recovered.calls[1].1["state"], "replied");
    assert_eq!(recovered.calls[1].1["messageId"], blocked.message_id);
    assert_eq!(recovered.calls[1].1["senderOwner"], a.device.owner);
    assert!(read::<Outgoing>(&path).unwrap().reply_pending.is_none());
    rt.block_on(reconcile(&mut recovered, &b, &mut rejected, &mut cache)).unwrap();
    assert_eq!(recovered.calls.len(), 2);
}

#[test]
fn relay_import_refuses_a_shared_local_inbox_before_publication() {
    use std::fs::{File, FileTimes};
    use std::time::SystemTime;

    if !crate::test_support::isolated("relay::tests::relay_import_refuses_a_shared_local_inbox_before_publication") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_NOTIFY", "none");
    let (sender, recipient) = devices();
    configure(&recipient, vec![sender.device.clone(), recipient.device.clone()]);
    crate::storage::private_dir(&root().join("peers")).unwrap();
    write(&peer_path("sender").unwrap(), &Paired {
        device: sender.device.clone(),
        deployment: "https://relay.example".into(),
        grant_id: None,
    }).unwrap();

    let codex = home.path().join(".codex/sessions/2026/10/12/x.jsonl");
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    fs::write(&codex, include_str!("../../tests/fixtures/codex.jsonl")).unwrap();
    let claude = home.path().join(".claude/projects/app/x-1.jsonl");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(&claude, r#"{"sessionId":"x-1","type":"ai-title","aiTitle":"Old Claude session"}"#).unwrap();
    File::open(&claude).unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(400 * 24 * 3600)))
        .unwrap();
    let envelope = sender.seal(&recipient.device, "shared-inbox", &Payload::Inbox {
        session: "x-1".into(),
        harness: "codex".into(),
        text: "for Codex only".into(),
        from: "remote-session".into(),
        from_harness: "claude".into(),
        from_card: String::new(),
        reply_to: String::new(),
        hops: 1,
        external_untrusted: false,
        recipient_generation: None,
    }, milliseconds(), TTL, None, None).unwrap();

    for publish in [false, true] {
        let error = import_inner(&recipient, &envelope, &Attestation::default(), milliseconds(), publish)
            .expect_err("the requested harness exists, but the inbox ID is shared");
        assert!(error.message.contains("share a local inbox"), "{error}");
    }
    assert!(!inbox::path("x-1").unwrap().exists());

    let parked = claude.with_extension("parked");
    fs::rename(&claude, &parked).unwrap();
    let attestation = Attestation::default();
    import_inner(&recipient, &envelope, &attestation, milliseconds(), false).unwrap();
    let stage = Staged::new(&envelope, &attestation, FIXTURE_ORIGIN);
    let stage_path = root().join("ingress/shared-inbox.json");
    crate::storage::private_dir(stage_path.parent().unwrap()).unwrap();
    write(&stage_path, &stage).unwrap();
    // The backend committed delivery before a new local owner made publication fail.
    fs::rename(parked, &claude).unwrap();
    assert!(finish_staged(&recipient, &stage_path, &stage).is_err());
    assert!(stage_path.exists());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut blocked = TestClient::fake(vec![]);
    rt.block_on(publish_staged(&mut blocked, &recipient, &stage_path, &stage)).unwrap();
    assert!(blocked.calls.is_empty());
    assert!(stage_path.exists(), "the only copy after backend acknowledgment must survive");
    assert!(inbox::read("x-1").is_empty());

    fs::remove_file(&claude).unwrap();
    let mut retry = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    rt.block_on(publish_staged(&mut retry, &recipient, &stage_path, &stage)).unwrap();
    assert_eq!(retry.calls.len(), 1);
    assert!(!stage_path.exists());
    let rows = inbox::read("x-1");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["to_harness"], "codex");
    assert_eq!(rows[0]["text"], "for Codex only");
    fs::remove_file(inbox::path("x-1").unwrap()).unwrap();
    fs::write(&claude, r#"{"sessionId":"x-1","type":"ai-title","aiTitle":"Claude session"}"#).unwrap();

    let archived = home.path().join(".codex/archived_sessions/rollout-x.jsonl");
    fs::create_dir_all(archived.parent().unwrap()).unwrap();
    fs::rename(codex, archived).unwrap();
    File::options().write(true).open(&claude).unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now())).unwrap();
    let envelope = sender.seal(&recipient.device, "archived-inbox", &Payload::Inbox {
        session: "x-1".into(),
        harness: "claude".into(),
        text: "for Claude only".into(),
        from: "remote-session".into(),
        from_harness: "codex".into(),
        from_card: String::new(),
        reply_to: String::new(),
        hops: 1,
        external_untrusted: false,
        recipient_generation: None,
    }, milliseconds(), TTL, None, None).unwrap();
    for publish in [false, true] {
        let error = import_inner(&recipient, &envelope, &Attestation::default(), milliseconds(), publish)
            .expect_err("archived Codex still owns the inbox ID");
        assert!(error.message.contains("share a local inbox"), "{error}");
    }
    assert!(!inbox::path("x-1").unwrap().exists());
}

#[test]
fn legacy_correlated_reply_stays_dormant_unless_already_published() {
    if !crate::test_support::isolated("relay::tests::legacy_correlated_reply_stays_dormant_unless_already_published") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_NOTIFY", "none");
    let (local, remote) = devices();
    activate(home.path(), &local, ([1; 32], [2; 32]), vec![remote.device.clone()]);
    crate::storage::private_dir(&root().join("peers")).unwrap();
    write(&peer_path("remote").unwrap(), &Paired {
        device: remote.device.clone(),
        deployment: "https://relay.example".into(),
        grant_id: None,
    }).unwrap();
    let mut request = payload(1);
    let Payload::Inbox { from_harness, .. } = &mut request else { unreachable!() };
    from_harness.clear();
    let (request_path, outgoing) = prepare("remote", "legacy-request", &request, &local, None, None).unwrap();
    assert!(outgoing.harness.is_empty());

    let transcript = home.path().join(".claude/projects/fixture/sender.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(&transcript, r#"{"sessionId":"sender","type":"ai-title","aiTitle":"Sender"}"#).unwrap();
    let parent = Parent { owner: local.device.owner.clone(), message_id: outgoing.envelope.message_id.clone() };
    let reply = remote.seal(&local.device, "legacy-reply", &Payload::Inbox {
        session: "sender".into(),
        harness: String::new(),
        text: "fixture reply".into(),
        from: "recipient".into(),
        from_harness: "codex".into(),
        from_card: String::new(),
        reply_to: parent.message_id.clone(),
        hops: 2,
        external_untrusted: false,
        recipient_generation: None,
    }, milliseconds(), TTL, None, Some(parent)).unwrap();

    let duplicate = home.path().join(".codex/archived_sessions/rollout-sender.jsonl");
    fs::create_dir_all(duplicate.parent().unwrap()).unwrap();
    fs::write(&duplicate, include_str!("../../tests/fixtures/codex.jsonl").replace("x-1", "sender")).unwrap();
    let unavailable = import(&local, &reply, milliseconds()).unwrap_err();
    assert_eq!(unavailable.code, INBOX_UNAVAILABLE);
    assert!(inbox::read("sender").is_empty());
    fs::remove_file(duplicate).unwrap();

    assert_eq!(import(&local, &reply, milliseconds()).unwrap_err().code, INBOX_UNAVAILABLE);
    assert!(inbox::read("sender").is_empty());
    // Model a row published by an older runtime whose reply receipt was interrupted.
    let digest = format!("{:x}", Sha256::digest(reply.signed_bytes()));
    let row = json!({
        "id":local_message_id(&reply), "to":"sender", "to_harness":"claude", "kind":"reply",
        "reply_to":outgoing.envelope.message_id, "text":"previously published", "ts":crate::session::now(),
        "relay_digest":digest,
    });
    let inbox_path = inbox::path("sender").unwrap();
    crate::storage::private_dir(inbox_path.parent().unwrap()).unwrap();
    fs::write(&inbox_path, format!("{row}\n")).unwrap();
    write(&request_path, &outgoing).unwrap();
    fs::remove_file(transcript).unwrap();
    let attestation = Attestation::default();
    let staged = Staged::new(&reply, &attestation, FIXTURE_ORIGIN);
    let stage_path = request_path.with_file_name("reply-stage.json");
    write(&stage_path, &staged).unwrap();
    let mut retained = inbox::read("sender").pop().unwrap();
    let original_row = json!(retained);
    for (field, value) in [("relay_digest", json!("wrong")), ("to_harness", Value::Null)] {
        retained.insert(field.into(), value);
        fs::write(&inbox_path, format!("{}\n", json!(retained))).unwrap();
        let error = import_inner(&local, &reply, &attestation, milliseconds(), false).unwrap_err();
        assert_ne!(error.code, INBOX_UNAVAILABLE, "an invalid retained row cannot authorize recovery");
        retained = original_row.as_object().unwrap().clone();
    }
    fs::write(&inbox_path, format!("{original_row}\n")).unwrap();
    import_inner(&local, &reply, &attestation, milliseconds(), false).unwrap();
    finish_staged(&local, &stage_path, &staged).unwrap();
    assert!(!stage_path.exists());
    let rows = inbox::read("sender");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["to_harness"], "claude");
    assert_eq!(rows[0]["kind"], "reply");
    assert_eq!(read::<Outgoing>(&request_path).unwrap().state, State::Replied);
}

#[test]
fn signed_import_schedules_exact_receiver_job_and_fake_claude_attaches_once() {
    if !crate::test_support::isolated("relay::tests::signed_import_schedules_exact_receiver_job_and_fake_claude_attaches_once") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());

    std::env::set_var("EVERETT_NOTIFY", "none");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    crate::storage::private_dir(&root().join("peers")).unwrap();
    write(
        &peer_path("mac").unwrap(),
        &Paired {
            device: a.device.clone(),
            deployment: "https://relay.example".into(),
            grant_id: None,
        },
    )
    .unwrap();
    let project = home.path().join("real-project");
    fs::create_dir_all(&project).unwrap();
    let cwd = fs::canonicalize(project)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let session_id = "38cab978-79c0-4f42-9aee-5c30d8aa6e4c";
    let policy_path = root().join("receiver-wake.json");
    write(
        &policy_path,
        &json!({"version":1,"enabled":false,"allow":[{"session_id":session_id,"cwd":cwd,"sender_device_id":a.device.device_id}]}),
    )
    .unwrap();
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&policy_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let now = milliseconds();
    let envelope = a
        .seal(
            &b.device,
            "receiver-test",
            &Payload::Inbox {
                session: session_id.into(),
                harness: "claude".into(),
                text: "synthetic trusted fixture request".into(),
                from: "mac-session".into(),
                from_harness: "claude".into(),
                from_card: String::new(),
                reply_to: String::new(),
                hops: 1,
                external_untrusted: false,
                recipient_generation: None,
            },
            now,
            TTL,
            None,
            None,
        )
        .unwrap();

    assert!(import_inner(&b, &envelope, &Attestation::default(), now, true).is_err());
    assert!(inbox::pending(session_id, None).is_empty());
    write(
        &policy_path,
        &json!({"version":1,"enabled":true,"allow":[{"session_id":session_id,"cwd":cwd,"sender_device_id":a.device.device_id}]}),
    )
    .unwrap();
    let local_id = origin_message_id(FIXTURE_ORIGIN, &local_message_id(&envelope));
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let path = ingress.join(format!("{local_id}.json"));
    let attestation = Attestation::default();
    write(&path, &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN)).unwrap();

    // The backend has accepted delivery. Block the ledger so import stops after
    // publishing the inbox row and keeps its encrypted stage for the next poll.
    let ledger_parent = root().join("receiver-wake");
    fs::create_dir(&ledger_parent).unwrap();
    let blocked = ledger_parent.join("jobs");
    fs::write(&blocked, "not a directory").unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut committed = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt
        .block_on(publish_fixture(&mut committed, &b, &path))
        .unwrap(), StageOutcome::Deferred);
    assert!(committed.responses.is_empty());
    assert!(path.exists());
    assert_eq!(inbox::read(session_id).len(), 1);

    fs::remove_file(blocked).unwrap();
    let mut restarted = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:pending", Ok(pending_page(vec![], now))),
    ]);
    assert!(rt
        .block_on(receive(&mut restarted, &b, &ingress, &mut RejectedCache::new(), &mut false, true, &mut DormantIngress::default()))
        .unwrap().published);
    assert!(restarted.responses.is_empty());
    assert!(!path.exists());
    assert_eq!(inbox::read(session_id).len(), 1);
    let jobs = receiver_wake::pending(&root(), now).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].imported.local_id, local_id);
    assert_eq!(
        jobs[0].imported.digest,
        format!("{:x}", Sha256::digest(envelope.signed_bytes()))
    );
    assert_eq!(jobs[0].imported.sender_session, "mac-session");
    assert_eq!(jobs[0].imported.hops, 1);
    assert_eq!(jobs[0].imported.expires_at, envelope.expires_at);

    let inbox_path = inbox::path(session_id).unwrap();
    let saved_inbox = inbox_path.with_extension("saved");
    fs::rename(&inbox_path, &saved_inbox).unwrap();
    let mut wake_drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&b, &mut wake_drain).unwrap();
    assert_eq!(
        receiver_wake::pending(&root(), milliseconds()).unwrap().len(),
        1,
        "a missing inbox file permanently skipped the queued wake",
    );
    fs::create_dir(&inbox_path).unwrap();
    drain_receiver_wakes(&b, &mut wake_drain).unwrap();
    assert_eq!(
        receiver_wake::pending(&root(), milliseconds()).unwrap().len(),
        1,
        "a read error permanently skipped the queued wake",
    );
    fs::remove_dir(&inbox_path).unwrap();
    fs::rename(&saved_inbox, &inbox_path).unwrap();
    assert!(matches!(receiver_inbox_pending(&jobs[0]).unwrap(), ReceiverInboxStatus::Pending));

    let mut attaches = 0;
    let result = receiver_wake::attempt(
        &root(),
        &local_id,
        || now,
        || Ok(()),
        |(), message_id| {
            attaches += 1;
            assert_eq!(message_id, local_id);
            receiver_wake::AttemptOutcome::PromptSent {
                client_pid: 20,
                target_pid: 10,
            }
        },
    )
    .unwrap();
    assert_eq!(
        result,
        Some(receiver_wake::AttemptOutcome::PromptSent {
            client_pid: 20,
            target_pid: 10
        })
    );
    assert_eq!(attaches, 1);
    import_at_origin(&b, &envelope, &Attestation::default(), now, true, Some(FIXTURE_ORIGIN), IngressSource::Pending).unwrap();
    assert!(receiver_wake::pending(&root(), now).unwrap().is_empty());
    assert_eq!(attaches, 1);
}

#[test]
fn receiver_missing_inboxes_leave_room_for_later_ready_wakes() {
    if !crate::test_support::isolated("relay::tests::receiver_missing_inboxes_leave_room_for_later_ready_wakes") {
        return;
    }
    check_wake_batch(OlderWakeJobs::MissingInbox);
}

#[test]
fn round_eleven_policy_exclusions_do_not_spend_the_wake_budget() {
    if !crate::test_support::isolated("relay::tests::round_eleven_policy_exclusions_do_not_spend_the_wake_budget") {
        return;
    }
    check_wake_batch(OlderWakeJobs::Excluded);
}

#[test]
fn round_eleven_failed_sender_checks_rotate_the_wake_budget() {
    if !crate::test_support::isolated("relay::tests::round_eleven_failed_sender_checks_rotate_the_wake_budget") {
        return;
    }
    check_wake_batch(OlderWakeJobs::UnverifiedSender);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OlderWakeJobs {
    MissingInbox,
    Excluded,
    UnverifiedSender,
    UnreachableFlood,
}

fn check_wake_batch(older_jobs: OlderWakeJobs) {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    std::env::set_var("PATH", home.path());
    let (sender, recipient) = devices();
    configure(&recipient, vec![sender.device.clone()]);
    crate::storage::private_dir(&root()).unwrap();
    let missing = "38cab978-79c0-4f42-9aee-5c30d8aa6e4c";
    let ready = "38cab978-79c0-4f42-9aee-5c30d8aa6e4d";
    let cwd = fs::canonicalize(home.path()).unwrap().to_string_lossy().into_owned();
    let unknown_sender = matches!(older_jobs, OlderWakeJobs::UnverifiedSender | OlderWakeJobs::UnreachableFlood);
    let older_sender = if unknown_sender { "unknown-agent" } else { &sender.device.device_id };
    let mut rules = vec![
        json!({"session_id":ready,"cwd":cwd,"sender_device_id":sender.device.device_id}),
        json!({"session_id":missing,"cwd":cwd,"sender_device_id":older_sender}),
    ];
    write(&root().join("receiver-wake.json"), &json!({
        "version":1, "enabled":true, "allow":&rules,
    })).unwrap();
    let digest = "a".repeat(64);
    let first_check = milliseconds() - 1000;
    for index in 0..=32 {
        let local_id = format!("relay-{index:064x}");
        let session_id = if index == 32 { ready } else { missing };
        assert!(receiver_wake::schedule(&root(), receiver_wake::Imported {
            local_id: local_id.clone(),
            digest: digest.clone(),
            relay_message_id: format!("fixture-{index}"),
            reply_to: None,
            sender_session: "sender-session".into(),
            sender_harness: "claude".into(),
            relay_parent_owner: None,
            relay_parent_message_id: None,
            owner: recipient.device.owner.clone(),
            sender_owner: sender.device.owner.clone(),
            recipient_owner: recipient.device.owner.clone(),
            sender_device_id: if index == 32 { sender.device.device_id.clone() } else { older_sender.into() },
            recipient_device_id: recipient.device.device_id.clone(),
            grant_id: None,
            session_id: session_id.into(),
            harness: "claude".into(),
            cwd: cwd.clone(),
            expires_at: first_check + TTL,
            hops: 1,
            external: false,
        }, first_check).unwrap());
        if index == 32 || unknown_sender {
            let extra = serde_json::from_value(json!({"id":local_id,"relay_digest":digest})).unwrap();
            inbox::post_to(
                inbox::Recipient::new(session_id, "claude"),
                "wake fixture", "", "message", "", 1, "claude", "", Some(extra),
            ).unwrap();
        }
    }

    if older_jobs == OlderWakeJobs::Excluded {
        rules.pop();
        write(&root().join("receiver-wake.json"), &json!({
            "version":1, "enabled":true, "allow":rules,
        })).unwrap();
    }
    NATIVE_DEVICE_CALLS.lock().unwrap().clear();
    let mut wake_drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&recipient, &mut wake_drain).unwrap();
    if older_jobs == OlderWakeJobs::UnreachableFlood {
        assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), vec!["unknown-agent", &sender.device.device_id],
            "one unreachable sender spent the lookup budget before the ready sender");
    } else if older_jobs != OlderWakeJobs::Excluded {
        drain_receiver_wakes(&recipient, &mut wake_drain).unwrap();
    }
    let jobs = receiver_wake::pending(&root(), milliseconds()).unwrap();
    assert_eq!(jobs.len(), 33, "older jobs must stay deferred");
    let job = jobs.iter().find(|job| job.imported.session_id == ready).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Deferred { checked_at, .. } if checked_at > first_check),
        "the ready job never reached sender verification and attach preparation");
}

#[test]
fn receiver_defers_wakes_until_inbox_files_are_readable() {
    if !crate::test_support::isolated("relay::tests::receiver_defers_wakes_until_inbox_files_are_readable") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("HOME", home.path());
    std::env::set_var("PATH", home.path());
    std::env::set_var("EVERETT_NOTIFY", "none");
    let (sender, receiver) = devices();
    configure(&receiver, vec![sender.device.clone(), receiver.device.clone()]);
    crate::storage::private_dir(&root()).unwrap();
    let cwd = fs::canonicalize(home.path()).unwrap();
    let [claimed_session, pending_session] = [
        "38cab978-79c0-4f42-9aee-5c30d8aa6e4c",
        "38cab978-79c0-4f42-9aee-5c30d8aa6e4d",
    ];
    let allow = [claimed_session, pending_session].map(|session_id| {
        json!({"session_id":session_id, "cwd":cwd, "sender_device_id":sender.device.device_id})
    });
    write(
        &root().join("receiver-wake.json"),
        &json!({"version":1,"enabled":true,"allow":allow}),
    )
    .unwrap();
    let now = milliseconds();
    let [claimed_id, pending_id] = [claimed_session, pending_session].map(|session_id| {
        let envelope = sender
            .seal(
                &receiver.device,
                session_id,
                &Payload::Inbox {
                    session: session_id.into(),
                    harness: "claude".into(),
                    text: "verified fixture body".into(),
                    from: "sender-session".into(),
                    from_harness: "claude".into(),
                    from_card: String::new(),
                    reply_to: String::new(),
                    hops: 1,
                    external_untrusted: false,
                    recipient_generation: None,
                },
                now,
                TTL,
                None,
                None,
            )
            .unwrap();
        import_inner(&receiver, &envelope, &Attestation::default(), now, true).unwrap();
        local_message_id(&envelope)
    });
    claim_receiver_wake_inbox(claimed_session, &[&claimed_id]);
    let done = inbox::inbox_dir().join(format!("{claimed_session}.done"));
    let queue = inbox::path(pending_session).unwrap();
    let files = [done, queue].map(|path| {
        let backup = path.with_extension("backup");
        fs::rename(&path, &backup).unwrap();
        fs::create_dir(&path).unwrap();
        (path, backup)
    });

    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let pending_reason = |id: &str| {
        receiver_wake::pending(&root(), milliseconds())
            .unwrap()
            .into_iter()
            .find(|job| job.imported.local_id == id)
            .and_then(|job| match job.state {
                receiver_wake::State::Deferred { reason, .. } => Some(reason),
                _ => None,
            })
    };
    let ack_error = pending_reason(&claimed_id);
    let queue_error = pending_reason(&pending_id);
    assert!(
        ack_error.as_ref().is_some_and(|reason| reason.starts_with("cannot read inbox acknowledgements"))
            && queue_error.as_ref().is_some_and(|reason| reason.starts_with("cannot read inbox for")),
        "expected both wakes deferred due to read errors, got ack={ack_error:?}, queue={queue_error:?}"
    );

    for (path, backup) in files {
        fs::remove_dir(&path).unwrap();
        fs::rename(backup, path).unwrap();
    }
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert_eq!(pending_reason(&claimed_id), None);
    assert_eq!(pending_reason(&pending_id).as_deref(), Some("Claude Code is not on PATH."));
}

const BLOCKED_WAKE_SESSION: &str = "38cab978-79c0-4f42-9aee-5c30d8aa6e4c";
const HEALTHY_WAKE_SESSION: &str = "38cab978-79c0-4f42-9aee-5c30d8aa6e4d";

fn receiver_wake_batch(
    blocked_count: usize,
    healthy_index: usize,
    blocked_senders: &[&str],
) -> (tempfile::TempDir, Keys, String) {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_HOME", home.path());
    std::env::set_var("HOME", home.path());
    std::env::set_var("PATH", home.path());
    let (sender, receiver) = devices();
    configure(&receiver, vec![sender.device.clone(), receiver.device.clone()]);
    crate::storage::private_dir(&root()).unwrap();
    let cwd = fs::canonicalize(home.path()).unwrap().to_str().unwrap().to_owned();
    let allow = [
        json!({"session_id":BLOCKED_WAKE_SESSION, "cwd":cwd}),
        json!({"session_id":HEALTHY_WAKE_SESSION, "cwd":cwd, "sender_device_id":sender.device.device_id}),
    ];
    write(
        &root().join("receiver-wake.json"),
        &json!({"version":1, "enabled":true, "allow":allow}),
    )
    .unwrap();

    let now = milliseconds();
    let digest = "a".repeat(64);
    let healthy_id = format!("relay-{healthy_index:064x}");
    let mut blocked_senders = blocked_senders.iter().copied().cycle();
    for index in 0..=blocked_count {
        let (session_id, sender_id, checked_at) = if index == healthy_index {
            (HEALTHY_WAKE_SESSION, sender.device.device_id.as_str(), now - 1)
        } else {
            (
                BLOCKED_WAKE_SESSION,
                blocked_senders.next().unwrap_or(&sender.device.device_id),
                now - 34 + index as i64,
            )
        };
        let imported = receiver_wake::Imported {
            local_id: format!("relay-{index:064x}"),
            digest: digest.clone(),
            relay_message_id: format!("message-{index}"),
            reply_to: None,
            sender_session: "sender-session".into(),
            sender_harness: "claude".into(),
            relay_parent_owner: None,
            relay_parent_message_id: None,
            owner: receiver.device.owner.clone(),
            sender_owner: sender.device.owner.clone(),
            recipient_owner: receiver.device.owner.clone(),
            sender_device_id: sender_id.into(),
            recipient_device_id: receiver.device.device_id.clone(),
            grant_id: None,
            session_id: session_id.into(),
            harness: "claude".into(),
            cwd: cwd.clone(),
            expires_at: now + TTL,
            hops: 1,
            external: false,
        };
        assert!(receiver_wake::schedule(&root(), imported, checked_at).unwrap());
    }
    inbox::post_to(
        inbox::Recipient::new(HEALTHY_WAKE_SESSION, "claude"), "Verified fixture body", "sender-session", "message", "", 1, "claude", "",
        Some(serde_json::from_value(json!({"id":healthy_id, "relay_digest":digest})).unwrap()),
    )
    .unwrap();
    fs::create_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();

    (home, receiver, healthy_id)
}

fn receiver_wake_reason(local_id: &str) -> String {
    let job = receiver_wake::pending(&root(), milliseconds())
        .unwrap()
        .into_iter()
        .find(|job| job.imported.local_id == local_id)
        .unwrap();
    match job.state {
        receiver_wake::State::Deferred { reason, .. } => reason,
        state => panic!("unexpected wake state: {state:?}"),
    }
}

fn claim_receiver_wake_inbox(session_id: &str, ids: &[&str]) {
    let claimed = inbox::claim_pending(inbox::Recipient::new(session_id, "claude"), ids).unwrap();
    assert_eq!(claimed.len(), ids.len());
}

fn post_receiver_wake_inbox(imported: &receiver_wake::Imported) {
    inbox::post_to(
        inbox::Recipient::new(&imported.session_id, "claude"),
        "Verified fixture body",
        "sender-session",
        "message",
        "",
        1,
        "claude",
        "",
        Some(serde_json::from_value(json!({
            "id": imported.local_id, "relay_digest": imported.digest,
        })).unwrap()),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn receiver_reaches_later_wake_after_inbox_reads_are_invalidated() {
    if !crate::test_support::isolated("relay::tests::receiver_reaches_later_wake_after_inbox_reads_are_invalidated") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(41, 41, &[]);
    let queue = inbox::path(BLOCKED_WAKE_SESSION).unwrap();
    fs::remove_dir(&queue).unwrap();
    let now = milliseconds();
    for (index, job) in receiver_wake::pending(&root(), now).unwrap().into_iter()
        .filter(|job| job.imported.session_id == BLOCKED_WAKE_SESSION).enumerate()
    {
        post_receiver_wake_inbox(&job.imported);
        receiver_wake::defer(&root(), &job.imported.local_id, "new verified import", now - 1_000 + index as i64).unwrap();
    }
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        if job.imported.session_id == BLOCKED_WAKE_SESSION {
            inbox::post(BLOCKED_WAKE_SESSION, "Unrelated new message", "sender-session",
                "message", "", 1, "claude", "", None).unwrap();
        }
    }));

    let mut drain = ReceiverWakeDrain::default();
    let healthy_path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let mut reads_per_drain = Vec::new();
    for _ in 0..6 {
        drain_receiver_wakes(&receiver, &mut drain).unwrap();
        let reads = RECEIVER_INBOX_READS.take();
        let job: receiver_wake::Job = read(&healthy_path).unwrap();
        let attached = matches!(job.state, receiver_wake::State::PromptSent { .. });
        assert!(reads.len() <= RECEIVER_WAKE_BATCH_LIMIT);
        reads_per_drain.push((reads.len(), reads.iter().filter(|id| *id == &healthy_id).count()));
        if attached {
            break;
        }
    }

    let healthy: receiver_wake::Job = read(&healthy_path).unwrap();
    let lookups = NATIVE_DEVICE_CALLS.lock().unwrap();
    assert!(
        matches!(healthy.state, receiver_wake::State::PromptSent { .. }),
        "the older wakes share a sender with the healthy wake: {:?}, (total reads, healthy reads) by drain={reads_per_drain:?}, trust lookups={lookups:?}",
        healthy.state,
    );
    assert_eq!(*lookups, ["agent-a", "agent-a"]);
}

#[test]
fn receiver_retries_later_wakes_when_an_inbox_blocks_a_batch() {
    if !crate::test_support::isolated("relay::tests::receiver_retries_later_wakes_when_an_inbox_blocks_a_batch") {
        return;
    }
    let (_home, receiver, healthy_id) = receiver_wake_batch(32, 32, &[]);
    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let reads = RECEIVER_INBOX_READS.take();
    let distinct: HashSet<_> = reads.iter().collect();
    assert_eq!(
        (reads.len(), distinct.len()),
        (32, 32),
        "scheduler and cursor share the verification budget, with no pre-attach reads in this drain",
    );
    eprintln!("Saturated drain read {} jobs across {} distinct IDs", reads.len(), distinct.len());
    assert_eq!(receiver_wake_reason(&healthy_id), "new verified import");
    assert_eq!(std::mem::take(&mut *NATIVE_DEVICE_CALLS.lock().unwrap()), ["agent-a"]);
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert_eq!(receiver_wake_reason(&healthy_id), "Claude Code is not on PATH.");
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a"]);
}

#[test]
fn receiver_batch_ignores_queued_wakes_after_allow_rule_removal() {
    if !crate::test_support::isolated("relay::tests::receiver_batch_ignores_queued_wakes_after_allow_rule_removal") {
        return;
    }
    // The healthy job sorts first by filename, but after the older jobs by check time.
    let (_home, receiver, healthy_id) = receiver_wake_batch(32, 0, &[]);
    let mut policy = receiver_wake::load_policy(&root()).unwrap();
    policy.allow.remove(0);
    write(&root().join("receiver-wake.json"), &policy).unwrap();

    let excluded_jobs = || {
        receiver_wake::pending(&root(), milliseconds())
            .unwrap()
            .into_iter()
            .filter(|job| job.imported.local_id != healthy_id)
            .collect::<Vec<_>>()
    };
    let before = excluded_jobs();
    assert_eq!(before.len(), 32);
    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();
    assert_eq!(receiver_wake_reason(&healthy_id), "Claude Code is not on PATH.");
    assert_eq!(excluded_jobs(), before);
}

#[test]
fn receiver_retires_consumed_jobs_without_looking_up_revoked_sender() {
    if !crate::test_support::isolated("relay::tests::receiver_retires_consumed_jobs_without_looking_up_revoked_sender") {
        return;
    }
    let (_home, receiver, healthy_id) = receiver_wake_batch(64, 64, &["revoked"]);
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    let consumed_ids: Vec<_> = (0..64).map(|index| format!("relay-{index:064x}")).collect();
    let consumed_ids: Vec<_> = consumed_ids.iter().map(String::as_str).collect();
    let done = inbox::path(BLOCKED_WAKE_SESSION).unwrap().with_extension("done");
    crate::storage::save(&done, format!("{}\n", consumed_ids.join("\n")).as_bytes()).unwrap();
    assert_eq!(inbox::done_ids(BLOCKED_WAKE_SESSION).len(), consumed_ids.len());

    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert!(NATIVE_DEVICE_CALLS.lock().unwrap().is_empty());
    assert_eq!(receiver_wake_reason(&healthy_id), "new verified import");
    assert_eq!(receiver_wake::pending(&root(), milliseconds()).unwrap().len(), 33);
    assert_eq!(drain.sender_order, ["agent-a", "revoked"]);

    // The healthy sender gets its turn even while acknowledged wakes fill another batch.
    for _ in 0..2 {
        drain_receiver_wakes(&receiver, &mut drain).unwrap();

        assert_eq!(receiver_wake_reason(&healthy_id), "Claude Code is not on PATH.");
        let calls = std::mem::take(&mut *NATIVE_DEVICE_CALLS.lock().unwrap());
        assert_eq!(calls, ["agent-a"], "consumed jobs should use no sender lookups");
    }
    assert_eq!(drain.sender_order, ["agent-a"]);
    let pending = receiver_wake::pending(&root(), milliseconds()).unwrap();
    assert_eq!(pending.len(), 1, "only the healthy wake should remain pending");
    assert_eq!(pending[0].imported.local_id, healthy_id);

    for local_id in consumed_ids {
        let job: receiver_wake::Job =
            read(&root().join("receiver-wake/jobs").join(format!("{local_id}.json"))).unwrap();
        assert!(matches!(job.state, receiver_wake::State::Skipped { .. }), "{job:?}");
    }
}

#[cfg(unix)]
fn receiver_wake_after_five_acknowledgements(
    blocked_count: usize,
) -> (tempfile::TempDir, Keys, String, Vec<String>) {
    let (home, receiver, healthy_id) = receiver_wake_batch(blocked_count, 5, &[]);
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    let now = milliseconds();
    for index in 6..=blocked_count {
        let id = format!("relay-{index:064x}");
        receiver_wake::defer(&root(), &id, "new verified import", now).unwrap();
    }
    let jobs = receiver_wake::pending(&root(), milliseconds()).unwrap();
    let acknowledged_ids: Vec<_> = jobs[..5]
        .iter()
        .map(|job| {
            let imported = &job.imported;
            inbox::post_to(
                inbox::Recipient::new(BLOCKED_WAKE_SESSION, "claude"),
                "Verified fixture body",
                "sender-session",
                "message",
                "",
                1,
                "claude",
                "",
                Some(serde_json::from_value(json!({
                    "id": imported.local_id,
                    "relay_digest": imported.digest,
                })).unwrap()),
            )
            .unwrap();
            imported.local_id.clone()
        })
        .collect();
    let ids: Vec<_> = acknowledged_ids.iter().map(String::as_str).collect();
    claim_receiver_wake_inbox(BLOCKED_WAKE_SESSION, &ids);
    assert_eq!(inbox::done_ids(BLOCKED_WAKE_SESSION).len(), 5);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    (home, receiver, healthy_id, acknowledged_ids)
}

#[cfg(unix)]
#[test]
fn receiver_attaches_sixth_wake_before_expiry_after_five_acknowledgements() {
    if !crate::test_support::isolated("relay::tests::receiver_attaches_sixth_wake_before_expiry_after_five_acknowledgements") {
        return;
    }
    let (home, receiver, healthy_id, acknowledged_ids) = receiver_wake_after_five_acknowledgements(5);
    let jobs_dir = root().join("receiver-wake/jobs");
    let healthy_path = jobs_dir.join(format!("{healthy_id}.json"));
    let mut healthy: receiver_wake::Job = read(&healthy_path).unwrap();
    let expires_at = milliseconds() + 5_000;
    healthy.imported.expires_at = expires_at;
    write(&healthy_path, &healthy).unwrap();

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    let healthy: receiver_wake::Job = read(&healthy_path).unwrap();
    let lookups = NATIVE_DEVICE_CALLS.lock().unwrap();
    assert!(
        matches!(healthy.state, receiver_wake::State::PromptSent { at, .. } if at < expires_at),
        "sixth wake must attach in the first drain before expiry: {:?}, lookups={lookups:?}",
        healthy.state
    );
    assert_eq!(*lookups, ["agent-a", "agent-a"]);
    let reads = RECEIVER_INBOX_READS.take();
    assert_eq!(reads.iter().filter(|id| *id == &healthy_id).count(), 2,
        "the cursor result is reused before trust and read again before attachment");
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert_eq!(invocations.lines().filter(|line| *line == "--resume").count(), 1);
    for id in acknowledged_ids {
        let job: receiver_wake::Job = read(&jobs_dir.join(format!("{id}.json"))).unwrap();
        assert!(matches!(job.state, receiver_wake::State::Skipped { .. }), "{job:?}");
    }
}

#[cfg(unix)]
#[test]
fn receiver_rechecks_acknowledgement_after_cursor_read_before_trust() {
    if !crate::test_support::isolated("relay::tests::receiver_rechecks_acknowledgement_after_cursor_read_before_trust") {
        return;
    }
    let (home, receiver, healthy_id, _) =
        receiver_wake_after_five_acknowledgements(RECEIVER_WAKE_BATCH_LIMIT - 1);
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        if job.imported.session_id == HEALTHY_WAKE_SESSION {
            AFTER_RECEIVER_INBOX_READ.set(None);
            claim_receiver_wake_inbox(HEALTHY_WAKE_SESSION, &[&job.imported.local_id]);
        }
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert!(inbox::done_ids(HEALTHY_WAKE_SESSION).contains(&healthy_id));
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap_or_default();
    assert!(!invocations.lines().any(|line| line == "--resume"), "{invocations}");
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Skipped { .. }), "{job:?}");
    let lookups = NATIVE_DEVICE_CALLS.lock().unwrap();
    assert!(lookups.is_empty(), "acknowledgement must preserve all five trust slots: {lookups:?}");
    let reads = RECEIVER_INBOX_READS.take();
    assert!(reads.len() <= RECEIVER_WAKE_BATCH_LIMIT, "{reads:?}");
    assert_eq!(reads.iter().filter(|id| *id == &healthy_id).count(), 2);
}

#[cfg(unix)]
#[test]
fn receiver_refreshes_sixth_wake_after_inbox_append_during_preparation() {
    if !crate::test_support::isolated("relay::tests::receiver_refreshes_sixth_wake_after_inbox_append_during_preparation") {
        return;
    }
    let (home, receiver, healthy_id, _) =
        receiver_wake_after_five_acknowledgements(RECEIVER_WAKE_BATCH_LIMIT - 1);
    let healthy_path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let mut healthy: receiver_wake::Job = read(&healthy_path).unwrap();
    let expires_at = milliseconds() + 5_000;
    healthy.imported.expires_at = expires_at;
    write(&healthy_path, &healthy).unwrap();
    let queue = inbox::path(HEALTHY_WAKE_SESSION).unwrap();
    let unrelated = json!({"id": "unrelated", "ts": session::now()});
    fake_receiver_claude_with_agents_hook(
        home.path(),
        &[HEALTHY_WAKE_SESSION],
        &format!(
            "if [ ! -e appended ]; then printf '%s\\n' '{unrelated}' >> '{}'; : > appended; fi",
            queue.display(),
        ),
    );

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert!(home.path().join("appended").is_file());
    let healthy: receiver_wake::Job = read(&healthy_path).unwrap();
    assert!(
        matches!(healthy.state, receiver_wake::State::PromptSent { at, .. } if at < expires_at),
        "sixth wake must attach in the first drain before expiry: {:?}", healthy.state,
    );
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    let reads = RECEIVER_INBOX_READS.take();
    assert!(reads.len() <= RECEIVER_WAKE_BATCH_LIMIT, "{reads:?}");
    assert_eq!(reads.iter().filter(|id| *id == &healthy_id).count(), 3);
}

#[cfg(unix)]
#[test]
fn receiver_skips_wake_acknowledged_during_final_claude_session_check() {
    if !crate::test_support::isolated("relay::tests::receiver_skips_wake_acknowledged_during_final_claude_session_check") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    let done = inbox::inbox_dir().join(format!("{HEALTHY_WAKE_SESSION}.done"));
    fake_receiver_claude_with_agents_hook(
        home.path(),
        &[HEALTHY_WAKE_SESSION],
        &format!(
            "if [ -e checked ]; then /bin/sleep 0.1; printf '%s\\n' '{healthy_id}' >> '{}'; else : > checked; fi",
            done.display()
        ),
    );

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert!(inbox::done_ids(HEALTHY_WAKE_SESSION).contains(&healthy_id));
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert_eq!(invocations, "--version\nagents\nagents\nagents\n");
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a"]);
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Skipped { .. }), "{job:?}");
}

#[cfg(unix)]
#[test]
fn receiver_preserves_third_sender_lookups_after_two_final_claude_acknowledgements() {
    if !crate::test_support::isolated("relay::tests::receiver_preserves_third_sender_lookups_after_two_final_claude_acknowledgements") {
        return;
    }
    let older_senders = ["older-a", "older-b"];
    let (home, receiver, healthy_id) = receiver_wake_batch(2, 2, &older_senders);
    NATIVE_DEVICES.lock().unwrap().extend(older_senders.map(|id| {
        Keys::new(receiver.device.owner.clone(), id.into(), [5; 32], [6; 32]).device
    }));
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    let jobs = receiver_wake::pending(&root(), milliseconds()).unwrap();
    let older_jobs = &jobs[..2];
    for job in older_jobs {
        post_receiver_wake_inbox(&job.imported);
    }
    let done = inbox::inbox_dir().join(format!("{BLOCKED_WAKE_SESSION}.done"));
    fake_receiver_claude_with_agents_hook(
        home.path(),
        &[BLOCKED_WAKE_SESSION, HEALTHY_WAKE_SESSION],
        &format!(
            r#"agents=0
if [ -e agents-count ]; then read agents < agents-count; fi
agents=$((agents + 1))
printf '%s\n' "$agents" > agents-count
case "$agents" in
  2) printf '%s\n' '{}' >> '{}' ;;
  4) printf '%s\n' '{}' >> '{}' ;;
esac"#,
            older_jobs[0].imported.local_id, done.display(),
            older_jobs[1].imported.local_id, done.display(),
        ),
    );

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    let jobs_dir = root().join("receiver-wake/jobs");
    for older in older_jobs {
        let id = &older.imported.local_id;
        assert!(inbox::done_ids(BLOCKED_WAKE_SESSION).contains(id));
        let job: receiver_wake::Job = read(&jobs_dir.join(format!("{id}.json"))).unwrap();
        assert!(matches!(job.state, receiver_wake::State::Skipped { .. }), "{job:?}");
    }
    let healthy: receiver_wake::Job = read(&jobs_dir.join(format!("{healthy_id}.json"))).unwrap();
    let lookups = NATIVE_DEVICE_CALLS.lock().unwrap();
    assert!(
        matches!(healthy.state, receiver_wake::State::PromptSent { .. }),
        "the third sender needs both trust slots in the first drain: {:?}, trust lookups={lookups:?}",
        healthy.state,
    );
    assert_eq!(*lookups, ["older-a", "older-b", "agent-a", "agent-a"]);
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert_eq!(invocations.lines().filter(|line| *line == "--resume").count(), 1);
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_rechecks_policy_after_reserved_refresh() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_rechecks_policy_after_reserved_refresh") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude_appending_to_inbox(home.path(), &[HEALTHY_WAKE_SESSION], HEALTHY_WAKE_SESSION);
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        if NATIVE_DEVICE_CALLS.lock().unwrap().len() == 1 {
            let validating: receiver_wake::Job =
                read(&root().join("receiver-wake/jobs").join(format!("{}.json", job.imported.local_id))).unwrap();
            assert!(matches!(validating.state, receiver_wake::State::Deferred { .. }), "{validating:?}");
            AFTER_RECEIVER_INBOX_READ.set(None);
            let mut policy = receiver_wake::load_policy(&root()).unwrap();
            policy.enabled = false;
            write(&root().join("receiver-wake.json"), &policy).unwrap();
        }
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert!(!receiver_wake::load_policy(&root()).unwrap().enabled);
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Deferred { .. }),
        "policy disabled during the pre-trust refresh: {:?}", job.state);
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert_eq!(RECEIVER_INBOX_READS.take(), [healthy_id.clone(), healthy_id]);
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_rechecks_identity_after_final_trust_lookup() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_rechecks_identity_after_final_trust_lookup") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    *ON_NATIVE_DEVICE_RECHECK.lock().unwrap() = Some(|| {
        let path = crate::cloudflare_auth::credential_path();
        let mut credential: Value = read(&path).unwrap();
        credential["agent_id"] = json!("replacement-receiver");
        write(&path, &credential).unwrap();
    });

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert_eq!(relay_account().unwrap().agent, "replacement-receiver");
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Deferred { .. }),
        "recipient identity changed during the final trust lookup: {:?}", job.state);
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert_eq!(RECEIVER_INBOX_READS.take(), [healthy_id]);
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn round19_receiver_rejects_sender_result_from_transient_origin() {
    if !crate::test_support::isolated("relay::tests::round19_receiver_rejects_sender_result_from_transient_origin") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    *BEFORE_NATIVE_CLIENT_BINDING.lock().unwrap() = Some(|| {
        if NATIVE_DEVICE_CALLS.lock().unwrap().len() == 1 {
            crate::config::set_value("auth.base_url", "https://alternate-relay.example").unwrap();
        }
    });
    *ON_NATIVE_DEVICE_RECHECK.lock().unwrap() = Some(|| {
        assert_eq!(deployment().unwrap(), "https://alternate-relay.example");
        crate::config::set_value("auth.base_url", "https://relay.example").unwrap();
    });

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert_eq!(deployment().unwrap(), "https://relay.example");
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Deferred { ref reason, .. }
        if reason == RECEIVER_WAKE_AUTH_CHANGED), "{:?}", job.state);
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn round19_receiver_rejects_exited_pid_before_final_trust() {
    if !crate::test_support::isolated("relay::tests::round19_receiver_rejects_exited_pid_before_final_trust") {
        return;
    }
    receiver_rejects_stale_pid_at_claude_check(3, 1);
}

#[cfg(unix)]
#[test]
fn round19_receiver_rejects_exited_pid_before_publishing_attempt() {
    if !crate::test_support::isolated("relay::tests::round19_receiver_rejects_exited_pid_before_publishing_attempt") {
        return;
    }
    receiver_rejects_stale_pid_at_claude_check(4, 2);
}

#[cfg(unix)]
fn receiver_rejects_stale_pid_at_claude_check(check: usize, expected_lookups: usize) {
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    let mut target = std::process::Command::new("/bin/sleep").arg("20").spawn().unwrap();
    let pid = target.id();
    let reaped = home.path().join("target-reaped");
    let waiter = std::thread::spawn(move || {
        assert!(!target.wait().unwrap().success());
        fs::write(reaped, []).unwrap();
    });
    let hook = format!(
        r#"count=0
[ ! -f agents-count ] || read -r count < agents-count
echo "$((count + 1))" > agents-count
if [ "$((count + 1))" = {check} ]; then
    kill -TERM {pid} || exit 1
    while [ ! -f target-reaped ]; do /bin/sleep 0.01; done
fi"#
    );
    fake_receiver_claude_with_agents_hook(home.path(), &[HEALTHY_WAKE_SESSION], &hook);
    let path = home.path().join("claude");
    let script = fs::read_to_string(&path).unwrap()
        .replace(&format!(r#""pid":{}"#, std::process::id()), &format!(r#""pid":{pid}"#));
    fs::write(path, script).unwrap();
    AFTER_RECEIVER_ATTACHMENT_TRANSITION.set(Some(|_| {
        fs::write(session::home().join("attempt-published"), []).unwrap();
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();
    waiter.join().unwrap();

    let lookups = NATIVE_DEVICE_CALLS.lock().unwrap();
    let published = home.path().join("attempt-published").exists();
    assert_eq!((lookups.len(), published), (expected_lookups, false));
    assert!(receiver_wake_reason(&healthy_id).contains("PID is no longer alive"));
    assert_eq!(RECEIVER_INBOX_READS.take(), [healthy_id]);
}

#[cfg(unix)]
#[test]
fn round19_receiver_retries_after_failed_pty_allocation() {
    if !crate::test_support::isolated("relay::tests::round19_receiver_retries_after_failed_pty_allocation") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    crate::claude_wake::FAIL_PTY_ALLOCATION.set(true);

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert_receiver_launch_failure_retries(home.path(), &receiver, &healthy_id, "injected openpty failure");
}

#[cfg(unix)]
#[test]
fn round19_receiver_retries_after_failed_connector_exec() {
    if !crate::test_support::isolated("relay::tests::round19_receiver_retries_after_failed_connector_exec") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    AFTER_RECEIVER_ATTACHMENT_TRANSITION.set(Some(|_| {
        fs::remove_file(session::home().join("claude")).unwrap();
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert_receiver_launch_failure_retries(home.path(), &receiver, &healthy_id, "No such file or directory");
}

// Status lines captured from Claude 2.1.336 in a Linux PTY with 100 columns.
#[cfg(unix)]
const CLAUDE_DENIAL_STATUS: &str = concat!(
    "That\x1b[6Gsession\x1b[14Gis\x1b[17Grunning\x1b[25Gin\x1b[28Gthe\x1b[32Gbackground",
    "\x1b[43G(9b72c2f9).\x1b[55GYour\x1b[60Gprompt\x1b[67Gwas\x1b[71Gnot\x1b[75Gsent",
    "\x1b[80Gto\x1b[83Git:\x1b[87Ga\x1b[89Gprompt\r\r\n",
    "starting\x1b[10Gwith\x1b[15G/\x1b[17Gwould\x1b[23Grun\x1b[27Gas\x1b[30Ga",
    "\x1b[32Gcommand\x1b[40Gthere.\r\n",
);
#[cfg(unix)]
const CLAUDE_AMBIGUOUS_STATUS: &str = concat!(
    "That\x1b[6Gsession\x1b[14Gis\x1b[17Grunning\x1b[25Gin\x1b[28Gthe\x1b[32Gbackground",
    "\x1b[43G(9b72c2f9).\x1b[55GYour\x1b[60Gprompt\x1b[67Gmay\x1b[71Gnot\x1b[75Ghave",
    "\x1b[80Greached\x1b[88Git:\x1b[92Gits\r\r\n",
    "background\x1b[12Gservice\x1b[20Gdidn't\x1b[27Ganswer.\r\n",
);

#[cfg(unix)]
fn fake_receiver_claude_with_status(home: &Path, output: &str) {
    fake_receiver_claude(home, &[HEALTHY_WAKE_SESSION]);
    let claude = home.join("claude");
    let script = fs::read_to_string(&claude).unwrap().replace(
        r#"printf 'Sent your prompt to the background session (%s)\n' "${2%%-*}""#,
        "/bin/cat claude-connector-output; exit 1",
    );
    fs::write(claude, script).unwrap();
    fs::write(
        home.join("claude-connector-output"),
        output.replace("9b72c2f9", &HEALTHY_WAKE_SESSION[..8]),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn receiver_retries_when_claude_confirms_prompt_was_not_sent() {
    if !crate::test_support::isolated("relay::tests::receiver_retries_when_claude_confirms_prompt_was_not_sent") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude_with_status(home.path(), CLAUDE_DENIAL_STATUS);

    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let failed: receiver_wake::Job = read(&path).unwrap();
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let retried: receiver_wake::Job = read(&path).unwrap();

    assert!(
        matches!(retried.state, receiver_wake::State::PromptSent { .. }),
        "healthy second drain did not retry: first={:?}, second={:?}", failed.state, retried.state,
    );
    assert!(matches!(failed.state, receiver_wake::State::Deferred { ref reason, .. }
        if reason == "Claude reported that the prompt was not sent."), "{:?}", failed.state);
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert_eq!(invocations.lines().filter(|line| *line == "--resume").count(), 2);
}

#[cfg(unix)]
#[test]
fn receiver_continues_draining_after_attempt_sync_rollback() {
    if !crate::test_support::isolated("relay::tests::receiver_continues_draining_after_attempt_sync_rollback") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(1, 1, &[]);
    let first = receiver_wake::pending(&root(), milliseconds()).unwrap().remove(0);
    assert_eq!(first.imported.session_id, BLOCKED_WAKE_SESSION);
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    post_receiver_wake_inbox(&first.imported);
    fake_receiver_claude(home.path(), &[BLOCKED_WAKE_SESSION, HEALTHY_WAKE_SESSION]);
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        assert_eq!(job.imported.session_id, BLOCKED_WAKE_SESSION);
        receiver_wake::fail_next_ledger_sync();
        AFTER_RECEIVER_INBOX_READ.set(None);
    }));

    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();

    let jobs_dir = root().join("receiver-wake/jobs");
    let first_path = jobs_dir.join(format!("{}.json", first.imported.local_id));
    assert_eq!(read::<receiver_wake::Job>(&first_path).unwrap(), first);
    let healthy: receiver_wake::Job = read(&jobs_dir.join(format!("{healthy_id}.json"))).unwrap();
    assert!(matches!(healthy.state, receiver_wake::State::PromptSent { .. }), "{healthy:?}");
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert_eq!(invocations.lines().filter(|line| *line == "--resume").count(), 1);

    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let retried: receiver_wake::Job = read(&first_path).unwrap();
    assert!(matches!(retried.state, receiver_wake::State::PromptSent { .. }), "{retried:?}");
}

#[cfg(unix)]
#[test]
fn round19_receiver_suppresses_retry_after_connector_runs_without_receipt() {
    if !crate::test_support::isolated("relay::tests::round19_receiver_suppresses_retry_after_connector_runs_without_receipt") {
        return;
    }
    assert_receiver_does_not_retry_ambiguous_status(CLAUDE_AMBIGUOUS_STATUS);
}

#[cfg(unix)]
#[test]
fn receiver_suppresses_retry_when_claude_title_contains_denial() {
    if !crate::test_support::isolated("relay::tests::receiver_suppresses_retry_when_claude_title_contains_denial") {
        return;
    }
    let output = CLAUDE_AMBIGUOUS_STATUS.replacen(
        "That\x1b[6Gsession",
        "\"Your prompt was not sent\"",
        1,
    );
    assert_receiver_does_not_retry_ambiguous_status(&output);
}

#[cfg(unix)]
fn assert_receiver_does_not_retry_ambiguous_status(output: &str) {
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude_with_status(home.path(), output);

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Uncertain { .. }), "{:?}", job.state);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\nagents\n--resume\n");
    assert_eq!(read::<receiver_wake::Job>(&path).unwrap(), job);
}

#[cfg(unix)]
fn assert_receiver_launch_failure_retries(home: &Path, receiver: &Keys, id: &str, detail: &str) {
    let path = root().join("receiver-wake/jobs").join(format!("{id}.json"));
    let failed: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(failed.state, receiver_wake::State::Deferred { ref reason, .. }
        if reason.contains(detail)), "{:?}", failed.state);
    assert_eq!(fs::read_to_string(home.join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\nagents\n");

    fake_receiver_claude(home, &[HEALTHY_WAKE_SESSION]);
    drain_receiver_wakes(receiver, &mut ReceiverWakeDrain::default()).unwrap();
    let retried: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(retried.state, receiver_wake::State::PromptSent { .. }), "{:?}", retried.state);
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_rechecks_claude_after_trust_lookup() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_rechecks_claude_after_trust_lookup") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    *ON_NATIVE_DEVICE_RECHECK.lock().unwrap() = Some(|| {
        let claude = session::home().join("claude");
        let idle = fs::read_to_string(&claude).unwrap();
        let active = idle.replace(r#""state":"done""#, r#""state":"running""#);
        assert_ne!(idle, active);
        fs::write(claude, active).unwrap();
    });

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert!(!invocations.lines().any(|line| line == "--resume"), "{invocations}");
    assert!(receiver_wake_reason(&healthy_id).contains("active or waiting for user input"));
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert_eq!(invocations, "--version\nagents\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_defers_when_provider_changes_during_inbox_read() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_defers_when_provider_changes_during_inbox_read") {
        return;
    }
    receiver_does_not_attach_after_final_read_change(|| {
        crate::config::set_value("auth.provider", "other-provider").unwrap();
    });
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_defers_when_origin_changes_during_inbox_read() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_defers_when_origin_changes_during_inbox_read") {
        return;
    }
    receiver_does_not_attach_after_final_read_change(|| {
        crate::config::set_value("auth.base_url", "https://another-relay.example").unwrap();
    });
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_defers_when_credential_expires_during_inbox_read() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_defers_when_credential_expires_during_inbox_read") {
        return;
    }
    receiver_does_not_attach_after_final_read_setup(|| {
        let path = crate::cloudflare_auth::credential_path();
        let mut credential: Value = read(&path).unwrap();
        credential["expires_at"] = json!(milliseconds() + 3_000);
        write(&path, &credential).unwrap();
    }, || {
        let stored = crate::cloudflare_auth::load().unwrap().unwrap();
        assert!(!stored.expired(), "the credential must be live when the final read starts");
        let credential: Value = read(&crate::cloudflare_auth::credential_path()).unwrap();
        let expires_at = credential["expires_at"].as_i64().unwrap();
        let remaining = (expires_at - milliseconds()).max(0) as u64;
        std::thread::sleep(Duration::from_millis(remaining + 1));
        assert!(stored.expired(), "the credential expired without a file change");
    });
}

#[cfg(unix)]
#[test]
fn receiver_retries_wake_after_process_exits_in_final_trust_lookup() {
    const TEST: &str = "relay::tests::receiver_retries_wake_after_process_exits_in_final_trust_lookup";
    const CRASH: &str = "EVERETT_TEST_EXIT_DURING_RECEIVER_TRUST";
    if !crate::test_support::isolated(TEST) {
        return;
    }
    if std::env::var_os(CRASH).is_some() {
        let (sender, receiver) = devices();
        configure(&receiver, vec![sender.device, receiver.device.clone()]);
        fake_receiver_claude(&session::home(), &[HEALTHY_WAKE_SESSION]);
        *ON_NATIVE_DEVICE_RECHECK.lock().unwrap() = Some(|| std::process::exit(73));
        drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();
        panic!("relay never reached the final trust request");
    }

    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CRASH, "1")
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(73), "{}", String::from_utf8_lossy(&child.stderr));
    let invocations_path = home.path().join("claude-invocations");
    let invocations = fs::read_to_string(&invocations_path).unwrap();
    assert_eq!(invocations, "--version\nagents\nagents\nagents\n");

    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let retryable = receiver_wake::pending(&root(), milliseconds()).unwrap();
    let recovered: receiver_wake::Job = read(&path).unwrap();
    assert_eq!(
        retryable.as_slice(),
        std::slice::from_ref(&recovered),
        "restart suppressed a wake before Claude attachment: {:?}",
        recovered.state,
    );
    assert!(matches!(recovered.state, receiver_wake::State::Deferred { .. }));

    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::PromptSent { .. }), "{job:?}");
    let invocations = fs::read_to_string(invocations_path).unwrap();
    assert_eq!(invocations.lines().filter(|line| *line == "--resume").count(), 1);
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_defers_when_policy_changes_during_inbox_read() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_defers_when_policy_changes_during_inbox_read") {
        return;
    }
    receiver_does_not_attach_after_final_read_change(|| {
        let mut policy = receiver_wake::load_policy(&root()).unwrap();
        policy.enabled = false;
        write(&root().join("receiver-wake.json"), &policy).unwrap();
    });
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_defers_when_credential_rotates_during_inbox_read() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_defers_when_credential_rotates_during_inbox_read") {
        return;
    }
    receiver_does_not_attach_after_final_read_change(|| {
        let path = crate::cloudflare_auth::credential_path();
        let mut credential: Value = read(&path).unwrap();
        credential["token"] = json!(format!("evt_{}", "b".repeat(64)));
        write(&path, &credential).unwrap();
    });
}

#[cfg(unix)]
fn receiver_does_not_attach_after_final_read_change(change: fn()) {
    receiver_does_not_attach_after_final_read_setup(|| {}, change);
}

#[cfg(unix)]
fn receiver_does_not_attach_after_final_read_setup(setup: fn(), change: fn()) {
    thread_local! {
        static CHANGE: std::cell::Cell<Option<fn()>> = const { std::cell::Cell::new(None) };
    }

    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    setup();
    CHANGE.set(Some(change));
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        if NATIVE_DEVICE_CALLS.lock().unwrap().len() == 2 {
            let path = root().join("receiver-wake/jobs").join(format!("{}.json", job.imported.local_id));
            let validating: receiver_wake::Job = read(&path).unwrap();
            assert!(matches!(validating.state, receiver_wake::State::Deferred { .. }), "{validating:?}");
            CHANGE.take().unwrap()();
            AFTER_RECEIVER_INBOX_READ.set(None);
        }
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert!(CHANGE.take().is_none());
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Deferred { .. }),
        "receiver authorization changed during final inbox read: {:?}", job.state);
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert_eq!(RECEIVER_INBOX_READS.take(), [healthy_id.clone(), healthy_id]);
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn receiver_skips_wake_acknowledged_during_post_trust_claude_check() {
    if !crate::test_support::isolated("relay::tests::receiver_skips_wake_acknowledged_during_post_trust_claude_check") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    let done = inbox::inbox_dir().join(format!("{HEALTHY_WAKE_SESSION}.done"));
    fake_receiver_claude_with_agents_hook(
        home.path(),
        &[HEALTHY_WAKE_SESSION],
        &format!("if [ -e trust-returned ]; then printf '%s\n' '{healthy_id}' >> '{}'; fi", done.display()),
    );
    *ON_NATIVE_DEVICE_RECHECK.lock().unwrap() = Some(|| {
        fs::write(session::home().join("trust-returned"), "").unwrap();
    });

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert!(inbox::done_ids(HEALTHY_WAKE_SESSION).contains(&healthy_id));
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Skipped { ref reason, .. }
        if reason == RECEIVER_WAKE_NOT_PENDING), "{job:?}");
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert_eq!(RECEIVER_INBOX_READS.take(), [healthy_id.clone(), healthy_id]);
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn receiver_defers_when_inbox_changes_during_attachment_transition() {
    if !crate::test_support::isolated("relay::tests::receiver_defers_when_inbox_changes_during_attachment_transition") {
        return;
    }
    receiver_defers_after_attachment_transition(RECEIVER_WAKE_UNSTABLE_INBOX, |job| {
        inbox::post(&job.imported.session_id, "Unrelated append", "sender", "message", "",
            1, "claude", "", None).unwrap();
    });
}

#[cfg(unix)]
#[test]
fn receiver_defers_when_authorization_changes_during_attachment_transition() {
    if !crate::test_support::isolated("relay::tests::receiver_defers_when_authorization_changes_during_attachment_transition") {
        return;
    }
    receiver_defers_after_attachment_transition(RECEIVER_WAKE_AUTH_CHANGED, |_| {
        let mut policy = receiver_wake::load_policy(&root()).unwrap();
        policy.enabled = false;
        write(&root().join("receiver-wake.json"), &policy).unwrap();
    });
}

#[cfg(unix)]
fn receiver_defers_after_attachment_transition(reason: &str, change: fn(&receiver_wake::Job)) {
    thread_local! {
        static CHANGE: std::cell::Cell<Option<fn(&receiver_wake::Job)>> = const { std::cell::Cell::new(None) };
    }

    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    CHANGE.set(Some(change));
    AFTER_RECEIVER_ATTACHMENT_TRANSITION.set(Some(|job| {
        let path = root().join("receiver-wake/jobs").join(format!("{}.json", job.imported.local_id));
        let claimed: receiver_wake::Job = read(&path).unwrap();
        assert!(matches!(claimed.state, receiver_wake::State::Attempting { .. }), "{claimed:?}");
        assert_eq!(RECEIVER_INBOX_READS.with_borrow(Vec::len), 2);
        CHANGE.take().unwrap()(job);
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert!(CHANGE.take().is_none());
    assert_eq!(receiver_wake_reason(&healthy_id), reason);
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn receiver_retries_after_ambiguous_claude_inbox_owner_is_resolved() {
    if !crate::test_support::isolated("relay::tests::receiver_retries_after_ambiguous_claude_inbox_owner_is_resolved") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    let projects = home.path().join(".claude/projects");
    let transcript = json!({"sessionId": HEALTHY_WAKE_SESSION, "cwd": home.path()});
    for project in ["original", "duplicate"] {
        let dir = projects.join(project);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("transcript.jsonl"), format!("{transcript}\n")).unwrap();
    }

    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let ambiguous: receiver_wake::Job = read(&path).unwrap();

    fs::remove_file(projects.join("duplicate/transcript.jsonl")).unwrap();
    assert_eq!(inbox::pending_for(inbox::Recipient::new(HEALTHY_WAKE_SESSION, "claude"), None).len(), 1);
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let retried: receiver_wake::Job = read(&path).unwrap();

    assert!(
        matches!(retried.state, receiver_wake::State::PromptSent { .. }),
        "verified row stayed pending: first={:?}, second={:?}", ambiguous.state, retried.state,
    );
    assert!(matches!(ambiguous.state, receiver_wake::State::Deferred { ref reason, .. }
        if reason == RECEIVER_WAKE_UNVERIFIED_RECIPIENT), "{ambiguous:?}");
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert_eq!(invocations.lines().filter(|line| *line == "--resume").count(), 1);
}

#[cfg(unix)]
#[test]
fn receiver_defers_when_the_owner_is_ambiguous_and_its_inbox_row_is_unreadable() {
    if !crate::test_support::isolated(
        "relay::tests::receiver_defers_when_the_owner_is_ambiguous_and_its_inbox_row_is_unreadable",
    ) {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    let transcript = json!({"sessionId": HEALTHY_WAKE_SESSION, "cwd": home.path()});
    let projects = home.path().join(".claude/projects");
    for project in ["original", "duplicate"] {
        let dir = projects.join(project);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("transcript.jsonl"), format!("{transcript}\n")).unwrap();
    }
    let queue = inbox::path(HEALTHY_WAKE_SESSION).unwrap();
    let row = fs::read(&queue).unwrap();
    assert!(row.ends_with(b"}\n"));
    crate::storage::save(&queue, &row[..row.len() - 2]).unwrap();
    let invocations = home.path().join("claude-invocations");
    crate::storage::save(&invocations, b"").unwrap();

    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert!(receiver_wake_reason(&healthy_id).contains("malformed record on line 1"));
    assert!(!fs::read_to_string(&invocations).unwrap().lines().any(|line| line == "--resume"));

    crate::storage::save(&queue, &row).unwrap();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert_eq!(receiver_wake_reason(&healthy_id), RECEIVER_WAKE_UNVERIFIED_RECIPIENT);
    assert!(!fs::read_to_string(&invocations).unwrap().lines().any(|line| line == "--resume"));

    fs::remove_file(projects.join("duplicate/transcript.jsonl")).unwrap();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let job: receiver_wake::Job =
        read(&root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"))).unwrap();
    assert!(matches!(job.state, receiver_wake::State::PromptSent { .. }), "{job:?}");
    assert_eq!(fs::read_to_string(invocations).unwrap().lines().filter(|line| *line == "--resume").count(), 1);
}

#[test]
fn receiver_defers_missing_queue_without_losing_its_wake() {
    if !crate::test_support::isolated("relay::tests::receiver_defers_missing_queue_without_losing_its_wake") {
        return;
    }
    let (_home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    #[cfg(unix)]
    fake_receiver_claude(_home.path(), &[HEALTHY_WAKE_SESSION]);
    let now = milliseconds();
    let healthy = receiver_wake::pending(&root(), now).unwrap().pop().unwrap();
    let acknowledged_id = format!("relay-{:064x}", 1);
    let mut acknowledged = healthy.imported;
    acknowledged.local_id.clone_from(&acknowledged_id);
    post_receiver_wake_inbox(&acknowledged);
    receiver_wake::schedule(&root(), acknowledged, now - 10).unwrap();
    claim_receiver_wake_inbox(HEALTHY_WAKE_SESSION, &[&acknowledged_id]);
    let queue = inbox::path(HEALTHY_WAKE_SESSION).unwrap();
    let backup = queue.with_extension("backup");
    fs::rename(&queue, &backup).unwrap();

    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();

    let jobs_dir = root().join("receiver-wake/jobs");
    let acknowledged: receiver_wake::Job =
        read(&jobs_dir.join(format!("{acknowledged_id}.json"))).unwrap();
    assert!(matches!(acknowledged.state, receiver_wake::State::Skipped { .. }), "{acknowledged:?}");
    let healthy_path = jobs_dir.join(format!("{healthy_id}.json"));
    let healthy: receiver_wake::Job = read(&healthy_path).unwrap();
    assert!(matches!(healthy.state, receiver_wake::State::Deferred { checked_at, ref reason }
        if checked_at >= now && reason == RECEIVER_WAKE_MISSING_QUEUE),
        "missing queue lost its verified wake or failed to advance its priority: {:?}", healthy.state);
    assert!(NATIVE_DEVICE_CALLS.lock().unwrap().is_empty());

    fs::rename(&backup, &queue).unwrap();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();

    #[cfg(unix)]
    {
        let healthy: receiver_wake::Job = read(&healthy_path).unwrap();
        assert!(matches!(healthy.state, receiver_wake::State::PromptSent { .. }), "{healthy:?}");
        assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    }
    #[cfg(windows)]
    {
        assert_eq!(receiver_wake_reason(&healthy_id), "Claude Code is not on PATH.");
        assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a"]);
    }
}

#[cfg(unix)]
#[test]
fn receiver_recovers_wake_after_malformed_inbox_row() {
    if !crate::test_support::isolated("relay::tests::receiver_recovers_wake_after_malformed_inbox_row") {
        return;
    }
    receiver_recovers_wake_after_inbox_repair(|row| [&row[..row.len() - 2], b"\n"].concat());
}

#[cfg(unix)]
#[test]
fn receiver_recovers_wake_after_inbox_row_merges_with_torn_append() {
    if !crate::test_support::isolated("relay::tests::receiver_recovers_wake_after_inbox_row_merges_with_torn_append") {
        return;
    }
    receiver_recovers_wake_after_inbox_repair(|row| [b"{\"id\":", row].concat());
}

#[cfg(unix)]
#[test]
fn receiver_recovers_wake_after_torn_final_inbox_row() {
    if !crate::test_support::isolated("relay::tests::receiver_recovers_wake_after_torn_final_inbox_row") {
        return;
    }
    receiver_recovers_wake_after_inbox_repair(|row| row[..row.len() - 2].to_vec());
}

#[cfg(unix)]
fn receiver_recovers_wake_after_inbox_repair(corrupt: fn(&[u8]) -> Vec<u8>) {
    let (home, receiver, healthy_id) = receiver_wake_batch(0, 0, &[]);
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    let queue = inbox::path(HEALTHY_WAKE_SESSION).unwrap();
    let row = fs::read(&queue).unwrap();
    assert!(row.ends_with(b"}\n"));
    crate::storage::save(&queue, &corrupt(&row)).unwrap();

    let job_path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let invocations = home.path().join("claude-invocations");
    crate::storage::save(&invocations, b"").unwrap();
    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let before_repair: receiver_wake::Job = read(&job_path).unwrap();
    let before_invocations = fs::read_to_string(&invocations).unwrap();

    crate::storage::save(&queue, &row).unwrap();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let after_repair: receiver_wake::Job = read(&job_path).unwrap();
    let after_invocations = fs::read_to_string(&invocations).unwrap();

    assert!(
        matches!(before_repair.state, receiver_wake::State::Deferred { ref reason, .. }
            if reason.contains("malformed record on line 1"))
            && matches!(after_repair.state, receiver_wake::State::PromptSent { .. }),
        "expected deferral then prompt after repair, got {:?} then {:?}",
        before_repair.state, after_repair.state,
    );
    assert!(!before_invocations.lines().any(|line| line == "--resume"));
    assert_eq!(after_invocations.lines().filter(|line| *line == "--resume").count(), 1);
}

#[cfg(unix)]
#[test]
fn receiver_initial_trust_skips_jobs_expired_since_snapshot() {
    if !crate::test_support::isolated("relay::tests::receiver_initial_trust_skips_jobs_expired_since_snapshot") {
        return;
    }
    let older_senders = ["older-a", "older-b", "older-c", "older-d"];
    let (home, receiver, healthy_id) = receiver_wake_batch(4, 4, &older_senders);
    NATIVE_DEVICES.lock().unwrap().extend(older_senders.map(|id| {
        Keys::new(receiver.device.owner.clone(), id.into(), [5; 32], [6; 32]).device
    }));
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    let now = milliseconds();
    RELAY_NOW_MS.set(Some(now));
    let jobs_dir = root().join("receiver-wake/jobs");
    for mut job in receiver_wake::pending(&root(), now).unwrap().into_iter().take(4) {
        post_receiver_wake_inbox(&job.imported);
        job.imported.expires_at = now + 60_000;
        write(&jobs_dir.join(format!("{}.json", job.imported.local_id)), &job).unwrap();
    }
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        assert_eq!(job.imported.session_id, BLOCKED_WAKE_SESSION);
        assert!(milliseconds() < job.imported.expires_at);
        RELAY_NOW_MS.set(Some(job.imported.expires_at));
        AFTER_RECEIVER_INBOX_READ.set(None);
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    let healthy: receiver_wake::Job = read(&jobs_dir.join(format!("{healthy_id}.json"))).unwrap();
    let lookups = NATIVE_DEVICE_CALLS.lock().unwrap();
    assert!(matches!(healthy.state, receiver_wake::State::PromptSent { .. }),
        "live sender lost its lookup slots to expired wakes: {:?}, lookups={lookups:?}", healthy.state);
    assert_eq!(*lookups, ["agent-a", "agent-a"]);
    for index in 0..4 {
        let job: receiver_wake::Job = read(&jobs_dir.join(format!("relay-{index:064x}.json"))).unwrap();
        assert!(matches!(job.state, receiver_wake::State::Skipped { ref reason, .. }
            if reason.contains("expired")), "{job:?}");
    }
}

#[cfg(unix)]
#[test]
fn receiver_final_reads_share_budget_with_cleanup_after_repeated_deferrals() {
    if !crate::test_support::isolated("relay::tests::receiver_final_reads_share_budget_with_cleanup_after_repeated_deferrals") {
        return;
    }
    let (home, receiver, _) = receiver_wake_batch(48, 48, &[]);
    let queue = inbox::path(BLOCKED_WAKE_SESSION).unwrap();
    fs::remove_dir(&queue).unwrap();
    let now = milliseconds();
    let jobs = receiver_wake::pending(&root(), now).unwrap();
    assert_eq!(jobs.len(), 49);
    for job in &jobs[..4] {
        post_receiver_wake_inbox(&job.imported);
    }
    fake_receiver_claude_with_agents_hook(home.path(), &[BLOCKED_WAKE_SESSION], r#"
        if [ "$(( $(/usr/bin/grep -c '^agents$' claude-invocations) % 3 ))" -eq 0 ]; then
            : > final-agents
        fi
    "#);
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        let final_agents = session::home().join("final-agents");
        if job.imported.session_id == BLOCKED_WAKE_SESSION && final_agents.is_file() {
            fs::remove_file(final_agents).unwrap();
            inbox::post(BLOCKED_WAKE_SESSION, "Unrelated append", "sender", "message", "",
                1, "claude", "", None).unwrap();
        }
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a"; RECEIVER_WAKE_LOOKUP_LIMIT]);
    for job in &jobs[..4] {
        assert_eq!(receiver_wake_reason(&job.imported.local_id), RECEIVER_WAKE_UNSTABLE_INBOX);
    }
    let reads = RECEIVER_INBOX_READS.take();
    assert_eq!(reads.len(), RECEIVER_WAKE_BATCH_LIMIT, "cleanup has remaining work after {} reads", reads.len());
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert!(!invocations.lines().any(|line| line == "--resume"), "{invocations}");
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_defers_when_acknowledgement_changes_during_read() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_defers_when_acknowledgement_changes_during_read") {
        return;
    }
    let (home, receiver, healthy_id, _) = receiver_wake_after_five_acknowledgements(5);
    let done = inbox::inbox_dir().join(format!("{HEALTHY_WAKE_SESSION}.done"));
    crate::storage::save(&done, b"previous-acknowledgement\n").unwrap();
    inbox::AFTER_READ_PENDING_ACKS.set(Some(|session_id| {
        if session_id == HEALTHY_WAKE_SESSION && NATIVE_DEVICE_CALLS.lock().unwrap().len() == 2 {
            inbox::AFTER_READ_PENDING_ACKS.set(None);
            let healthy_id = format!("relay-{:064x}", 5);
            claim_receiver_wake_inbox(session_id, &[&healthy_id]);
        }
    }));
    let mut drain = ReceiverWakeDrain::default();

    drain_receiver_wakes(&receiver, &mut drain).unwrap();

    assert_eq!(inbox::done_ids(HEALTHY_WAKE_SESSION), HashSet::from([
        "previous-acknowledgement".into(), healthy_id.clone(),
    ]));
    let path = root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"));
    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Deferred { ref reason, .. }
        if reason == RECEIVER_WAKE_UNSTABLE_INBOX), "acknowledgement replaced during the uncached read: {:?}", job.state);

    drain_receiver_wakes(&receiver, &mut drain).unwrap();

    let job: receiver_wake::Job = read(&path).unwrap();
    assert!(matches!(job.state, receiver_wake::State::Skipped { .. }), "{job:?}");
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert_eq!(fs::read_to_string(home.path().join("claude-invocations")).unwrap(), "--version\nagents\nagents\nagents\nagents\n");
}

#[cfg(unix)]
#[test]
fn receiver_final_validation_preserves_third_sender_lookups_after_two_refresh_expiries() {
    if !crate::test_support::isolated("relay::tests::receiver_final_validation_preserves_third_sender_lookups_after_two_refresh_expiries") {
        return;
    }
    let older_senders = ["older-a", "older-b"];
    let (home, receiver, healthy_id) = receiver_wake_batch(2, 2, &older_senders);
    NATIVE_DEVICES.lock().unwrap().extend(older_senders.map(|id| {
        Keys::new(receiver.device.owner.clone(), id.into(), [5; 32], [6; 32]).device
    }));
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    let now = milliseconds();
    RELAY_NOW_MS.set(Some(now));
    let jobs_dir = root().join("receiver-wake/jobs");
    let jobs = receiver_wake::pending(&root(), now).unwrap();
    for (index, mut job) in jobs.into_iter().take(2).enumerate() {
        post_receiver_wake_inbox(&job.imported);
        job.imported.expires_at = now + (index as i64 + 1) * 60_000;
        write(&jobs_dir.join(format!("{}.json", job.imported.local_id)), &job).unwrap();
    }
    fake_receiver_claude_appending_to_inbox(
        home.path(), &[BLOCKED_WAKE_SESSION, HEALTHY_WAKE_SESSION], BLOCKED_WAKE_SESSION,
    );
    AFTER_RECEIVER_INBOX_READ.set(Some(|job| {
        if job.imported.session_id == BLOCKED_WAKE_SESSION
            && RECEIVER_INBOX_READS.with_borrow(|reads| reads.iter().filter(|id| *id == &job.imported.local_id).count()) == 2
        {
            let validating: receiver_wake::Job =
                read(&root().join("receiver-wake/jobs").join(format!("{}.json", job.imported.local_id))).unwrap();
            assert!(matches!(validating.state, receiver_wake::State::Deferred { .. }), "{validating:?}");
            assert!(milliseconds() < job.imported.expires_at);
            RELAY_NOW_MS.set(Some(job.imported.expires_at));
        }
    }));

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert_eq!(milliseconds(), now + 120_000);
    for index in 0..2 {
        let job: receiver_wake::Job = read(&jobs_dir.join(format!("relay-{index:064x}.json"))).unwrap();
        assert!(matches!(job.state, receiver_wake::State::Skipped { ref reason, .. }
            if reason.contains("expired")), "{job:?}");
    }
    let healthy: receiver_wake::Job = read(&jobs_dir.join(format!("{healthy_id}.json"))).unwrap();
    let lookups = NATIVE_DEVICE_CALLS.lock().unwrap();
    assert!(matches!(healthy.state, receiver_wake::State::PromptSent { .. }),
        "the third sender needs two trust slots: {:?}, trust lookups={lookups:?}", healthy.state);
    assert_eq!(*lookups, ["older-a", "older-b", "agent-a", "agent-a"]);
    let invocations = fs::read_to_string(home.path().join("claude-invocations")).unwrap();
    assert_eq!(invocations.lines().filter(|line| *line == "--resume").count(), 1);
}

#[test]
fn receiver_inbox_cleanup_advances_past_untrusted_pending_jobs() {
    if !crate::test_support::isolated("relay::tests::receiver_inbox_cleanup_advances_past_untrusted_pending_jobs") {
        return;
    }
    let (_home, receiver, healthy_id) = receiver_wake_batch(33, 33, &["revoked"]);
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    let jobs = receiver_wake::pending(&root(), milliseconds()).unwrap();
    let consumed_id = format!("relay-{:064x}", 32);
    for job in jobs.iter().filter(|job| job.imported.session_id == BLOCKED_WAKE_SESSION) {
        let imported = &job.imported;
        inbox::post_to(
            inbox::Recipient::new(BLOCKED_WAKE_SESSION, "claude"), "Verified fixture body", "sender-session", "message", "", 1, "claude", "",
            Some(serde_json::from_value(json!({"id":imported.local_id,"relay_digest":imported.digest})).unwrap()),
        ).unwrap();
    }
    claim_receiver_wake_inbox(BLOCKED_WAKE_SESSION, &[&consumed_id]);
    // Keep the acknowledged job behind the scheduler batch by check time.
    receiver_wake::defer(&root(), &consumed_id, "recently checked", milliseconds() + 1_000).unwrap();

    let mut drain = ReceiverWakeDrain::default();
    let pending_ids = || receiver_wake::pending(&root(), milliseconds()).unwrap()
        .into_iter().map(|job| job.imported.local_id).collect::<Vec<_>>();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert!(pending_ids().contains(&consumed_id), "cleanup should stop at the batch limit");
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let pending = pending_ids();
    assert!(!pending.contains(&consumed_id), "cleanup must reach acknowledged jobs after the first batch");
    assert_eq!(pending.len(), 33, "the other wakes should remain pending");
    assert!(pending.contains(&healthy_id));
}

#[test]
fn receiver_inbox_cleanup_reaches_acknowledged_wake_after_allow_rule_restored() {
    if !crate::test_support::isolated("relay::tests::receiver_inbox_cleanup_reaches_acknowledged_wake_after_allow_rule_restored") {
        return;
    }
    let (_home, receiver, consumed_id) = receiver_wake_batch(64, 0, &["deferring"]);
    let deferring = Keys::new(receiver.device.owner.clone(), "deferring".into(), [5; 32], [6; 32]);
    configure(&receiver, vec![deferring.device, receiver.device.clone()]);

    let policy_path = root().join("receiver-wake.json");
    let mut policy = receiver_wake::load_policy(&root()).unwrap();
    let restored_rule = policy.allow.remove(1);
    write(&policy_path, &policy).unwrap();
    claim_receiver_wake_inbox(HEALTHY_WAKE_SESSION, &[&consumed_id]);
    assert!(inbox::done_ids(HEALTHY_WAKE_SESSION).contains(&consumed_id));

    // Both batches start older than any retries. The acknowledged wake is the oldest.
    let now = milliseconds();
    for job in receiver_wake::pending(&root(), now).unwrap() {
        let id = job.imported.local_id;
        let checked_at = if id == consumed_id { now - 2_000 } else { now - 1_000 };
        receiver_wake::defer(&root(), &id, "new verified import", checked_at).unwrap();
    }
    let mut drain = ReceiverWakeDrain::default();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert_eq!(std::mem::take(&mut *NATIVE_DEVICE_CALLS.lock().unwrap()), ["deferring"]);

    policy.allow.push(restored_rule);
    write(&policy_path, &policy).unwrap();
    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    let calls = std::mem::take(&mut *NATIVE_DEVICE_CALLS.lock().unwrap());
    assert_eq!(
        calls,
        ["deferring"],
        "an acknowledged wake should use no lookups on the first drain after restoration"
    );
    let job: receiver_wake::Job =
        read(&root().join("receiver-wake/jobs").join(format!("{consumed_id}.json"))).unwrap();
    assert!(
        matches!(job.state, receiver_wake::State::Skipped { .. }),
        "cleanup should retire the acknowledged scheduler candidate immediately: {:?}",
        job.state
    );
    assert_eq!(receiver_wake::pending(&root(), milliseconds()).unwrap().len(), 64);
}

#[test]
fn receiver_rotates_senders_after_reaching_its_lookup_limit() {
    if !crate::test_support::isolated("relay::tests::receiver_rotates_senders_after_reaching_its_lookup_limit") {
        return;
    }
    let revoked = [
        "revoked-a", "revoked-b", "revoked-c", "revoked-d",
        "revoked-e", "revoked-f", "revoked-g", "revoked-h",
    ];
    let (_home, receiver, healthy_id) = receiver_wake_batch(32, 32, &revoked);

    let mut drain = ReceiverWakeDrain::default();
    for expected in [&revoked[..4], &revoked[4..]] {
        drain_receiver_wakes(&receiver, &mut drain).unwrap();
        assert_eq!(std::mem::take(&mut *NATIVE_DEVICE_CALLS.lock().unwrap()), expected);
        assert_eq!(receiver_wake_reason(&healthy_id), "new verified import");
    }

    drain_receiver_wakes(&receiver, &mut drain).unwrap();
    assert_eq!(receiver_wake_reason(&healthy_id), "Claude Code is not on PATH.");
    assert_eq!(
        *NATIVE_DEVICE_CALLS.lock().unwrap(),
        ["agent-a", "revoked-a", "revoked-b", "revoked-c"]
    );
}

#[cfg(unix)]
#[test]
fn receiver_gives_waiting_sender_both_lookups_after_fresh_trust_failures() {
    if !crate::test_support::isolated("relay::tests::receiver_gives_waiting_sender_both_lookups_after_fresh_trust_failures") {
        return;
    }
    let older_senders = ["flaky-a", "flaky-b"];
    let (home, receiver, healthy_id) = receiver_wake_batch(2, 2, &older_senders);
    NATIVE_DEVICES.lock().unwrap().extend(older_senders.map(|id| {
        Keys::new(receiver.device.owner.clone(), id.into(), [5; 32], [6; 32]).device
    }));
    *NATIVE_DENY_DEVICE_RECHECK.lock().unwrap() = older_senders.to_vec();
    fs::remove_dir(inbox::path(BLOCKED_WAKE_SESSION).unwrap()).unwrap();
    let before = receiver_wake::pending(&root(), milliseconds()).unwrap();
    for job in &before[..2] {
        let imported = &job.imported;
        inbox::post_to(
            inbox::Recipient::new(&imported.session_id, "claude"), "Verified fixture body", "sender-session", "message", "", 1, "claude", "",
            Some(serde_json::from_value(json!({"id":imported.local_id,"relay_digest":imported.digest})).unwrap()),
        )
        .unwrap();
    }
    fake_receiver_claude(home.path(), &[BLOCKED_WAKE_SESSION, HEALTHY_WAKE_SESSION]);

    let mut drain = ReceiverWakeDrain::default();
    let mut lookups = Vec::new();
    let mut waiting = Vec::new();
    let mut after_first = Vec::new();
    for index in 0..6 {
        drain_receiver_wakes(&receiver, &mut drain).unwrap();
        let calls = std::mem::take(&mut *NATIVE_DEVICE_CALLS.lock().unwrap());
        assert!(calls.len() <= RECEIVER_WAKE_LOOKUP_LIMIT, "{calls:?}");
        lookups.push(calls);
        waiting.push(drain.sender_order.front().cloned());
        if index == 0 {
            after_first = receiver_wake::pending(&root(), milliseconds()).unwrap();
        }
    }

    assert_eq!(lookups[0], ["flaky-a", "flaky-a", "flaky-b", "flaky-b"]);
    assert_eq!(waiting[0].as_deref(), Some("agent-a"));
    assert_eq!(
        lookups[1].iter().filter(|id| *id == "agent-a").count(),
        2,
        "the first waiting sender must get both lookups on the next drain; lookups={lookups:?}, queue fronts={waiting:?}"
    );
    let healthy: receiver_wake::Job =
        read(&root().join("receiver-wake/jobs").join(format!("{healthy_id}.json"))).unwrap();
    assert!(matches!(healthy.state, receiver_wake::State::PromptSent { .. }), "{healthy:?}");
    assert_eq!(after_first[0].imported.local_id, healthy_id);
    for original in &before[..2] {
        let updated = after_first.iter().find(|job| job.imported == original.imported).unwrap();
        assert!(matches!(
            (&original.state, &updated.state),
            (
                receiver_wake::State::Deferred { checked_at: before, .. },
                receiver_wake::State::Deferred { checked_at: after, .. },
            ) if after > before
        ));
    }
}

#[cfg(unix)]
fn fake_receiver_claude(home: &Path, sessions: &[&str]) {
    fake_receiver_claude_with_agents_hook(home, sessions, ":");
}

#[cfg(unix)]
fn fake_receiver_claude_appending_to_inbox(home: &Path, sessions: &[&str], session_id: &str) {
    let queue = inbox::path(session_id).unwrap();
    let unrelated = json!({"id": "unrelated", "ts": session::now()});
    fake_receiver_claude_with_agents_hook(
        home, sessions, &format!("printf '%s\\n' '{unrelated}' >> '{}'", queue.display()),
    );
}

#[cfg(unix)]
fn fake_receiver_claude_with_agents_hook(home: &Path, sessions: &[&str], agents_hook: &str) {
    let claude = home.join("claude");
    let cwd = fs::canonicalize(home).unwrap();
    let background: Vec<_> = sessions.iter().map(|id| json!({
        "sessionId": id,
        "pid": std::process::id(),
        "cwd": cwd,
        "state": "done",
        "status": "idle",
        "kind": "background"
    })).collect();
    let background = json!(background);
    fs::write(
        &claude,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$1" >> claude-invocations
case "$1" in
  --version) echo 2.1.285 ;;
  agents) echo '{background}'; {agents_hook} ;;
  --resume) printf 'Sent your prompt to the background session (%s)\n' "${{2%%-*}}" ;;
  *) exit 1 ;;
esac
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn receiver_rechecks_sender_trust_after_claude_preparation() {
    if !crate::test_support::isolated("relay::tests::receiver_rechecks_sender_trust_after_claude_preparation") {
        return;
    }
    let (home, receiver, healthy_id) = receiver_wake_batch(32, 32, &[]);
    let mut policy = receiver_wake::load_policy(&root()).unwrap();
    policy.allow.remove(0);
    write(&root().join("receiver-wake.json"), &policy).unwrap();
    let sender = devices().0.device;
    *NATIVE_SCRIPT.lock().unwrap() = [
        ("relay:device", Ok(json!(sender))),
        ("relay:device", Err("Cloudflare relay denied device (HTTP 403)")),
    ]
    .into();
    fake_receiver_claude(home.path(), &[HEALTHY_WAKE_SESSION]);

    drain_receiver_wakes(&receiver, &mut ReceiverWakeDrain::default()).unwrap();

    assert_eq!(
        fs::read_to_string(home.path().join("claude-invocations")).unwrap(),
        "--version\nagents\nagents\nagents\n"
    );
    assert_eq!(
        receiver_wake_reason(&healthy_id),
        "Cloudflare relay denied device (HTTP 403)"
    );
    assert_eq!(*NATIVE_DEVICE_CALLS.lock().unwrap(), ["agent-a", "agent-a"]);
    assert!(NATIVE_SCRIPT.lock().unwrap().is_empty());
}

#[test]
fn receiver_skips_consumed_or_digest_changed_inbox_rows() {
    if !crate::test_support::isolated("relay::tests::receiver_skips_consumed_or_digest_changed_inbox_rows") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    crate::storage::private_dir(&root()).unwrap();
    let session_id = "38cab978-79c0-4f42-9aee-5c30d8aa6e4c";
    let local_id = format!("relay-{}", "c".repeat(64));
    let digest = "d".repeat(64);
    let cwd = fs::canonicalize(home.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let policy_path = root().join("receiver-wake.json");
    write(&policy_path, &json!({"version":1,"enabled":true,"allow":[{"session_id":session_id,"cwd":cwd,"sender_device_id":"mac-device"}]})).unwrap();
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&policy_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let imported = receiver_wake::Imported {
        local_id: local_id.clone(),
        digest: digest.clone(),
        relay_message_id: "mOriginal123".into(),
        reply_to: None,
        sender_session: "mac-session".into(),
        sender_harness: "claude".into(),
        relay_parent_owner: None,
        relay_parent_message_id: None,
        owner: "owner".into(),
        sender_owner: "owner".into(),
        recipient_owner: "owner".into(),
        sender_device_id: "mac-device".into(),
        recipient_device_id: "nuc-device".into(),
        grant_id: None,
        session_id: session_id.into(),
        harness: "claude".into(),
        cwd,
        expires_at: milliseconds() + TTL,
        hops: 1,
        external: false,
    };
    receiver_wake::schedule(&root(), imported.clone(), milliseconds()).unwrap();
    inbox::post_to(
        inbox::Recipient::new(session_id, "claude"),
        "verified fixture body",
        "mac-device/claude/mac-session",
        "message",
        "",
        1,
        "claude",
        "",
        Some(serde_json::from_value(json!({"id":local_id,"relay_digest":digest})).unwrap()),
    )
    .unwrap();
    let job = receiver_wake::pending(&root(), milliseconds())
        .unwrap()
        .remove(0);
    assert!(matches!(receiver_inbox_pending(&job).unwrap(), ReceiverInboxStatus::Pending));
    let mut changed_digest = job.clone();
    changed_digest.imported.digest = "e".repeat(64);
    assert!(matches!(receiver_inbox_pending(&changed_digest).unwrap(), ReceiverInboxStatus::NotPending));
    inbox::take_for(inbox::Recipient::new(session_id, "claude"), &Default::default());
    assert!(matches!(receiver_inbox_pending(&job).unwrap(), ReceiverInboxStatus::NotPending));
    receiver_wake::skip(
        &root(),
        &local_id,
        "inbox row already consumed",
        milliseconds(),
    )
    .unwrap();
    assert!(receiver_wake::pending(&root(), milliseconds())
        .unwrap()
        .is_empty());
    let attaches = std::cell::Cell::new(0);
    for pending in receiver_wake::pending(&root(), milliseconds()).unwrap() {
        let _: Option<receiver_wake::AttemptOutcome> = receiver_wake::attempt(
            &root(),
            &pending.imported.local_id,
            milliseconds,
            || Ok(()),
            |(), _| {
                attaches.set(attaches.get() + 1);
                receiver_wake::AttemptOutcome::Cancelled
            },
        )
        .unwrap();
    }
    assert_eq!(attaches.get(), 0);
}

#[test]
fn imported_external_inbox_posts_one_webhook_without_the_message_text() {
    if !crate::test_support::isolated(
        "relay::tests::imported_external_inbox_posts_one_webhook_without_the_message_text",
    ) {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());

    std::env::set_var("EVERETT_NOTIFY", "none");
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (a, b) = devices();
    configure(&b, vec![a.device.clone(), b.device.clone()]);
    crate::storage::private_dir(&root().join("peers")).unwrap();
    write(
        &peer_path("mac").unwrap(),
        &Paired {
            device: a.device.clone(),
            deployment: "https://relay.example".into(),
            grant_id: None,
        },
    )
    .unwrap();
    crate::adapters::external::register("ext-grok-acceptance", "grok-bot", "Grok", "/work", None, false)
        .unwrap();
    let bearer = home.path().join("webhook.key");
    crate::storage::save(&bearer, b"test-sender-key-0123456789").unwrap();
    let policy = json!({
        "version": 1,
        "enabled": true,
        "activated_at": 1,
        "rules": [{
            "id": "grok-inbox",
            "owner": a.device.owner,
            "recipient_device": b.device.device_id,
            "session": "ext-grok-acceptance",
            "harness": "grok-bot",
            "sender_device": a.device.device_id,
            "sender_session": "human",
            "sender_harness": "codex",
            "cooldown_seconds": 30,
            "url": "https://api2.cursor.sh/automations/webhook/routine",
            "bearer_file": bearer
        }]
    });
    write(&root().join("receiver-webhook.json"), &policy).unwrap();
    let now = milliseconds();
    let phrase = "synthetic webhook phrase";
    let envelope = a
        .seal(
            &b.device,
            "webhook-test",
            &Payload::Inbox {
                session: "ext-grok-acceptance".into(),
                harness: "grok-bot".into(),
                text: phrase.into(),
                from: "human".into(),
                from_harness: "codex".into(),
                from_card: String::new(),
                reply_to: String::new(),
                hops: 1,
                external_untrusted: false,
                recipient_generation: None,
            },
            now,
            TTL,
            None,
            None,
        )
        .unwrap();
    let _capture = crate::receiver_webhook::testing_begin(200);
    import_inner(&b, &envelope, &Attestation::default(), now, true).unwrap();
    let posts = crate::receiver_webhook::testing_posts();
    assert_eq!(posts.len(), 1, "{}", posts.first().map(|post| post.body.as_str()).unwrap_or(""));
    assert_eq!(posts[0].bearer, "test-sender-key-0123456789");
    assert!(posts[0].body.contains("ext-grok-acceptance"));
    assert!(!posts[0].body.contains(phrase));
    import_inner(&b, &envelope, &Attestation::default(), now, true).unwrap();
    assert_eq!(crate::receiver_webhook::testing_posts().len(), 1);
    let external = a
        .seal(
            &b.device,
            "webhook-external",
            &Payload::Inbox {
                session: "ext-grok-acceptance".into(),
                harness: "grok-bot".into(),
                text: phrase.into(),
                from: "human".into(),
                from_harness: "codex".into(),
                from_card: String::new(),
                reply_to: String::new(),
                hops: 1,
                external_untrusted: true,
                recipient_generation: None,
            },
            now,
            TTL,
            None,
            None,
        )
        .unwrap();
    import_inner(&b, &external, &Attestation::default(), now, true).unwrap();
    assert_eq!(crate::receiver_webhook::testing_posts().len(), 1);
}
#[test]
fn pinned_peer_is_accepted_across_configured_relay_aliases() {
    if !crate::test_support::isolated(
        "relay::tests::pinned_peer_is_accepted_across_configured_relay_aliases",
    ) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    let (a, b) = devices();
    *NATIVE_DEVICES.lock().unwrap() = vec![a.device.clone(), b.device.clone()];
    crate::storage::private_dir(crate::cloudflare_auth::credential_path().parent().unwrap()).unwrap();
    write(
        &crate::cloudflare_auth::credential_path(),
        &json!({
            "issuer": crate::cloudflare_auth::PUBLIC_ISSUER,
            "base_url": crate::cloudflare_auth::PUBLIC_RELAY,
            "agent_id": b.device.device_id,
            "owner": b.device.owner,
            "device_name": "fixture",
            "token": format!("evt_{}", "a".repeat(64)),
            "expires_at": u64::MAX
        }),
    )
    .unwrap();
    crate::storage::private_dir(&root().join("peers")).unwrap();
    let save = |deployment: &str| {
        write(
            &peer_path("peer").unwrap(),
            &Paired {
                device: a.device.clone(),
                deployment: deployment.into(),
                grant_id: None,
            },
        )
        .unwrap();
    };

    assert!(crate::cloudflare_auth::same_relay(
        crate::cloudflare_auth::PUBLIC_ISSUER,
        crate::cloudflare_auth::PUBLIC_RELAY
    ));
    assert!(!crate::cloudflare_auth::same_relay(
        "https://alias-a.example",
        "https://alias-b.example"
    ));
    save(crate::cloudflare_auth::PUBLIC_ISSUER);
    let accepted = paired("peer", &b.device.owner).unwrap();
    assert_eq!(accepted.device.device_id, a.device.device_id);
    assert_eq!(accepted.deployment, crate::cloudflare_auth::PUBLIC_RELAY);
    revoke_device_with(
        &a.device.device_id,
        &b.device.owner,
        crate::cloudflare_auth::PUBLIC_RELAY,
        |_, _, _| Ok(json!({})),
    )
    .unwrap();
    assert!(!peer_path("peer").unwrap().exists());

    save("https://foreign.example");
    let rejected = match paired("peer", &b.device.owner) {
        Err(error) => error,
        Ok(_) => panic!("foreign deployment was accepted"),
    };
    assert!(
        rejected.message.contains("relay deployment"),
        "{}",
        rejected.message
    );
    assert!(peer_path("peer").unwrap().exists());
    revoke_device_with(
        &a.device.device_id,
        &b.device.owner,
        crate::cloudflare_auth::PUBLIC_RELAY,
        |_, _, _| Ok(json!({})),
    )
    .unwrap();
    assert!(
        peer_path("peer").unwrap().exists(),
        "a foreign pin is a different relay"
    );

    std::env::set_var(
        "EVERETT_AUTH_RELAY_ALIASES",
        "https://alias-a.example, https://alias-b.example",
    );
    std::env::set_var("EVERETT_AUTH_BASE_URL", "https://alias-b.example");
    assert!(!crate::cloudflare_auth::same_relay(
        crate::cloudflare_auth::PUBLIC_ISSUER,
        crate::cloudflare_auth::PUBLIC_RELAY
    ));
    save("https://alias-a.example");
    let custom = paired("peer", &b.device.owner).unwrap();
    assert_eq!(custom.deployment, "https://alias-b.example");
    save(crate::cloudflare_auth::PUBLIC_ISSUER);
    match paired("peer", &b.device.owner) {
        Err(error) => assert!(
            error.message.contains("relay deployment"),
            "{}",
            error.message
        ),
        Ok(_) => panic!("explicit aliases must not keep the public pair"),
    }
}

#[test]
fn inbox_address_matches_the_relay_wire_rule() {
    for valid_address in ["claude@wmm.10462", "a@b", "x-y_z.1@z.9"] {
        assert!(inbox_address(valid_address), "{valid_address}");
    }
    for invalid_address in [
        "Claude@wmm.10462",
        "claude",
        "a@b@c",
        "a..b@zone",
        "a@z..one",
        ".a@zone",
        "a.@zone",
        "-a@zone",
        "a-@zone",
        "a@zone.",
        "a@-zone",
        "@zone",
        "a@",
        &format!("{}@zone", "a".repeat(65)),
        &format!("a@{}", "z".repeat(65)),
    ] {
        assert!(!inbox_address(invalid_address), "{invalid_address}");
    }
}

#[test]
fn legacy_bare_envelope_stage_files_still_load() {
    let (sender, recipient) = devices();
    let envelope = sender
        .seal(&recipient.device, "legacy", &payload(1), 1000, TTL, None, None)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bare.json");
    write(&path, &envelope).unwrap();
    assert!(matches!(queue::read_retry_record::<StagedFile>(&path).unwrap(), Some(StagedFile::Bare(_))));
    let recovered = read_staged(&path).unwrap();
    let attestation = recovered.attestation();
    assert_eq!(recovered.envelope, envelope);
    assert!(attestation.inbox.is_none() && attestation.sender_device.is_none());
    let staged_path = dir.path().join("staged.json");
    let mut record = Staged::new(&envelope, &Attestation {
        inbox: Some(InboxBinding {
            address: "claude@wmm.10462".into(),
            harness: "claude".into(),
            session: "inbox-b".into(),
        }),
        sender_device: Some(sender.device.clone()),
    }, FIXTURE_ORIGIN);
    record.relay_origin = None;
    write(&staged_path, &record).unwrap();
    assert!(matches!(queue::read_retry_record::<StagedFile>(&staged_path).unwrap(), Some(StagedFile::Row(_))));
    let recovered = read_staged(&staged_path).unwrap();
    let attestation = recovered.attestation();
    assert_eq!(recovered.envelope, envelope);
    assert_eq!(attestation.inbox.unwrap().session, "inbox-b");
    assert_eq!(attestation.sender_device.unwrap(), sender.device);
}

#[test]
fn unbound_legacy_stage_files_are_retained_without_observing() {
    if !crate::test_support::isolated("relay::tests::unbound_legacy_stage_files_are_retained_without_observing") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_HOME", home.path());
    let (sender, recipient) = cross_org_devices();
    configure(&recipient, vec![]);
    let now = milliseconds();
    let envelope = sender
        .seal(&recipient.device, "legacy", &payload(1), now, TTL, Some(grant()), None)
        .unwrap();
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let bare_path = ingress.join("bare.json");
    write(&bare_path, &envelope).unwrap();
    let row_path = ingress.join(format!("{}.json", local_message_id(&envelope)));
    let binding = json!({"address":"codex@nuc.10461","harness":"codex","session":"recipient"});
    write(&row_path, &json!({"envelope":envelope,"inbox":binding,"senderDevice":sender.device})).unwrap();
    let bare = read_staged(&bare_path).unwrap();
    assert_eq!(bare.envelope, envelope);
    assert!(bare.relay_origin.is_none() && bare.inbox.is_none() && bare.sender_device.is_none());
    let row = read_staged(&row_path).unwrap();
    assert_eq!(row.envelope, envelope);
    assert!(row.relay_origin.is_none());
    assert_eq!(row.inbox.unwrap().session, "recipient");
    assert_eq!(row.sender_device.unwrap(), sender.device);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![("relay:pending", Ok(pending_page(vec![], now)))]);
    assert!(!rt.block_on(receive(
        &mut client, &recipient, &ingress, &mut RejectedCache::new(), &mut false, true, &mut DormantIngress::default()
    )).unwrap().published);
    assert!(inbox::read("recipient").is_empty());
    let originals = [&bare_path, &row_path].map(|path| fs::read(path).unwrap());

    let mut client = TestClient::fake(vec![
        ("relay:pending", Ok(pending_page(vec![json!({
            "envelope":envelope, "inbox":binding, "senderDevice":sender.device,
        })], now))),
        ("relay:observe", Ok(json!({}))),
    ]);
    assert!(rt.block_on(receive(
        &mut client, &recipient, &ingress, &mut RejectedCache::new(), &mut false, true, &mut DormantIngress::default()
    )).unwrap().published);
    assert_eq!(inbox::read("recipient").len(), 1);
    assert_eq!([&bare_path, &row_path].map(|path| fs::read(path).unwrap()), originals);
}

fn cross_org_devices() -> (Keys, Keys) {
    let alice_owner = json!(["https://issuer.example/", "org", "org-a"]).to_string();
    let bob_owner = json!(["https://issuer.example/", "org", "org-b"]).to_string();
    (
        Keys::new(alice_owner, "agent-a".into(), [1; 32], [2; 32]),
        Keys::new(bob_owner, "agent-b".into(), [3; 32], [4; 32]),
    )
}

fn activate(home: &Path, keys: &Keys, seeds: ([u8; 32], [u8; 32]), devices: Vec<Device>) {
    std::env::set_var("HOME", home);
    std::env::set_var("EVERETT_HOME", home);
    configure(keys, devices);
    initialize().unwrap();
    write(
        &key_path(&keys.device.owner, &keys.device.device_id),
        &PrivateKeys {
            signing: hex::encode(seeds.0),
            encryption: hex::encode(seeds.1),
        },
    )
    .unwrap();
}

fn grant() -> String {
    format!("grant-{}", "ab".repeat(16))
}

fn cross_org_envelope(sender: &Keys, recipient: &Keys, session: &str, grant_id: &str) -> Envelope {
    sender
        .seal(
            &recipient.device,
            "cross-org-request",
            &Payload::Inbox {
                session: session.into(),
                harness: "claude".into(),
                text: "synthetic cross-org message".into(),
                from: "inbox-a".into(),
                from_harness: "codex".into(),
                from_card: String::new(),
                reply_to: String::new(),
                hops: 1,
                external_untrusted: true,
                recipient_generation: None,
            },
            milliseconds(),
            TTL,
            Some(grant_id.into()),
            None,
        )
        .unwrap()
}

fn pending_page(rows: Vec<Value>, now: i64) -> Value {
    json!({
        "serverNow": now,
        "envelopes": rows,
        "isDone": true,
        "continueCursor": "0",
    })
}

#[test]
fn explicit_send_retry_rejects_shared_receipt_before_enqueue() {
    if !crate::test_support::isolated(
        "relay::tests::explicit_send_retry_rejects_shared_receipt_before_enqueue",
    ) {
        return;
    }
    if cfg!(windows) && !crate::storage::legacy_owner_fixture_capable() {
        eprintln!("Administrators is not owner-capable in this token; skipping legacy shared receipt fixture");
        return;
    }
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let home = tempfile::tempdir().unwrap();
    let (sender, recipient) = cross_org_devices();
    activate(home.path(), &sender, ([1; 32], [2; 32]), vec![]);
    let address = "claude@wmm.10462";
    let key = "receipt-retry";
    let resolved = json!({
        "address": address,
        "owner": recipient.device.owner,
        "device": recipient.device,
        "harness": "claude",
        "session": "inbox-b",
        "grantId": grant(),
    });
    let send = || {
        send_address_as(
            address,
            "same request",
            Some(key),
            Some("inbox-a"),
            Some("codex"),
        )
    };
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:resolveInbox", Ok(resolved.clone())),
        ("relay:enqueue", Err("fixture lost the enqueue response")),
    ]
    .into();
    assert!(send()
        .unwrap_err()
        .message
        .contains("fixture lost the enqueue response"));

    let path = outgoing_path(
        &json!([sender.device.owner, sender.device.device_id]).to_string(),
        key,
    );
    let bytes = fs::read(&path).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    #[cfg(windows)]
    {
        fs::remove_file(&path).unwrap();
        crate::storage::write_legacy_outgoing_fixture(&path, &bytes, true);
    }
    assert!(!crate::storage::path_is_private(&path));

    NATIVE_CALLS.lock().unwrap().clear();
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:resolveInbox", Ok(resolved)),
        ("relay:enqueue", Ok(json!({"state":"queued"}))),
    ]
    .into();
    let retry = send();
    let calls = NATIVE_CALLS.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["relay:resolveInbox"],
        "a shared receipt must be rejected before enqueue"
    );
    assert!(retry.unwrap_err().message.contains("receipt"));
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn thread_retry_attempts_retire_only_after_backend_success() {
    if !crate::test_support::isolated(
        "relay::tests::thread_retry_attempts_retire_only_after_backend_success",
    ) {
        return;
    }
    if cfg!(windows) && !crate::storage::legacy_owner_fixture_capable() {
        eprintln!("Administrators is not owner-capable in this token; skipping legacy thread retry fixture");
        return;
    }
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let home = tempfile::tempdir().unwrap();
    let (sender, recipient) = cross_org_devices();
    activate(home.path(), &sender, ([1; 32], [2; 32]), vec![]);
    let from = "codex@nuc.10461";
    let to = "claude@wmm.10462";
    let thread_ref = ThreadRef {
        creator_owner: sender.device.owner.clone(),
        thread_id: uuid::Uuid::new_v4().to_string(),
    };
    let created = json!({"threadRef": thread_ref});
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        (
            "relay:threadCreate",
            Err("fixture lost the create response"),
        ),
        ("relay:threadCreate", Ok(created.clone())),
    ]
    .into();
    let create_dir = root().join("thread-create");
    assert!(thread_create(from, to, None)
        .unwrap_err()
        .message
        .contains("fixture lost the create response"));
    let attempts = crate::paths::glob(&create_dir, "*.json");
    assert_eq!(attempts.len(), 1);
    #[cfg(windows)]
    make_thread_attempt_legacy(&attempts[0]);
    assert_eq!(thread_create(from, to, None).unwrap(), created);
    assert!(crate::paths::glob(&create_dir, "*.json").is_empty());

    let members = [
        (from, "codex", "inbox-a", sender.device.clone()),
        (to, "claude", "inbox-b", recipient.device.clone()),
    ]
    .map(|(address, harness, session, device)| ThreadMember {
        address: address.into(),
        owner: device.owner.clone(),
        agent_id: device.device_id.clone(),
        harness: harness.into(),
        session: session.into(),
        fingerprint: device.fingerprint(),
        grant_id: grant(),
        device,
    });
    let view = json!({
        "threadRef": thread_ref, "members": members, "createdAt": 1, "lastSeq": 0, "state": "active"
    });
    let posted = json!({"seq": 1});
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:threadShow", Ok(view.clone())),
        ("relay:threadSend", Err("fixture lost the send response")),
        ("relay:threadShow", Ok(view)),
        ("relay:threadSend", Ok(posted.clone())),
    ]
    .into();
    let pending =
        thread_pending_path(&sender.device.owner, &sender.device.device_id, &thread_ref).unwrap();
    let send = || {
        thread_send(
            &thread_ref.creator_owner,
            &thread_ref.thread_id,
            "fixture",
            None,
        )
    };
    assert!(send()
        .unwrap_err()
        .message
        .contains("fixture lost the send response"));
    assert!(pending.exists());
    #[cfg(windows)]
    {
        let attempt: ThreadSendAttempt = read(&pending).unwrap();
        let ciphertext = thread_outbox_path(
            &sender.device.owner,
            &sender.device.device_id,
            &thread_ref,
            &attempt.idempotency_key,
        ).unwrap();
        make_thread_attempt_legacy(&pending);
        make_thread_attempt_legacy(&ciphertext);
    }
    assert_eq!(send().unwrap(), posted);
    assert!(!pending.exists());

    let calls = NATIVE_CALLS.lock().unwrap();
    assert_eq!(
        calls[0].1, calls[1].1,
        "creation retries the same idempotency key"
    );
    assert_eq!(
        calls[3].1, calls[5].1,
        "sending retries the same signed ciphertext"
    );
}

#[cfg(windows)]
fn make_thread_attempt_legacy(path: &Path) {
    let bytes = fs::read(path).unwrap();
    fs::remove_file(path).unwrap();
    crate::storage::write_legacy_outgoing_fixture(path, &bytes, false);
    assert!(
        !crate::storage::path_is_private(path),
        "fixture must have a group owner"
    );
}

#[test]
fn generated_thread_retries_reject_unsafe_records_before_mutation() {
    if !crate::test_support::isolated(
        "relay::tests::generated_thread_retries_reject_unsafe_records_before_mutation",
    ) {
        return;
    }
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let home = tempfile::tempdir().unwrap();
    let (sender, recipient) = cross_org_devices();
    activate(home.path(), &sender, ([1; 32], [2; 32]), vec![]);
    let from = "codex@nuc.10461";
    let to = "claude@wmm.10462";
    let thread_ref = ThreadRef {
        creator_owner: sender.device.owner.clone(),
        thread_id: uuid::Uuid::new_v4().to_string(),
    };
    let members = [
        (from, "codex", "inbox-a", sender.device.clone()),
        (to, "claude", "inbox-b", recipient.device.clone()),
    ]
    .map(|(address, harness, session, device)| ThreadMember {
        address: address.into(),
        owner: device.owner.clone(),
        agent_id: device.device_id.clone(),
        harness: harness.into(),
        session: session.into(),
        fingerprint: device.fingerprint(),
        grant_id: grant(),
        device,
    });
    let view = json!({
        "threadRef": thread_ref, "members": members, "createdAt": 1, "lastSeq": 0, "state": "active",
    });
    let create = || thread_create(from, to, None);
    let send = || {
        thread_send(
            &thread_ref.creator_owner,
            &thread_ref.thread_id,
            "fixture",
            None,
        )
    };
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:threadCreate", Err("lost create response")),
        ("relay:threadShow", Ok(view.clone())),
        ("relay:threadSend", Err("lost send response")),
    ]
    .into();
    assert!(create()
        .unwrap_err()
        .message
        .contains("lost create response"));
    assert!(send().unwrap_err().message.contains("lost send response"));
    let create_path = crate::paths::glob(&root().join("thread-create"), "*.json")
        .pop()
        .unwrap();
    let send_path =
        thread_pending_path(&sender.device.owner, &sender.device.device_id, &thread_ref).unwrap();
    let attempt: ThreadSendAttempt = read(&send_path).unwrap();
    let ciphertext_path = thread_outbox_path(
        &sender.device.owner,
        &sender.device.device_id,
        &thread_ref,
        &attempt.idempotency_key,
    ).unwrap();
    let mut mutations = Vec::new();
    let record_cases = ["shared", "oversized", "symlink"];
    for (path, retry, mutation, max_bytes) in [
        (
            create_path,
            &create as &dyn Fn() -> Result<Value>,
            "relay:threadCreate",
            256 * 1024,
        ),
        (
            send_path,
            &send as &dyn Fn() -> Result<Value>,
            "relay:threadSend",
            256 * 1024,
        ),
        (
            ciphertext_path,
            &send as &dyn Fn() -> Result<Value>,
            "relay:threadSend",
            128_000,
        ),
    ] {
        let bytes = fs::read(&path).unwrap();
        for case in record_cases {
            if case == "symlink" && cfg!(windows) {
                continue;
            }
            if case == "shared" && cfg!(windows) && !crate::storage::legacy_owner_fixture_capable() {
                eprintln!("Administrators is not owner-capable in this token; skipping the legacy shared record case");
                continue;
            }
            match case {
                "shared" => {
                    #[cfg(unix)]
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
                    #[cfg(windows)]
                    {
                        fs::remove_file(&path).unwrap();
                        crate::storage::write_legacy_outgoing_fixture(&path, &bytes, true);
                    }
                }
                "oversized" => {
                    let mut oversized = bytes.clone();
                    oversized.resize(max_bytes + 1, b' ');
                    crate::storage::save_durable(&path, &oversized).unwrap();
                }
                #[cfg(unix)]
                "symlink" => {
                    let link_target = path.with_extension("link-target");
                    fs::remove_file(&path).unwrap();
                    crate::storage::save_durable(&link_target, &bytes).unwrap();
                    std::os::unix::fs::symlink(&link_target, &path).unwrap();
                }
                _ => unreachable!(),
            }
            let mut script = vec![];
            if mutation == "relay:threadSend" {
                script.push(("relay:threadShow", Ok(view.clone())));
            }
            script.push((mutation, Err("unsafe fixture reached mutation")));
            *NATIVE_SCRIPT.lock().unwrap() = script.into();
            NATIVE_CALLS.lock().unwrap().clear();
            retry().unwrap_err();
            if NATIVE_CALLS
                .lock()
                .unwrap()
                .iter()
                .any(|(name, _)| name == mutation)
            {
                mutations.push((path.file_name().unwrap().to_owned(), case));
            }
            assert_eq!(
                fs::read(&path)
                    .unwrap()
                    .iter()
                    .take(bytes.len())
                    .copied()
                    .collect::<Vec<_>>(),
                bytes
            );
            if case == "symlink" {
                assert!(path.symlink_metadata().unwrap().is_symlink());
                fs::remove_file(&path).unwrap();
            }
            crate::storage::save_durable(&path, &bytes).unwrap();
        }
    }
    assert!(
        mutations.is_empty(),
        "unsafe retry records reached Cloudflare: {mutations:?}"
    );
}

#[test]
fn cross_org_address_send_and_correlated_reply_between_two_accounts() {
    if !crate::test_support::isolated("relay::tests::cross_org_address_send_and_correlated_reply_between_two_accounts") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    std::env::set_var("EVERETT_NOTIFY", "none");
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (alice, bob) = cross_org_devices();
    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let address = "claude@wmm.10462";
    let grant_id = grant();
    let rt = tokio::runtime::Runtime::new().unwrap();

    // Alice resolves the named inbox and enqueues a cross-org root request.
    activate(home_a.path(), &alice, ([1; 32], [2; 32]), vec![]);
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        (
            "relay:resolveInbox",
            Ok(json!({"address":address,"owner":bob.device.owner,"device":bob.device,"harness":"claude","session":"inbox-b","grantId":grant_id})),
        ),
        ("relay:enqueue", Ok(json!({"state":"queued"}))),
    ]
    .into();
    let sent = send_address_as(address, "Hello across orgs", Some("req-key"), Some("inbox-a"), Some("codex")).unwrap();
    assert_eq!(sent["external"], true);
    assert_eq!(sent["grant_id"], json!(grant_id));
    assert_eq!(sent["inbox"], json!({"harness":"claude","session":"inbox-b"}));
    let calls = NATIVE_CALLS.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "relay:resolveInbox");
    let request_envelope: Envelope = serde_json::from_value(calls[1].1["envelope"].clone()).unwrap();
    assert_eq!(request_envelope.owner, alice.device.owner);
    assert_eq!(request_envelope.recipient_owner, bob.device.owner);
    assert_eq!(request_envelope.grant_id.as_deref(), Some(grant_id.as_str()));
    assert_eq!(request_envelope.hop, 1);
    assert_eq!(request_envelope.parent, None);
    assert_eq!(request_envelope.to_device, "agent-b");
    match bob.open(&alice.device, &request_envelope, milliseconds()).unwrap() {
        Payload::Inbox { session, harness, external_untrusted, hops, .. } => {
            assert_eq!((session.as_str(), harness.as_str()), ("inbox-b", "claude"));
            assert!(external_untrusted);
            assert_eq!(hops, 1);
        }
        _ => panic!("request must be an inbox payload"),
    }
    drop(calls);

    // Bob picks up the request with its server attestation and imports it.
    activate(home_b.path(), &bob, ([3; 32], [4; 32]), vec![]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let now = milliseconds();
    let mut client = TestClient::fake(vec![
        (
            "relay:pending",
            Ok(pending_page(
                vec![json!({"envelope":request_envelope,"trust":"external-untrusted","inbox":{"address":address,"harness":"claude","session":"inbox-b"},"senderDevice":alice.device})],
                now,
            )),
        ),
        ("relay:observe", Ok(json!({}))),
    ]);
    let mut deferred = false;
    rt.block_on(receive(&mut client, &bob, &ingress, &mut RejectedCache::new(), &mut deferred, true, &mut DormantIngress::default())).unwrap();
    let messages = inbox::read("inbox-b");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["external"], true);
    assert_eq!(messages[0]["untrusted"], true);
    assert_eq!(messages[0]["trust"], "external-untrusted");
    assert_eq!(messages[0]["relay_grant_id"], json!(grant_id));
    assert_eq!(messages[0]["relay_inbox_address"], address);
    assert!(messages[0]["relay_sender_device"].is_object());
    assert!(crate::paths::glob(&root().join("peers"), "*.json").is_empty(), "attested senders never create local pins");
    assert!(receiver_wake::pending(&root(), now).unwrap().is_empty(), "cross-org imports never open receiver wake");

    // Bob replies; the reply binds the attested sender bundle and the same grant.
    let local_id = origin_message_id(FIXTURE_ORIGIN, &local_message_id(&request_envelope));
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:enqueue", Ok(json!({"state":"queued"}))),
        ("relay:observe", Ok(json!({}))),
    ]
    .into();
    let reply = crate::send::reply_as(&local_id, "Correlated reply from Bob", Some("inbox-b"), Some("claude")).unwrap();
    assert_eq!(reply["mode"], "relay-reply");
    let calls = NATIVE_CALLS.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    let reply_envelope: Envelope = serde_json::from_value(calls[0].1["envelope"].clone()).unwrap();
    assert_eq!(reply_envelope.parent, Some(Parent { owner: alice.device.owner.clone(), message_id: request_envelope.message_id.clone() }));
    assert_eq!(reply_envelope.hop, 2);
    assert_eq!(reply_envelope.grant_id.as_deref(), Some(grant_id.as_str()));
    assert_eq!(reply_envelope.to_device, "agent-a");
    assert_eq!(calls[1].1["state"], "replied");
    assert_eq!(calls[1].1["messageId"], json!(request_envelope.message_id));
    drop(calls);

    // The reply was staged and the backend accepted it before this daemon
    // recovered. An unreadable local request must leave the reply encrypted.
    activate(home_a.path(), &alice, ([1; 32], [2; 32]), vec![]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let reply_path = ingress.join(format!("{}.json", local_message_id(&reply_envelope)));
    let attestation = Attestation { inbox: None, sender_device: Some(bob.device.clone()) };
    write(&reply_path, &Staged::new(&reply_envelope, &attestation, FIXTURE_ORIGIN)).unwrap();
    let (receipt, _) = find_outgoing(&alice.device.owner, &request_envelope.message_id).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o644)).unwrap();
    #[cfg(windows)]
    let sharing_lock = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).share_mode(0).open(&receipt).unwrap()
    };
    let mut client = TestClient::fake(vec![]);
    assert_eq!(
        rt.block_on(publish_fixture(&mut client, &alice, &reply_path)).unwrap(),
        StageOutcome::Deferred,
    );
    assert!(reply_path.exists(), "an incomplete receipt lookup must retain the accepted reply");
    assert!(inbox::read("inbox-a").is_empty());
    #[cfg(unix)]
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).unwrap();
    #[cfg(windows)]
    drop(sharing_lock);

    // A readable receipt that proves a binding mismatch is terminal.
    let matching: Outgoing = read(&receipt).unwrap();
    let mut mismatched: Outgoing = read(&receipt).unwrap();
    mismatched.session = "other-inbox".into();
    write(&receipt, &mismatched).unwrap();
    assert_eq!(
        rt.block_on(publish_fixture(&mut client, &alice, &reply_path)).unwrap(),
        StageOutcome::Refused,
    );
    assert!(!reply_path.exists());
    assert!(inbox::read("inbox-a").is_empty());
    write(&receipt, &matching).unwrap();
    write(&reply_path, &Staged::new(&reply_envelope, &attestation, FIXTURE_ORIGIN)).unwrap();

    let saved_receipt = home_a.path().join("original-receipt.saved");
    fs::rename(&receipt, &saved_receipt).unwrap();
    assert_eq!(
        rt.block_on(publish_fixture(&mut client, &alice, &reply_path)).unwrap(),
        StageOutcome::Deferred,
        "a missing original receipt must defer the accepted reply",
    );
    assert!(reply_path.exists());
    assert!(inbox::read("inbox-a").is_empty());
    fs::rename(&saved_receipt, &receipt).unwrap();

    #[cfg(unix)]
    {
        let mut first = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
        first.on_request = Some(Box::new(|_, _| crate::storage::FAIL_SAVE_SYNC.set(true)));
        assert_eq!(
            rt.block_on(publish_fixture(&mut first, &alice, &reply_path)).unwrap(),
            StageOutcome::Deferred,
        );
        assert!(reply_path.exists());
        assert_eq!(read::<Outgoing>(&receipt).unwrap().state, State::Replied);
        assert_eq!(inbox::read("inbox-a").len(), 1);

        let mut blocked = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
        blocked.on_request = Some(Box::new(|_, _| crate::storage::FAIL_SAVE_SYNC.set(true)));
        assert_eq!(
            rt.block_on(publish_fixture(&mut blocked, &alice, &reply_path)).unwrap(),
            StageOutcome::Deferred,
            "stage retired while the already-Replied receipt still could not be synced",
        );
        assert!(reply_path.exists());
    }
    let mut client = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:pending", Ok(pending_page(vec![], milliseconds()))),
    ]);
    rt.block_on(receive(&mut client, &alice, &ingress, &mut RejectedCache::new(), &mut deferred, true, &mut DormantIngress::default())).unwrap();
    assert!(!reply_path.exists());
    let (_, outgoing) = find_outgoing(&alice.device.owner, &request_envelope.message_id).unwrap();
    assert_eq!(outgoing.state, State::Replied);
    let replies = inbox::read("inbox-a");
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["external"], true);
    assert_eq!(replies[0]["untrusted"], true);
    assert_eq!(replies[0]["trust"], "external-untrusted");
}

#[test]
fn cross_org_exact_inbox_mismatch_and_forged_sender_bundle_are_rejected() {
    if !crate::test_support::isolated("relay::tests::cross_org_exact_inbox_mismatch_and_forged_sender_bundle_are_rejected") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    std::env::set_var("EVERETT_NOTIFY", "none");
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (alice, bob) = cross_org_devices();
    let eve = Keys::new(
        json!(["https://issuer.example/", "org", "org-c"]).to_string(),
        "agent-e".into(),
        [9; 32],
        [10; 32],
    );
    let home_b = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    activate(home_b.path(), &bob, ([3; 32], [4; 32]), vec![]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let grant_id = grant();
    let attested_row = |envelope: &Envelope, session: &str| {
        json!({"envelope":envelope,"trust":"external-untrusted","inbox":{"address":"claude@wmm.10462","harness":"claude","session":session},"senderDevice":alice.device})
    };

    // (a) Payload sealed for another session than the attested inbox.
    for (payload_session, inbox_session, harness) in [
        ("other", "inbox-b", "claude"),
        ("inbox-b", "inbox-b", "codex"),
    ] {
        let envelope = cross_org_envelope(&alice, &bob, payload_session, &grant_id);
        let row = if harness == "codex" {
            json!({"envelope":envelope,"inbox":{"address":"claude@wmm.10462","harness":"codex","session":inbox_session},"senderDevice":alice.device})
        } else {
            attested_row(&envelope, inbox_session)
        };
        let mut client = TestClient::fake(vec![(
            "relay:pending",
            Ok(pending_page(vec![row], milliseconds())),
        )]);
        rt.block_on(receive(&mut client, &bob, &ingress, &mut RejectedCache::new(), &mut false, true, &mut DormantIngress::default())).unwrap();
        assert!(inbox::read("inbox-b").is_empty() && inbox::read("other").is_empty());
        assert_eq!(client.calls.len(), 1, "nothing authorized, observed, or imported");
    }

    // (c) A root row with a sender bundle but no inbox binding.
    let envelope = cross_org_envelope(&alice, &bob, "inbox-b", &grant_id);
    let mut client = TestClient::fake(vec![(
        "relay:pending",
        Ok(pending_page(
            vec![json!({"envelope":envelope,"trust":"external-untrusted","senderDevice":alice.device})],
            milliseconds(),
        )),
    )]);
    rt.block_on(receive(&mut client, &bob, &ingress, &mut RejectedCache::new(), &mut false, true, &mut DormantIngress::default())).unwrap();
    assert!(inbox::read("inbox-b").is_empty());
    assert_eq!(client.calls.len(), 1);

    // (d) A sender bundle that does not match the sealed envelope.
    let envelope = cross_org_envelope(&alice, &bob, "inbox-b", &grant_id);
    let mut client = TestClient::fake(vec![(
        "relay:pending",
        Ok(pending_page(
            vec![json!({"envelope":envelope,"trust":"external-untrusted","inbox":{"address":"claude@wmm.10462","harness":"claude","session":"inbox-b"},"senderDevice":eve.device})],
            milliseconds(),
        )),
    )]);
    rt.block_on(receive(&mut client, &bob, &ingress, &mut RejectedCache::new(), &mut false, true, &mut DormantIngress::default())).unwrap();
    assert!(inbox::read("inbox-b").is_empty());
    assert_eq!(client.calls.len(), 1);

    // (e) A staged record whose attested inbox was tampered with on disk.
    let envelope = cross_org_envelope(&alice, &bob, "inbox-b", &grant_id);
    let staged_path = ingress.join("tampered.json");
    write(
        &staged_path,
        &Staged::new(
            &envelope,
            &Attestation {
                inbox: Some(InboxBinding {
                    address: "claude@wmm.10462".into(),
                    harness: "claude".into(),
                    session: "tampered".into(),
                }),
                sender_device: Some(alice.device.clone()),
            },
            FIXTURE_ORIGIN,
        ),
    )
    .unwrap();
    let mut client = TestClient::fake(vec![]);
    rt.block_on(publish_fixture(&mut client, &bob, &staged_path)).unwrap();
    assert!(!staged_path.exists(), "a tampered stage is refused and removed");
    assert!(inbox::read("inbox-b").is_empty() && inbox::read("tampered").is_empty());
    assert!(client.calls.is_empty());
}

#[test]
fn cross_org_denied_sender_and_revoked_grant_are_rejected() {
    if !crate::test_support::isolated("relay::tests::cross_org_denied_sender_and_revoked_grant_are_rejected") {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    std::env::set_var("EVERETT_NOTIFY", "none");
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    let (alice, bob) = cross_org_devices();
    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let address = "claude@wmm.10462";
    let grant_id = grant();
    let rt = tokio::runtime::Runtime::new().unwrap();

    // A denied resolve leaves no enqueue attempt and no outgoing record.
    activate(home_a.path(), &alice, ([1; 32], [2; 32]), vec![]);
    *NATIVE_SCRIPT.lock().unwrap() = vec![(
        "relay:resolveInbox",
        Err("Cloudflare relay denied resolveInbox (HTTP 403, inbox_not_allowed)"),
    )]
    .into();
    let error = send_address_as(address, "denied", None, None, None).unwrap_err();
    assert!(denied(&error));
    assert_eq!(NATIVE_CALLS.lock().unwrap().len(), 1);
    assert!(crate::paths::glob(&root().join("outgoing"), "*.json").is_empty());

    // A grant revoked between resolve and enqueue surfaces the denial.
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        (
            "relay:resolveInbox",
            Ok(json!({"address":address,"owner":bob.device.owner,"device":bob.device,"harness":"claude","session":"inbox-b","grantId":grant_id})),
        ),
        ("relay:enqueue", Err("Cloudflare relay denied: revoked grant")),
    ]
    .into();
    let error = send_address_as(address, "revoked", Some("revoked-key"), None, None).unwrap_err();
    assert!(denied(&error));

    // Receiver side: a staged cross-org row whose observe reports revocation is
    // removed without import once our own identity is verified.
    activate(home_b.path(), &bob, ([3; 32], [4; 32]), vec![]);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let envelope = cross_org_envelope(&alice, &bob, "inbox-b", &grant_id);
    let staged_path = ingress.join("revoked.json");
    write(
        &staged_path,
        &Staged::new(
            &envelope,
            &Attestation {
                inbox: Some(InboxBinding {
                    address: address.into(),
                    harness: "claude".into(),
                    session: "inbox-b".into(),
                }),
                sender_device: Some(alice.device.clone()),
            },
            FIXTURE_ORIGIN,
        ),
    )
    .unwrap();
    let mut client = TestClient::fake(vec![
        ("relay:observe", Err("Cloudflare relay denied: revoked grant")),
        ("relay:whoami", Ok(json!({"owner":bob.device.owner,"deviceId":bob.device.device_id}))),
    ]);
    client.observation_rejection = Some((403, "inbox_not_allowed"));
    rt.block_on(publish_fixture(&mut client, &bob, &staged_path)).unwrap();
    assert!(!staged_path.exists());
    assert!(inbox::read("inbox-b").is_empty());

    // A reply attempt after revocation errors instead of posting.
    let mut client = TestClient::fake(vec![
        (
            "relay:pending",
            Ok(pending_page(
                vec![json!({"envelope":envelope,"trust":"external-untrusted","inbox":{"address":address,"harness":"claude","session":"inbox-b"},"senderDevice":alice.device})],
                milliseconds(),
            )),
        ),
        ("relay:observe", Ok(json!({}))),
    ]);
    let mut deferred = false;
    rt.block_on(receive(&mut client, &bob, &ingress, &mut RejectedCache::new(), &mut deferred, true, &mut DormantIngress::default())).unwrap();
    assert_eq!(inbox::read("inbox-b").len(), 1);
    *NATIVE_SCRIPT.lock().unwrap() = vec![(
        "relay:enqueue",
        Err("Cloudflare relay denied: revoked grant"),
    )]
    .into();
    let local_id = origin_message_id(FIXTURE_ORIGIN, &local_message_id(&envelope));
    assert!(crate::send::reply_as(&local_id, "too late", Some("inbox-b"), Some("claude")).is_err());
    let paths = crate::paths::glob(&root().join("outgoing"), "*.json");
    assert_eq!(paths.len(), 1);
    let reply_out: Outgoing = read(&paths[0]).unwrap();
    assert!(!reply_out.posted, "the denied reply stays an unposted retry record");
    assert!(reply_out.reply_pending.is_some());
}

#[test]
fn local_access_policy_enforces_cross_org_send_and_receive_rules() {
    if !crate::test_support::isolated(
        "relay::tests::local_access_policy_enforces_cross_org_send_and_receive_rules",
    ) {
        return;
    }
    let _env = RECEIVER_ENV_LOCK.lock().unwrap();
    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let owner_a = r#"["https://issuer.example/","org","org-a"]"#;
    let owner_b = r#"["https://issuer.example/","org","org-b"]"#;
    let alice = Keys::new(owner_a.into(), "agent-a".into(), [1; 32], [2; 32]);
    let bob = Keys::new(owner_b.into(), "agent-b".into(), [3; 32], [4; 32]);
    let address = "claude@wmm.10462";
    let grant_id = "grant-0123456789abcdef0123456789abcdef";

    // Outbound cross-org send is blocked when local access disables external sends.
    activate(home_a.path(), &alice, ([1; 32], [2; 32]), vec![]);
    crate::access::set_settings(None, Some("allowlist"), Some(false), None).unwrap();
    *NATIVE_SCRIPT.lock().unwrap() = vec![(
        "relay:resolveInbox",
        Ok(json!({"address":address,"owner":bob.device.owner,"device":bob.device,"harness":"claude","session":"inbox-b","grantId":grant_id})),
    )]
    .into();
    let err = send_address_as(address, "hello", Some("blocked-out"), None, None).unwrap_err();
    assert!(err.message.contains("disabled by local access policy"), "{}", err.message);

    // Incoming cross-org receive respects mode, allowlist, and blocklist rules.
    activate(home_b.path(), &bob, ([3; 32], [4; 32]), vec![]);
    let envelope = cross_org_envelope(&alice, &bob, "inbox-b", grant_id);
    let attestation = Attestation {
        inbox: Some(InboxBinding {
            address: address.into(),
            harness: "claude".into(),
            session: "inbox-b".into(),
        }),
        sender_device: Some(alice.device.clone()),
    };
    let now = milliseconds();

    crate::access::set_settings(None, Some("same-account"), None, None).unwrap();
    assert!(import_inner(&bob, &envelope, &attestation, now, true).is_err());
    assert!(inbox::read("inbox-b").is_empty());

    crate::access::set_settings(None, Some("allowlist"), None, None).unwrap();
    crate::access::allow_sender(
        None,
        owner_a,
        "agent-other",
        Some(address),
        None,
        false,
    )
    .unwrap();
    assert!(import_inner(&bob, &envelope, &attestation, now, true).is_err());

    crate::access::allow_sender(
        None,
        owner_a,
        &alice.device.device_id,
        Some(address),
        Some("Alice"),
        false,
    )
    .unwrap();
    import_at_origin(&bob, &envelope, &attestation, now, true, Some(FIXTURE_ORIGIN), IngressSource::Pending).unwrap();
    assert_eq!(inbox::read("inbox-b").len(), 1);

    // Turning off external sends also blocks cross-org replies and background reconcile retries.
    crate::access::set_settings(None, Some("allowlist"), Some(false), None).unwrap();
    let local_id = origin_message_id(FIXTURE_ORIGIN, &local_message_id(&envelope));
    let reply_err =
        crate::send::reply_as(&local_id, "blocked reply", Some("inbox-b"), Some("claude"))
            .unwrap_err();
    assert!(
        reply_err.message.contains("disabled by local access policy"),
        "{}",
        reply_err.message
    );
    assert!(crate::paths::glob(&root().join("outgoing"), "*.json").is_empty());

    // Simulate a pre-existing unposted cross-org outgoing record: reconcile must not post it while external sends are off.
    let pending_reply_pin = Paired {
        device: alice.device.clone(),
        deployment: deployment().unwrap(),
        grant_id: Some(grant_id.into()),
    };
    let reply_payload = Payload::Inbox {
        session: "inbox-a".into(),
        harness: "codex".into(),
        text: "queued earlier".into(),
        from: "inbox-b".into(),
        from_harness: "claude".into(),
        from_card: String::new(),
        reply_to: envelope.message_id.clone(),
        hops: 2,
        external_untrusted: true,
        recipient_generation: None,
    };
    let (reply_path, _) = prepare_for(
        address,
        pending_reply_pin,
        true,
        "reconcile-blocked-key",
        &reply_payload,
        &bob,
        Some(Parent {
            owner: envelope.owner.clone(),
            message_id: envelope.message_id.clone(),
        }),
        None,
        None,
    )
    .unwrap();
    let mut client = TestClient::fake(vec![]);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(reconcile(&mut client, &bob, &mut RejectedCache::new(), &mut ReconcileCache::default()))
        .unwrap();
    let still_unposted: Outgoing = read(&reply_path).unwrap();
    assert!(!still_unposted.posted);

    crate::access::set_settings(None, Some("allowlist"), Some(true), None).unwrap();
    crate::access::deny_sender(None, owner_a, None, Some("stop")).unwrap();
    let envelope2 = cross_org_envelope(&alice, &bob, "inbox-b", grant_id);
    assert!(import_inner(&bob, &envelope2, &attestation, now, true).is_err());
    assert_eq!(inbox::read("inbox-b").len(), 1);
}

#[test]
fn hermes_ingress_parks_unbound_rows_and_waits_for_the_original_generation() {
    if !crate::test_support::isolated("relay::tests::hermes_ingress_parks_unbound_rows_and_waits_for_the_original_generation") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let (alice, bob) = cross_org_devices();
    activate(home.path(), &bob, ([3; 32], [4; 32]), vec![]);
    let address = "hermes@wmm.10462";
    let grant_id = grant();
    crate::access::set_settings(None, Some("allowlist"), None, None).unwrap();
    crate::access::allow_sender(None, &alice.device.owner, &alice.device.device_id, Some(address), None, false).unwrap();
    let mut request = payload(1);
    let Payload::Inbox { harness, .. } = &mut request else { unreachable!() };
    *harness = "hermes".into();
    let envelope = alice.seal(&bob.device, "missing-profile", &request, milliseconds(), TTL, Some(grant_id), None).unwrap();
    let unstaged = alice.seal(&bob.device, "unstaged-unbound", &request, milliseconds(), TTL, Some(grant()), None).unwrap();
    let attestation = Attestation {
        sender_device: Some(alice.device.clone()),
        inbox: Some(InboxBinding { address: address.into(), harness: "hermes".into(), session: "recipient".into() }),
    };
    for publish in [false, true] {
        let error = import_inner(&bob, &envelope, &attestation, milliseconds(), publish).unwrap_err();
        assert_eq!(error.code, INBOX_UNAVAILABLE, "{error:?}");
    }
    assert!(inbox::read("recipient").is_empty());

    let profile = home.path().join(".hermes");
    fixture_hermes_db(&profile, "recipient");

    let legacy = Staged::new(&envelope, &attestation, FIXTURE_ORIGIN);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let path = ingress.join(format!("{}.json", local_message_id(&envelope)));
    write(&path, &legacy).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![]);
    rt.block_on(publish_staged(&mut client, &bob, &path, &legacy)).unwrap();
    assert!(client.calls.is_empty());
    assert!(inbox::read("recipient").is_empty());
    assert!(path.exists());

    assert!(matches!(
        import_at_origin(&bob, &envelope, &attestation, milliseconds(), false, None, IngressSource::Pending).unwrap(),
        ImportCheck::Dormant(DormantHermes::Unbound(_))
    ));
    assert!(inbox::read("recipient").is_empty());
    let recipient = inbox::Recipient::new("recipient", "hermes");
    let original_generation = recipient.installation(false).unwrap().unwrap();
    let Payload::Inbox { recipient_generation, .. } = &mut request else { unreachable!() };
    *recipient_generation = Some(original_generation.route_token("recipient"));
    let bound = alice.seal(&bob.device, "bound-profile", &request, milliseconds(), TTL, Some(grant()), None).unwrap();
    let pending = alice.seal(&bob.device, "pending-bound", &request, milliseconds(), TTL, Some(grant()), None).unwrap();
    let original = home.path().join("original");
    fs::rename(&profile, &original).unwrap();
    fixture_hermes_db(&profile, "recipient");
    assert!(matches!(
        import_at_origin(&bob, &bound, &attestation, milliseconds(), false, None, IngressSource::Pending).unwrap(),
        ImportCheck::Dormant(DormantHermes::Waiting { .. })
    ));
    assert!(inbox::read("recipient").is_empty());
    fs::remove_dir_all(&profile).unwrap();
    fs::rename(&original, &profile).unwrap();
    let ImportCheck::Ready(Some(installation)) =
        import_at_origin(&bob, &bound, &attestation, milliseconds(), false, None, IngressSource::Pending).unwrap()
    else { panic!("expected the original installation to qualify") };
    let mut bound_stage = Staged::new(&bound, &attestation, FIXTURE_ORIGIN);
    bound_stage.installation = Some(installation.clone());
    let bound_path = stage_path(&ingress, FIXTURE_ORIGIN, &bound);
    write(&bound_path, &bound_stage).unwrap();

    fs::rename(&profile, &original).unwrap();
    let source = IngressSource::Staged(Some(&installation));
    let page = |envelopes: &[Envelope]| json!({
        "serverNow":milliseconds(),
        "envelopes":envelopes.iter().map(|envelope| json!({
            "envelope":envelope,"inbox":attestation.inbox,"senderDevice":attestation.sender_device
        })).collect::<Vec<_>>(),
        "isDone":true, "continueCursor":""
    });
    let mut deferred = false;
    let mut dormant = DormantIngress::default();
    let mut rejected = RejectedCache::new();
    let mut client = TestClient::fake(vec![("relay:pending", Ok(page(&[])))]);
    assert!(!rt.block_on(receive(&mut client, &bob, &ingress, &mut rejected, &mut deferred, true, &mut dormant)).unwrap().published,
        "a missing stage owner must not count as relay activity");
    assert!(!deferred && !has_stage(&bob, &ingress, &dormant));
    let tick = tokio::time::Instant::now();
    let delay = Duration::from_secs;
    crate::registry::AFTER_INBOX_OWNER_SCAN.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|| panic!("parked generation miss scanned other harnesses")));
    });
    assert!(bound_path.exists() && !dormant.reconsider(milliseconds(), tick));
    assert!(crate::registry::AFTER_INBOX_OWNER_SCAN.with(|hook| hook.borrow_mut().take().is_some()));

    fixture_hermes_db(&profile, "recipient");
    assert!(matches!(
        import_at_origin(&bob, &bound, &attestation, milliseconds(), true, None, source).unwrap(),
        ImportCheck::Dormant(DormantHermes::Waiting { .. })
    ));
    assert!(inbox::read("recipient").is_empty());
    let mut client = TestClient::fake(vec![("relay:pending", Ok(page(&[envelope, unstaged, pending.clone()])))]);
    let busy = rt.block_on(receive(&mut client, &bob, &ingress, &mut rejected, &mut deferred, true, &mut dormant)).unwrap().published;
    assert!(!busy, "dormant Hermes stages must not hold polling at five seconds");
    assert!(!deferred, "dormant envelopes must not trigger backend retries");
    assert!(path.exists() && bound_path.exists(), "retain the staged ciphertext");
    assert!(!has_stage(&bob, &ingress, &dormant));
    assert!(!dormant.reconsider(milliseconds(), tick + delay(5)), "a replacement generation cannot resume delivery");

    assert!(!dormant.reconsider(milliseconds(), tick + delay(10)), "the replacement still cannot resume delivery");
    fs::remove_dir_all(&profile).unwrap();
    fs::rename(&original, &profile).unwrap();
    assert!(!dormant.reconsider(milliseconds(), tick + delay(19)), "a second miss doubles the interval");
    assert!(dormant.reconsider(milliseconds(), tick + delay(20)));
    assert!(has_stage(&bob, &ingress, &dormant));
    let mut client = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:pending", Ok(page(&[pending]))),
        ("relay:observe", Ok(json!({}))),
    ]);
    assert!(rt.block_on(receive(&mut client, &bob, &ingress, &mut rejected, &mut deferred, true, &mut dormant)).unwrap().published);
    assert!(path.exists() && !bound_path.exists());
    assert!(!has_stage(&bob, &ingress, &dormant));
    assert_eq!(inbox::read("recipient").len(), 2);
}

#[test]
fn dormant_hermes_retry_resets_when_mail_is_parked_and_when_a_generation_matches() {
    if !crate::test_support::isolated("relay::tests::dormant_hermes_retry_resets_when_mail_is_parked_and_when_a_generation_matches") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("EVERETT_HOME", home.path());
    let profile = home.path().join(".hermes");
    let database = profile.join("state.db");
    fixture_hermes_db(&profile, "first");
    let generation = verified_hermes_generation("first").unwrap();
    let parked_database = profile.join("parked.db");
    fs::rename(&database, &parked_database).unwrap();

    let mut dormant = DormantIngress::default();
    let waiting = |session: &str| DormantHermes::Waiting {
        session: session.into(),
        generation: HermesGeneration::Installation(generation.clone()),
    };
    let now = milliseconds();
    let start = tokio::time::Instant::now();
    let tick = |seconds| start + Duration::from_secs(seconds);
    dormant.park("stale.json".into(), waiting("stale"), None);
    for seconds in [0, 5, 15, 35, 75, 155, 315] {
        assert!(!dormant.reconsider(now, tick(seconds)));
    }

    dormant.park("first.json".into(), waiting("first"), None);
    dormant.park("second.json".into(), waiting("second"), None);
    assert!(!dormant.reconsider(now, tick(320)));
    fs::rename(&parked_database, &database).unwrap();
    assert!(dormant.reconsider(now, tick(325)), "new mail should not inherit a five-minute wait");
    assert!(!dormant.entries.contains_key(Path::new("first.json")));
    assert!(dormant.entries.contains_key(Path::new("second.json")));

    rusqlite::Connection::open(database).unwrap().execute("INSERT INTO sessions VALUES ('second')", []).unwrap();
    assert!(!dormant.reconsider(now, tick(329)), "matching resets the retry interval to five seconds");
    assert!(dormant.reconsider(now, tick(330)), "remaining mail should be reconsidered after five seconds");
    assert!(!dormant.entries.contains_key(Path::new("second.json")));
    assert!(dormant.entries.contains_key(Path::new("stale.json")));
}

#[test]
fn listener_parks_a_bound_hermes_stage_until_wal_verification_recovers() {
    if !crate::test_support::isolated("relay::tests::listener_parks_a_bound_hermes_stage_until_wal_verification_recovers") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let (alice, bob) = cross_org_devices();
    activate(home.path(), &bob, ([3; 32], [4; 32]), vec![]);
    let address = "hermes@wmm.10462";
    crate::access::set_settings(None, Some("allowlist"), None, None).unwrap();
    crate::access::allow_sender(None, &alice.device.owner, &alice.device.device_id, Some(address), None, false).unwrap();
    let profile = home.path().join(".hermes");
    fixture_hermes_db(&profile, "recipient");
    let database = profile.join("state.db");
    let wal = rusqlite::Connection::open(&database).unwrap();
    wal.execute("UPDATE state_meta SET value=?1 WHERE key='db_file_generation'", ["a".repeat(32)]).unwrap();
    wal.pragma_update(None, "application_id", 0x2aaaaaaa).unwrap();
    let installation = inbox::Recipient::new("recipient", "hermes").installation(false).unwrap().unwrap();
    let mut request = payload(1);
    let Payload::Inbox { harness, recipient_generation, .. } = &mut request else { unreachable!() };
    *harness = "hermes".into();
    *recipient_generation = Some(installation.route_token("recipient"));
    let envelope = alice.seal(&bob.device, "wal-mismatch", &request, milliseconds(), TTL, Some(grant()), None).unwrap();
    let attestation = Attestation {
        sender_device: Some(alice.device.clone()),
        inbox: Some(InboxBinding { address: address.into(), harness: "hermes".into(), session: "recipient".into() }),
    };
    let mut stage = Staged::new(&envelope, &attestation, FIXTURE_ORIGIN);
    stage.installation = Some(installation);
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let path = stage_path(&ingress, FIXTURE_ORIGIN, &envelope);
    write(&path, &stage).unwrap();
    wal.pragma_update(None, "journal_mode", "WAL").unwrap();
    wal.execute("INSERT INTO state_meta VALUES ('everett_delivery_epoch', ?1)", ["b".repeat(32)]).unwrap();
    assert!(crate::adapters::hermes::inbox_profile("recipient").err().unwrap().message.contains("database and WAL delivery generations differ"));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let page = json!({"serverNow":milliseconds(),"envelopes":[],"isDone":true,"continueCursor":""});
    let mut rejected = RejectedCache::new();
    let mut deferred = false;
    let mut dormant = DormantIngress::default();
    let mut client = TestClient::fake(vec![("relay:pending", Ok(page.clone()))]);
    assert!(!rt.block_on(receive(&mut client, &bob, &ingress, &mut rejected, &mut deferred, true, &mut dormant)).unwrap().published);
    assert!(path.exists() && inbox::read("recipient").is_empty());
    assert!(!deferred && !has_stage(&bob, &ingress, &dormant), "push listener would schedule another backend poll");
    assert!(matches!(
        import_at_origin(&bob, &envelope, &attestation, milliseconds(), false, None, IngressSource::Pending).unwrap(),
        ImportCheck::Dormant(DormantHermes::Waiting { .. })
    ));
    let tick = tokio::time::Instant::now();
    assert!(!dormant.reconsider(milliseconds(), tick));

    wal.execute("DELETE FROM state_meta WHERE key='everett_delivery_epoch'", []).unwrap();
    wal.pragma_update(None, "wal_checkpoint", "TRUNCATE").unwrap();
    assert!(dormant.reconsider(milliseconds(), tick + Duration::from_secs(5)));
    assert!(has_stage(&bob, &ingress, &dormant));
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({}))), ("relay:pending", Ok(page))]);
    assert!(rt.block_on(receive(&mut client, &bob, &ingress, &mut rejected, &mut deferred, true, &mut dormant)).unwrap().published);
    assert!(!path.exists());
    assert_eq!(inbox::read("recipient").len(), 1);
}

fn fixture_hermes_db(home: &Path, session: &str) {
    fs::create_dir_all(home).unwrap();
    let db = rusqlite::Connection::open(home.join("state.db")).unwrap();
    db.execute("CREATE TABLE sessions (id TEXT PRIMARY KEY)", []).unwrap();
    db.execute_batch("CREATE TABLE state_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
    db.execute("INSERT INTO state_meta VALUES ('db_file_generation', ?)", [uuid::Uuid::new_v4().simple().to_string()]).unwrap();
    db.execute("INSERT INTO sessions VALUES (?)", [session]).unwrap();
}

#[test]
fn hermes_relay_reply_keeps_request_installation_and_protects_idempotency() {
    if !crate::test_support::isolated("relay::tests::hermes_relay_reply_keeps_request_installation_and_protects_idempotency") {
        return;
    }
    let root_dir = tempfile::tempdir().unwrap();
    let (local, remote) = devices();
    activate(root_dir.path(), &local, ([1; 32], [2; 32]), vec![remote.device.clone()]);
    let pin = Paired { device: remote.device.clone(), deployment: "https://relay.example".into(), grant_id: None };
    let a = root_dir.path().join("hermes-a");
    let b = root_dir.path().join("hermes-b");
    for path in [&a, &b] {
        fixture_hermes_db(path, "sender");
    }
    let recipient = inbox::Recipient::new("sender", "hermes");
    std::env::set_var("HERMES_HOME", &a);
    let a_installation = recipient.installation(true).unwrap();
    let mut request = payload(1);
    let Payload::Inbox { from_harness, .. } = &mut request else { unreachable!() };
    *from_harness = "hermes".into();
    let (path, outgoing) = prepare_for("remote", pin.clone(), true, "request-key", &request, &local, None, a_installation.clone(), None).unwrap();

    std::env::set_var("HERMES_HOME", &b);
    let b_installation = recipient.installation(true).unwrap();
    assert_ne!(a_installation, b_installation);
    assert!(prepare_for("remote", pin, true, "request-key", &request, &local, None, b_installation, None).is_err());
    let parent = Parent { owner: local.device.owner.clone(), message_id: outgoing.envelope.message_id.clone() };
    let reply = remote.seal(&local.device, "test-reply", &Payload::Inbox {
        session: "sender".into(),
        harness: "hermes".into(),
        text: "for the original installation".into(),
        from: "recipient".into(),
        from_harness: "codex".into(),
        from_card: String::new(),
        reply_to: parent.message_id.clone(),
        hops: 2,
        external_untrusted: false,
        recipient_generation: None,
    }, milliseconds(), TTL, None, Some(parent)).unwrap();

    import(&local, &reply, milliseconds()).unwrap();
    assert!(inbox::pending_for(recipient, None).is_empty());
    std::env::set_var("HERMES_HOME", &a);
    assert_eq!(inbox::pending_for(recipient, None)[0]["text"], "for the original installation");
    assert_eq!(read::<Outgoing>(&path).unwrap().state, State::Replied);
    assert_eq!(agent_status_for(&outgoing.envelope.message_id, recipient).unwrap()["state"], "replied");
    std::env::set_var("HERMES_HOME", &b);
    let error = agent_status_for(&outgoing.envelope.message_id, recipient).unwrap_err();
    assert!(error.message.contains("another session or delivery generation"), "{error}");
}

fn publication_fixture() -> (tempfile::TempDir, Keys, PathBuf, Envelope) {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("EVERETT_AUTH_PROVIDER", "cloudflare");
    std::env::set_var("EVERETT_NOTIFY", "none");
    let (sender, recipient) = cross_org_devices();
    activate(home.path(), &recipient, ([3; 32], [4; 32]), vec![]);
    let project = home.path().join(".claude/projects/fixture");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("recipient.jsonl"),
        r#"{"sessionId":"recipient","type":"ai-title","aiTitle":"Recipient"}"#,
    ).unwrap();
    let ingress = root().join("ingress");
    crate::storage::private_dir(&ingress).unwrap();
    let envelope = cross_org_envelope(&sender, &recipient, "recipient", &grant());
    let stage = stage_path(&ingress, FIXTURE_ORIGIN, &envelope);
    let attestation = Attestation {
        inbox: Some(InboxBinding {
            address: "claude@nuc.10461".into(),
            harness: "claude".into(),
            session: "recipient".into(),
        }),
        sender_device: Some(sender.device),
    };
    write(&stage, &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN)).unwrap();
    (home, recipient, stage, envelope)
}

#[test]
fn round_eleven_unreadable_inbox_keeps_the_accepted_stage() {
    if !crate::test_support::isolated("relay::tests::round_eleven_unreadable_inbox_keeps_the_accepted_stage") {
        return;
    }
    let (_home, recipient, stage, _) = publication_fixture();
    let target = inbox::path("recipient").unwrap();
    crate::storage::private_dir(target.parent().unwrap()).unwrap();
    let corrupt = b"\"\xff\"\n";
    crate::storage::save(&target, corrupt).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    let outcome = rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap();
    assert!(inbox::read_inbox("recipient", false).unwrap().is_empty());
    assert!(client.responses.is_empty(), "the backend accepted the staged row");
    assert!(stage.exists(), "publication retired the only ciphertext with an unreadable inbox");
    assert_eq!(outcome, StageOutcome::Deferred);
    assert_eq!(fs::read(&target).unwrap(), corrupt);

    fs::remove_file(&target).unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    let staged = read_staged(&stage).unwrap();
    rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap();
    let rows = fs::read(&target).unwrap();
    for (bad_row, diagnostic) in [
        (corrupt.as_slice(), "invalid UTF-8 on line 2"),
        (b"{\"id\":\n".as_slice(), "malformed record on line 2"),
        (b"{\"id\":\"missing-text\"}".as_slice(), "malformed record on line 2"),
    ] {
        let mut with_corruption = rows.clone();
        with_corruption.extend_from_slice(bad_row);
        crate::storage::save(&target, &with_corruption).unwrap();
        write(&stage, &staged).unwrap();
        let error = inbox::post("recipient", "blocked", "", "message", "", 0, "", "", None).unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
        assert!(error.message.contains(&*target.to_string_lossy()), "{error}");
        let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
        assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Deferred);
        assert!(stage.exists(), "a matching row before corruption cannot settle publication");
        assert_eq!(inbox::pending("recipient", None).len(), 1);
        assert_eq!(fs::read(&target).unwrap(), with_corruption);
    }
    crate::storage::save(&target, &rows).unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    assert!(!stage.exists());
    assert_eq!(inbox::pending("recipient", None).len(), 1);
}

#[test]
fn round_eleven_claims_stay_on_the_publishing_origin() {
    if !crate::test_support::isolated("relay::tests::round_eleven_claims_stay_on_the_publishing_origin") {
        return;
    }
    let (_home, recipient, stage, envelope) = publication_fixture();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client_a = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:observe", Ok(json!({}))),
    ]);
    rt.block_on(publish_fixture(&mut client_a, &recipient, &stage)).unwrap();
    let mid = origin_message_id(FIXTURE_ORIGIN, &local_message_id(&envelope));
    inbox::claim_pending(inbox::Recipient::new("recipient", "claude"), &[&mid]).unwrap();

    let mut client_b = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    client_b.origin = "https://other-relay.example".into();
    let mut cache = ReconcileCache::default();
    let mut rejected = RejectedCache::new();
    assert!(!rt.block_on(reconcile(&mut client_b, &recipient, &mut rejected, &mut cache)).unwrap(),
        "relay B received a claim for relay A's inbox");
    assert!(client_b.calls.is_empty());
    assert!(rt.block_on(reconcile(&mut client_a, &recipient, &mut rejected, &mut cache)).unwrap());
    assert_eq!(client_a.calls.len(), 2);
    assert_eq!(client_a.calls[1].1["state"], "claimed");
    assert_eq!(client_a.calls[1].1["messageId"], envelope.message_id);

    let target = inbox::path("recipient").unwrap();
    let mut legacy = inbox::read("recipient").pop().unwrap();
    assert_eq!(legacy.remove("relay_origin"), Some(json!(FIXTURE_ORIGIN)));
    crate::storage::save(&target, &serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(!rt.block_on(reconcile(&mut client_b, &recipient, &mut rejected, &mut cache)).unwrap());
    assert!(!rt.block_on(reconcile(&mut client_a, &recipient, &mut rejected, &mut cache)).unwrap());
    assert!(client_b.calls.is_empty());
    assert_eq!(client_a.calls.len(), 2);
}

#[test]
fn round_eleven_reply_cannot_write_a_retry_on_another_origin() {
    if !crate::test_support::isolated("relay::tests::round_eleven_reply_cannot_write_a_retry_on_another_origin") {
        return;
    }
    let (_home, recipient, stage, envelope) = publication_fixture();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap();
    let original = inbox::read("recipient").pop().unwrap();
    let who = serde_json::from_value(json!({"sender":"recipient","from_harness":"claude","from_card":""})).unwrap();

    let mut legacy = original.clone();
    legacy.remove("relay_origin");
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:enqueue", Err("Cloudflare relay denied: invalid_parent_lineage")),
    ].into();
    std::env::set_var("EVERETT_AUTH_BASE_URL", "https://other-relay.example");
    let reply = || retain_reply(&original, "Reply from the recipient", &who, inbox::Recipient::sender(&who), 2);
    assert!(reply().is_err());
    assert!(NATIVE_CALLS.lock().unwrap().is_empty(), "relay B received a reply to relay A's inbox");
    let receipts = || crate::paths::glob(&root().join("outgoing"), "*.json");
    assert!(receipts().is_empty(), "a rejected reply on B reserved the retry key");

    std::env::remove_var("EVERETT_AUTH_BASE_URL");
    assert!(retain_reply(&legacy, "Reply from the recipient", &who, inbox::Recipient::sender(&who), 2).is_err());
    assert!(receipts().is_empty(), "legacy inbox rows have no verified origin to reserve a retry");
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:enqueue", Ok(json!({"state":"queued"}))),
        ("relay:observe", Ok(json!({}))),
    ].into();
    assert_eq!(reply().unwrap()["mode"], "relay-reply");
    let paths = receipts();
    assert_eq!(paths.len(), 1);
    let receipt: Outgoing = read(&paths[0]).unwrap();
    assert_eq!(receipt.bound_origin(), Some(FIXTURE_ORIGIN));
    assert_eq!(receipt.envelope.parent.unwrap().message_id, envelope.message_id);
}

#[test]
fn round_eleven_cross_owner_expiry_keeps_uncertain_ciphertext() {
    if !crate::test_support::isolated("relay::tests::round_eleven_cross_owner_expiry_keeps_uncertain_ciphertext") {
        return;
    }
    let (_home, recipient, stage, envelope) = publication_fixture();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let attestation = read_staged(&stage).unwrap().attestation();
    // The sender's observation commits, but the recipient's commit fails.
    let mut lost = TestClient::fake(vec![("relay:observe", Err("recipient write failed"))]);
    assert_eq!(rt.block_on(publish_fixture(&mut lost, &recipient, &stage)).unwrap(), StageOutcome::Deferred);
    assert!(stage.exists());
    let mut expiry = TestClient::fake(vec![
        ("relay:observe", Err("Cloudflare relay denied: message_expired")),
        ("relay:whoami", Ok(json!({"owner":recipient.device.owner,"deviceId":recipient.device.device_id}))),
    ]);
    expiry.observation_rejection = Some((403, "message_expired"));
    assert_eq!(rt.block_on(publish_fixture(&mut expiry, &recipient, &stage)).unwrap(), StageOutcome::Deferred,
        "a legacy expiry response cannot prove the sender did not commit delivery");
    assert!(stage.exists());
    assert!(inbox::read("recipient").is_empty());

    let mut completed = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt.block_on(publish_fixture(&mut completed, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    assert!(!stage.exists());
    assert_eq!(inbox::pending("recipient", None)[0]["relay_message_id"], envelope.message_id);

    let (sender, _) = cross_org_devices();
    let undelivered = cross_org_envelope(&sender, &recipient, "recipient", &grant());
    let other = stage_path(stage.parent().unwrap(), FIXTURE_ORIGIN, &undelivered);
    write(&other, &Staged::new(&undelivered, &attestation, FIXTURE_ORIGIN)).unwrap();
    let mut refused = TestClient::fake(vec![
        ("relay:observe", Err("Cloudflare relay denied: delivery_never_committed")),
        ("relay:whoami", Ok(json!({"owner":recipient.device.owner,"deviceId":recipient.device.device_id}))),
    ]);
    refused.observation_rejection = Some((403, "delivery_never_committed"));
    assert_eq!(rt.block_on(publish_fixture(&mut refused, &recipient, &other)).unwrap(), StageOutcome::Refused);
    assert!(!other.exists());
    assert_eq!(inbox::pending("recipient", None).len(), 1);
}

#[test]
fn round_twelve_pickup_preserves_unreadable_inbox_and_ack() {
    if !crate::test_support::isolated("relay::tests::round_twelve_pickup_preserves_unreadable_inbox_and_ack") {
        return;
    }
    let (_home, recipient, stage, _) = publication_fixture();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    let id = inbox::read("recipient")[0]["id"].as_str().unwrap().to_owned();
    inbox::claim_pending(inbox::Recipient::new("recipient", "claude"), &[&id]).unwrap();
    let target = inbox::path("recipient").unwrap();
    let done = inbox::done_path("recipient");
    let fresh = inbox::post("recipient", "fresh local row", "", "message", "", 0, "", "", None).unwrap();
    let fresh_id = fresh["id"].as_str().unwrap();
    let original = fs::read(&target).unwrap();
    let mut corrupt = b"\"\xff\"\n".to_vec();
    corrupt.extend_from_slice(&original);
    crate::storage::save(&target, &corrupt).unwrap();

    let picked_up = inbox::take("recipient");
    assert!(picked_up.contains("fresh local row"), "{picked_up:?}");
    assert_eq!(fs::read(&target).unwrap(), corrupt);
    assert_eq!(fs::read_to_string(&done).unwrap(), format!("{id}\n{fresh_id}\n"));
    let error = inbox::post("recipient", "another row", "", "message", "", 0, "", "", None).unwrap_err();
    assert!(error.message.contains(&*target.to_string_lossy()), "{error}");
    assert!(error.message.contains("invalid UTF-8 on line 1"), "{error}");
    assert_eq!(fs::read(&target).unwrap(), corrupt);

    crate::storage::save(&target, &original).unwrap();
    assert!(inbox::take("recipient").is_empty(), "repair must preserve both claims");
}

#[test]
fn round_thirteen_relay_aliases_reuse_the_claimed_row() {
    if !crate::test_support::isolated("relay::tests::round_thirteen_relay_aliases_reuse_the_claimed_row") {
        return;
    }
    std::env::remove_var("EVERETT_AUTH_RELAY_ALIASES");
    let (_home, recipient, stage, envelope) = publication_fixture();
    let origin_a = crate::cloudflare_auth::PUBLIC_RELAY;
    let origin_b = crate::cloudflare_auth::PUBLIC_ISSUER;
    let attestation = read_staged(&stage).unwrap().attestation();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client_a = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:observe", Ok(json!({}))),
    ]);
    client_a.origin = origin_a.into();
    write(&stage, &Staged::new(&envelope, &attestation, origin_a)).unwrap();
    assert_eq!(rt.block_on(publish_fixture(&mut client_a, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    let original = inbox::read("recipient").pop().unwrap();
    assert_eq!(original["relay_origin"], origin_a);
    let id = original["id"].as_str().unwrap();
    inbox::claim_pending(inbox::Recipient::new("recipient", "claude"), &[id]).unwrap();
    assert!(rt.block_on(reconcile(
        &mut client_a, &recipient, &mut RejectedCache::new(), &mut ReconcileCache::default(),
    )).unwrap());
    assert_eq!(client_a.calls[1].1["state"], "claimed");

    let retry_through_aliases = |expected: &serde_json::Map<String, Value>| {
        for origin in [origin_b, origin_a] {
            let mut retry = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
            retry.origin = origin.into();
            write(&stage, &Staged::new(&envelope, &attestation, origin)).unwrap();
            assert_eq!(
                rt.block_on(publish_fixture(&mut retry, &recipient, &stage)).unwrap(),
                StageOutcome::Settled,
            );
            assert!(!stage.exists());
            assert_eq!(inbox::read("recipient"), std::slice::from_ref(expected));
            assert!(inbox::pending("recipient", None).is_empty());
        }
    };
    retry_through_aliases(&original);
    assert_eq!(id, origin_message_id(origin_a, &local_message_id(&envelope)));

    // Exercise an existing ID hashed with the other alias URL as well.
    let old_id = origin_message_id(origin_b, &local_message_id(&envelope));
    assert_ne!(id, old_id);
    let mut old_row = original;
    old_row["id"] = json!(old_id);
    let target = inbox::path("recipient").unwrap();
    let line = serde_json::to_string(&old_row).unwrap() + "\n";
    crate::storage::save(&target, line.as_bytes()).unwrap();
    inbox::mark_done("recipient", &[&old_id]);
    retry_through_aliases(&old_row);
}

#[test]
fn round_fourteen_alias_removal_preserves_the_same_origin_claim() {
    if !crate::test_support::isolated("relay::tests::round_fourteen_alias_removal_preserves_the_same_origin_claim") {
        return;
    }
    std::env::remove_var("EVERETT_AUTH_RELAY_ALIASES");
    let (_home, recipient, stage, envelope) = publication_fixture();
    let origin = crate::cloudflare_auth::PUBLIC_RELAY;
    let attestation = read_staged(&stage).unwrap().attestation();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:observe", Ok(json!({}))),
    ]);
    client.origin = origin.into();
    write(&stage, &Staged::new(&envelope, &attestation, origin)).unwrap();
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    let original = inbox::read("recipient");
    inbox::claim_pending(inbox::Recipient::new("recipient", "claude"), &[original[0]["id"].as_str().unwrap()]).unwrap();

    std::env::set_var("EVERETT_AUTH_RELAY_ALIASES", "https://private.example");
    write(&stage, &Staged::new(&envelope, &attestation, origin)).unwrap();
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    assert!(!stage.exists());
    assert!(inbox::pending("recipient", None).is_empty(), "retry became pending again after the alias edit");
    assert_eq!(inbox::read("recipient"), original);
}

#[test]
fn round_twelve_same_envelope_from_two_origins_has_independent_claims() {
    if !crate::test_support::isolated("relay::tests::round_twelve_same_envelope_from_two_origins_has_independent_claims") {
        return;
    }
    let (_home, recipient, stage_a, envelope) = publication_fixture();
    let origin_b = "https://other-relay.example";
    let stage_b = stage_path(stage_a.parent().unwrap(), origin_b, &envelope);
    let attestation = read_staged(&stage_a).unwrap().attestation();
    write(&stage_b, &Staged::new(&envelope, &attestation, origin_b)).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client_a = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:observe", Ok(json!({}))),
    ]);
    let mut client_b = TestClient::fake(vec![
        ("relay:observe", Ok(json!({}))),
        ("relay:observe", Ok(json!({}))),
    ]);
    client_b.origin = origin_b.into();
    assert_eq!(rt.block_on(publish_fixture(&mut client_a, &recipient, &stage_a)).unwrap(), StageOutcome::Settled);
    let id_a = inbox::read("recipient")[0]["id"].as_str().unwrap().to_owned();
    inbox::claim_pending(inbox::Recipient::new("recipient", "claude"), &[&id_a]).unwrap();
    assert_eq!(rt.block_on(publish_fixture(&mut client_b, &recipient, &stage_b)).unwrap(), StageOutcome::Settled);
    assert!(!stage_b.exists());
    let pending = inbox::pending("recipient", None);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["relay_origin"], origin_b);
    assert_ne!(pending[0]["id"], id_a);
    let mut cache = ReconcileCache::default();
    let mut rejected = RejectedCache::new();
    assert!(!rt.block_on(reconcile(&mut client_b, &recipient, &mut rejected, &mut cache)).unwrap());
    assert!(rt.block_on(reconcile(&mut client_a, &recipient, &mut rejected, &mut cache)).unwrap());
    assert_eq!(client_b.calls.len(), 1, "relay B inherited relay A's claim");
    let id_b = pending[0]["id"].as_str().unwrap();
    inbox::claim_pending(inbox::Recipient::new("recipient", "claude"), &[id_b]).unwrap();
    assert!(rt.block_on(reconcile(&mut client_b, &recipient, &mut rejected, &mut cache)).unwrap());
    assert_eq!(client_b.calls[1].1["messageId"], envelope.message_id);
    assert_eq!(inbox::done_ids("recipient"), [id_a, id_b.to_owned()].into_iter().collect());

    // Recreate a pre-upgrade row and prove its acknowledgement still applies on A.
    let target = inbox::path("recipient").unwrap();
    let mut legacy = inbox::read("recipient").remove(0);
    let legacy_id = local_message_id(&envelope);
    legacy["id"] = json!(legacy_id);
    crate::storage::save(&target, &serde_json::to_vec(&legacy).unwrap()).unwrap();
    inbox::mark_done("recipient", &[&legacy_id]);
    write(&stage_a, &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN)).unwrap();
    let mut retry = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt.block_on(publish_fixture(&mut retry, &recipient, &stage_a)).unwrap(), StageOutcome::Settled);
    let rows = inbox::read("recipient");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], legacy_id);
    assert!(inbox::pending("recipient", None).is_empty());
    write(&stage_b, &Staged::new(&envelope, &attestation, origin_b)).unwrap();
    let mut other = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    other.origin = origin_b.into();
    assert_eq!(rt.block_on(publish_fixture(&mut other, &recipient, &stage_b)).unwrap(), StageOutcome::Settled);
    assert_eq!(inbox::read("recipient").len(), 2, "origin B reused A's legacy row");
}

#[test]
fn round_twelve_reply_reuses_ciphertext_after_origin_and_card_changes() {
    if !crate::test_support::isolated("relay::tests::round_twelve_reply_reuses_ciphertext_after_origin_and_card_changes") {
        return;
    }
    let (_home, recipient, stage, _) = publication_fixture();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap();
    let original = inbox::read("recipient").pop().unwrap();
    let mut who: Map<String, Value> = serde_json::from_value(json!({
        "sender":"recipient","from_harness":"claude","from_card":"initial card"
    })).unwrap();
    let text = "The same reply";
    *NATIVE_SCRIPT.lock().unwrap() = vec![("relay:enqueue", Err("interrupted reply"))].into();
    assert!(retain_reply(&original, text, &who, inbox::Recipient::sender(&who), 2).is_err());
    let paths = crate::paths::glob(&root().join("outgoing"), "*.json");
    assert_eq!(paths.len(), 1);
    let initial: Outgoing = read(&paths[0]).unwrap();
    assert!(!initial.posted);
    std::env::set_var("EVERETT_AUTH_BASE_URL", "https://other-relay.example");
    assert!(retain_reply(&original, text, &who, inbox::Recipient::sender(&who), 2).is_err());
    std::env::remove_var("EVERETT_AUTH_BASE_URL");
    who["from_card"] = json!("updated card");
    assert!(retain_reply(&original, "changed reply", &who, inbox::Recipient::sender(&who), 2).is_err());
    let mut other_caller = who.clone();
    other_caller["sender"] = json!("other session");
    assert!(retain_reply(&original, text, &other_caller, inbox::Recipient::sender(&other_caller), 2).is_err());
    *NATIVE_SCRIPT.lock().unwrap() = vec![
        ("relay:enqueue", Ok(json!({"state":"queued"}))),
        ("relay:observe", Ok(json!({}))),
    ].into();
    let reply = retain_reply(&original, text, &who, inbox::Recipient::sender(&who), 2).unwrap();
    assert_eq!(reply["message_id"], initial.envelope.message_id);
    let saved: Outgoing = read(&paths[0]).unwrap();
    assert!(saved.posted);
    assert_eq!(saved.envelope, initial.envelope);
    let calls = NATIVE_CALLS.lock().unwrap();
    assert_eq!(calls[0], calls[1], "retry sent a different encrypted envelope");
    assert_eq!(calls.len(), 3);
}

#[test]
fn round_twelve_one_unreachable_sender_cannot_spend_the_drain() {
    if !crate::test_support::isolated("relay::tests::round_twelve_one_unreachable_sender_cannot_spend_the_drain") {
        return;
    }
    check_wake_batch(OlderWakeJobs::UnreachableFlood);
}

#[test]
fn round_twelve_publication_reuses_validation_until_inbox_changes() {
    if !crate::test_support::isolated("relay::tests::round_twelve_publication_reuses_validation_until_inbox_changes") {
        return;
    }
    let (_home, recipient, stage, _) = publication_fixture();
    let (sender, _) = cross_org_devices();
    let attestation = read_staged(&stage).unwrap().attestation();
    let rt = tokio::runtime::Runtime::new().unwrap();
    inbox::PUBLICATION_ROWS_PARSED.set(0);
    for _ in 0..16 {
        let envelope = cross_org_envelope(&sender, &recipient, "recipient", &grant());
        write(&stage, &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN)).unwrap();
        let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
        assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    }
    assert_eq!(inbox::pending("recipient", None).len(), 16);
    assert!(inbox::PUBLICATION_ROWS_PARSED.get() <= 16, "16 appends parsed {} old rows", inbox::PUBLICATION_ROWS_PARSED.get());

    let path = inbox::path("recipient").unwrap();
    let original = fs::read(&path).unwrap();
    let mut corrupt = original.clone();
    // Change a byte after the first valid row, without changing file length.
    let last_row = original[..original.len() - 1].iter().rposition(|&byte| byte == b'\n').unwrap() + 1;
    corrupt[last_row] = 0xff;
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    crate::storage::save(&path, &corrupt).unwrap();
    fs::File::options().write(true).open(&path).unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
    let envelope = cross_org_envelope(&sender, &recipient, "recipient", &grant());
    write(&stage, &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN)).unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Deferred);
    assert_eq!(fs::read(&path).unwrap(), corrupt);
    crate::storage::save(&path, &original).unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Settled);
    assert_eq!(inbox::pending("recipient", None).len(), 17);

    let original = fs::read(&path).unwrap();
    let before = fs::metadata(&path).unwrap();
    let modified = before.modified().unwrap();
    let mut file = fs::File::options().write(true).open(&path).unwrap();
    use std::io::{Seek, SeekFrom, Write};
    file.seek(SeekFrom::Start(last_row as u64)).unwrap();
    file.write_all(&[0xff]).unwrap();
    file.sync_all().unwrap();
    file.set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
    drop(file);
    let metadata = fs::metadata(&path).unwrap();
    assert_eq!(metadata.modified().unwrap(), modified);
    assert_eq!(metadata.len(), original.len() as u64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!((metadata.dev(), metadata.ino()), (before.dev(), before.ino()));
        assert_ne!((metadata.ctime(), metadata.ctime_nsec()), (before.ctime(), before.ctime_nsec()));
    }
    let mut corrupt = original;
    corrupt[last_row] = 0xff;
    write(&stage, &Staged::new(&envelope, &attestation, FIXTURE_ORIGIN)).unwrap();
    let mut client = TestClient::fake(vec![("relay:observe", Ok(json!({})))]);
    assert_eq!(rt.block_on(publish_fixture(&mut client, &recipient, &stage)).unwrap(), StageOutcome::Deferred);
    assert!(stage.exists());
    assert_eq!(fs::read(&path).unwrap(), corrupt);
}
