import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createRequire } from 'node:module';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chacha20poly1305 } from '@noble/ciphers/chacha';
import { ed25519, x25519 } from '@noble/curves/ed25519';
import { hkdf } from '@noble/hashes/hkdf';
import { sha256 } from '@noble/hashes/sha256';

const packageRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = resolve(packageRoot, '..');
const previousSourceCommit = '8b7545d6cb4e0d34146579fa0857cc06a4d9b49d';
const encoder = new TextEncoder();
const secret = n => new Uint8Array(32).fill(n);
const sign = (data, n) => Buffer.from(ed25519.sign(data, secret(n))).toString('hex');

function toolchain(root) {
  const packageRequire = createRequire(resolve(root, 'package.json'));
  const wrangler = packageRequire.resolve('wrangler/package.json');
  const wranglerRequire = createRequire(wrangler);
  return {
    build: wranglerRequire('esbuild').build,
    ...wranglerRequire('miniflare'),
  };
}

const currentToolchain = toolchain(packageRoot);
const { Miniflare, Log, LogLevel, convertV4MiniflareOptions } = currentToolchain;

async function archivePreviousCloudflare() {
  try {
    execFileSync('git', ['cat-file', '-e', `${previousSourceCommit}^{commit}`], { cwd: repoRoot, stdio: 'ignore' });
  } catch (error) {
    if (error.code === 'ENOENT') throw error;
    throw new Error([
      `Pinned prior source commit ${previousSourceCommit} is missing from local Git history.`,
      'This fixture does not fetch history automatically.',
      `From the repository root, run: git fetch --no-tags --depth=1 origin ${previousSourceCommit}`,
      'Then from cloudflare/, run: npm run test:mixed-version',
    ].join('\n'));
  }

  const extractionRoot = await mkdtemp(join(tmpdir(), 'everett-pinned-prior-'));
  try {
    const archive = execFileSync('git', ['archive', '--format=tar', previousSourceCommit, 'cloudflare'], {
      cwd: repoRoot,
      maxBuffer: 64 * 1024 * 1024,
    });
    execFileSync('tar', ['-xf', '-', '-C', extractionRoot], {
      cwd: repoRoot,
      input: archive,
      maxBuffer: 64 * 1024 * 1024,
    });
    const packageRoot = resolve(extractionRoot, 'cloudflare');
    execFileSync('npm', ['ci', '--no-audit', '--no-fund'], { cwd: packageRoot, stdio: 'inherit' });
    console.log('pinned prior Cloudflare dependencies installed from its archived package-lock.json');
    return {
      packageRoot,
      dispose: () => rm(extractionRoot, { recursive: true, force: true }),
    };
  } catch (error) {
    await rm(extractionRoot, { recursive: true, force: true });
    throw error;
  }
}

async function bundleWorker(entryPoint, dependencyRoot) {
  return toolchain(dependencyRoot).build({
    entryPoints: [entryPoint],
    bundle: true,
    write: false,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    external: ['cloudflare:workers'],
    nodePaths: [resolve(dependencyRoot, 'node_modules')],
    logLevel: 'silent',
  });
}

async function protocolModule(previousPackageRoot) {
  const result = await toolchain(previousPackageRoot).build({
    entryPoints: [resolve(previousPackageRoot, 'src/protocol.ts')],
    bundle: true,
    write: false,
    format: 'esm',
    platform: 'node',
    target: 'node24',
    nodePaths: [resolve(previousPackageRoot, 'node_modules')],
    logLevel: 'silent',
  });
  return import(`data:text/javascript;base64,${Buffer.from(result.outputFiles[0].text).toString('base64')}`);
}

function makeMiniflare(script, persistencePath, principals, bindings = {}) {
  return new Miniflare(convertV4MiniflareOptions({
    host: '127.0.0.1',
    port: 0,
    modules: true,
    script,
    compatibilityDate: '2026-10-21',
    log: new Log(LogLevel.NONE),
    durableObjects: {
      OWNERS: { className: 'OwnerRelay', useSQLite: true },
      ADDRESSES: { className: 'AddressDirectory', useSQLite: true },
    },
    serviceBindings: {
      AUTHENTICATOR: request => {
        const authorization = request.headers.get('Authorization') ?? '';
        const token = authorization.startsWith('Bearer ') ? authorization.slice(7) : '';
        const principal = principals.get(token);
        return principal ? Response.json(principal) : new Response(null, { status: 401 });
      },
    },
    bindings,
    resourcePersistencePath: persistencePath,
  }));
}

async function workerCall(miniflare, agent, operation, args = {}) {
  const response = await miniflare.dispatchFetch(`https://everett.test/v2/relay/${operation}`, {
    method: 'POST',
    headers: { Authorization: `Bearer ${agent.token}`, 'Content-Type': 'application/json' },
    body: JSON.stringify(args),
  });
  const body = await response.json();
  return response.ok
    ? { ok: true, value: body.result }
    : { ok: false, error: body.error, status: response.status };
}

async function workerValue(miniflare, agent, operation, args = {}) {
  const result = await workerCall(miniflare, agent, operation, args);
  assert.equal(result.ok, true, `${operation}: ${result.error ?? 'worker request failed'}`);
  return result.value;
}

async function receiveCrossOwnerValue(stub, envelope, device) {
  const result = await stub.receiveCrossOwnerEnvelope(envelope, device);
  assert.equal(result.ok, true);
  return { messageId: result.value.messageId, state: result.value.state };
}

async function makeAgent(miniflare, principals, protocol, org, subject, n) {
  const identity = { issuer: 'https://issuer.example/', subject, org };
  const owner = protocol.namespace(identity);
  const owners = await miniflare.getDurableObjectNamespace('OWNERS');
  const stub = owners.get(owners.idFromName(owner));
  const enrolled = await stub.enroll(identity, 'admin', crypto.randomUUID());
  assert.equal(enrolled.ok, true);
  const principal = {
    ...identity,
    agentId: enrolled.value.deviceId,
    role: 'admin',
    expiresAt: Date.now() + 3_600_000,
  };
  const token = `synthetic-${subject}-${org}`;
  principals.set(token, principal);
  const device = {
    owner,
    deviceId: principal.agentId,
    signingKey: protocol.hexString(ed25519.getPublicKey(secret(n))),
    encryptionKey: protocol.hexString(x25519.getPublicKey(secret(n + 1))),
    signature: '',
  };
  device.signature = sign(protocol.deviceBytes(device), n);
  await workerValue(miniflare, { p: principal, token }, 'register', { device });
  return { p: principal, d: device, n, token, stub };
}

function makeEnvelope(protocol, sender, recipient, overrides = {}) {
  const ephemeralSecret = crypto.getRandomValues(new Uint8Array(32));
  const nonce = crypto.getRandomValues(new Uint8Array(12));
  const envelope = {
    owner: protocol.namespace(sender.p),
    recipientOwner: protocol.namespace(recipient.p),
    grantId: null,
    fromDevice: sender.p.agentId,
    toDevice: recipient.p.agentId,
    messageId: crypto.randomUUID(),
    idempotencyKey: crypto.randomUUID(),
    parent: null,
    hop: 1,
    createdAt: Date.now(),
    expiresAt: Date.now() + 3_600_000,
    senderFingerprint: protocol.fingerprint(sender.d),
    recipientFingerprint: protocol.fingerprint(recipient.d),
    ephemeralKey: protocol.hexString(x25519.getPublicKey(ephemeralSecret)),
    nonce: protocol.hexString(nonce),
    ciphertext: '',
    signature: '',
    ...overrides,
  };
  const shared = x25519.getSharedSecret(ephemeralSecret, protocol.bytes(recipient.d.encryptionKey));
  const key = hkdf(sha256, shared, encoder.encode('everett-relay-v2'), protocol.aadBytes(envelope), 32);
  envelope.ciphertext = protocol.hexString(chacha20poly1305(key, nonce, protocol.aadBytes(envelope)).encrypt(
    protocol.encode({ kind: 'test', text: 'mixed Worker version recovery' }),
  ));
  envelope.signature = sign(protocol.envelopeBytes(envelope), sender.n);
  return envelope;
}

function observation(protocol, recipient, envelope, state) {
  const value = {
    deviceId: recipient.p.agentId,
    senderOwner: envelope.owner,
    messageId: envelope.messageId,
    state,
    at: Date.now(),
    signature: '',
  };
  value.signature = sign(protocol.observationBytes(protocol.namespace(recipient.p), value), recipient.n);
  return value;
}

async function createWorkerVersions(previousPackageRoot) {
  const [previousLock, currentLock] = await Promise.all([
    readFile(resolve(previousPackageRoot, 'package-lock.json')),
    readFile(resolve(packageRoot, 'package-lock.json')),
  ]);
  const lockIdentity = lock => createHash('sha256').update(lock).digest('hex');
  console.log(`Worker dependency lock SHA-256: prior=${lockIdentity(previousLock)} current=${lockIdentity(currentLock)}`);
  const previous = await bundleWorker(resolve(previousPackageRoot, 'src/index.ts'), previousPackageRoot);
  const current = await bundleWorker(resolve(packageRoot, 'src/index.ts'), packageRoot);
  return { previous: previous.outputFiles[0].text, current: current.outputFiles[0].text };
}

async function mixedVersionRecovery(versions, protocol) {
  const persistencePath = await mkdtemp(join(tmpdir(), 'everett-mixed-worker-'));
  const principals = new Map();
  let miniflare;
  try {
    miniflare = makeMiniflare(versions.previous, persistencePath, principals);
    await miniflare.ready;
    const alice = await makeAgent(miniflare, principals, protocol, 'mixed-alice', 'alice', 11);
    const bob = await makeAgent(miniflare, principals, protocol, 'mixed-bob', 'bob', 21);
    const address = `mixed${crypto.randomUUID().replaceAll('-', '').slice(0, 8)}@example`;
    await workerValue(miniflare, bob, 'registerInbox', { address, harness: 'claude', session: 'mixed-version' });
    const grant = await workerValue(miniflare, bob, 'grantInbox', {
      address, senderOwner: protocol.namespace(alice.p), senderDeviceId: alice.p.agentId,
    });
    const request = makeEnvelope(protocol, alice, bob, { grantId: grant.grantId, idempotencyKey: 'upgrade-retry' });
    assert.deepEqual(await workerCall(miniflare, alice, 'enqueue', { envelope: request }), {
      ok: true, value: { messageId: request.messageId, state: 'queued' },
    });

    await miniflare.dispose();
    miniflare = makeMiniflare(versions.current, persistencePath, principals);
    await miniflare.ready;
    assert.deepEqual(await workerCall(miniflare, alice, 'enqueue', { envelope: request }), {
      ok: true, value: { messageId: request.messageId, state: 'queued' },
    });
    let pending = await workerValue(miniflare, bob, 'pending', { deviceId: bob.p.agentId });
    assert.deepEqual(pending.envelopes.map(item => item.envelope.messageId), [request.messageId]);
    await workerValue(miniflare, bob, 'observe', observation(protocol, bob, request, 'delivered'));
    const claim = observation(protocol, bob, request, 'claimed');
    await workerValue(miniflare, bob, 'observe', claim);
    assert.equal((await workerValue(miniflare, alice, 'status', {
      fromDevice: alice.p.agentId, messageId: request.messageId,
    })).state, 'claimed');

    const reply = makeEnvelope(protocol, bob, alice, {
      grantId: grant.grantId,
      parent: { owner: request.owner, messageId: request.messageId },
      hop: 2,
      idempotencyKey: 'mixed-reply',
    });
    assert.deepEqual(await workerCall(miniflare, bob, 'enqueue', { envelope: reply }), {
      ok: true, value: { messageId: reply.messageId, state: 'queued' },
    });
    await miniflare.dispose();

    miniflare = makeMiniflare(versions.previous, persistencePath, principals);
    await miniflare.ready;
    assert.equal((await workerValue(miniflare, alice, 'enqueue', { envelope: request })).state, 'claimed');
    assert.equal((await workerValue(miniflare, bob, 'enqueue', { envelope: reply })).state, 'queued');
    pending = await workerValue(miniflare, alice, 'pending', { deviceId: alice.p.agentId });
    assert.deepEqual(pending.envelopes.map(item => item.envelope.messageId), [reply.messageId]);
    await workerValue(miniflare, alice, 'observe', observation(protocol, alice, reply, 'delivered'));
    assert.equal((await workerValue(miniflare, bob, 'status', {
      fromDevice: bob.p.agentId, messageId: reply.messageId,
    })).state, 'delivered');
    assert.equal((await workerValue(miniflare, bob, 'enqueue', { envelope: reply })).state, 'delivered');
  } finally {
    if (miniflare) await miniflare.dispose();
    await rm(persistencePath, { recursive: true, force: true });
  }
}

function agentWithDeviceId(protocol, agent, deviceId) {
  const device = { ...agent.d, deviceId, signature: '' };
  device.signature = sign(protocol.deviceBytes(device), agent.n);
  return { ...agent, p: { ...agent.p, agentId: deviceId }, d: device };
}

async function scopedWriteRollback(versions, protocol) {
  const persistencePath = await mkdtemp(join(tmpdir(), 'everett-scoped-rollback-'));
  const principals = new Map();
  let miniflare;
  try {
    miniflare = makeMiniflare(versions.current, persistencePath, principals, { SCOPED_IDEMPOTENCY_WRITES: 'enabled' });
    await miniflare.ready;
    const alice = await makeAgent(miniflare, principals, protocol, 'scoped-alice', 'alice', 51);
    const carol = await makeAgent(miniflare, principals, protocol, 'scoped-carol', 'carol', 61);
    const bob = await makeAgent(miniflare, principals, protocol, 'scoped-bob', 'bob', 71);
    const sharedDeviceId = `device-${crypto.randomUUID()}`;
    const aliceSender = agentWithDeviceId(protocol, alice, sharedDeviceId);
    const carolSender = agentWithDeviceId(protocol, carol, sharedDeviceId);
    const address = `scope${crypto.randomUUID().replaceAll('-', '').slice(0, 8)}@example`;
    await workerValue(miniflare, bob, 'registerInbox', { address, harness: 'claude', session: 'scoped-rollback' });
    const aliceSharedGrant = await workerValue(miniflare, bob, 'grantInbox', {
      address, senderOwner: protocol.namespace(alice.p), senderDeviceId: sharedDeviceId,
    });
    const carolGrant = await workerValue(miniflare, bob, 'grantInbox', {
      address, senderOwner: protocol.namespace(carol.p), senderDeviceId: sharedDeviceId,
    });
    const aliceGrant = await workerValue(miniflare, bob, 'grantInbox', {
      address, senderOwner: protocol.namespace(alice.p), senderDeviceId: alice.p.agentId,
    });
    const aliceRequest = makeEnvelope(protocol, aliceSender, bob, {
      grantId: aliceSharedGrant.grantId,
      idempotencyKey: 'scoped-shared-retry',
    });
    const carolRequest = makeEnvelope(protocol, carolSender, bob, {
      grantId: carolGrant.grantId,
      idempotencyKey: 'scoped-shared-retry',
    });
    assert.deepEqual(await receiveCrossOwnerValue(bob.stub, aliceRequest, aliceSender.d), {
      messageId: aliceRequest.messageId, state: 'queued',
    });
    assert.deepEqual(await receiveCrossOwnerValue(bob.stub, carolRequest, carolSender.d), {
      messageId: carolRequest.messageId, state: 'queued',
    });

    const deliveredRequest = makeEnvelope(protocol, alice, bob, {
      grantId: aliceGrant.grantId,
      idempotencyKey: 'scoped-delivery-retry',
    });
    assert.deepEqual(await workerCall(miniflare, alice, 'enqueue', { envelope: deliveredRequest }), {
      ok: true, value: { messageId: deliveredRequest.messageId, state: 'queued' },
    });
    let pending = await workerValue(miniflare, bob, 'pending', { deviceId: bob.p.agentId });
    assert.deepEqual(pending.envelopes.map(item => item.envelope.messageId), [deliveredRequest.messageId]);

    await workerValue(miniflare, bob, 'observe', observation(protocol, bob, deliveredRequest, 'delivered'));
    await workerValue(miniflare, bob, 'observe', observation(protocol, bob, deliveredRequest, 'claimed'));
    assert.equal((await workerValue(miniflare, alice, 'status', {
      fromDevice: alice.p.agentId, messageId: deliveredRequest.messageId,
    })).state, 'claimed');

    const reply = makeEnvelope(protocol, bob, alice, {
      grantId: aliceGrant.grantId,
      parent: { owner: deliveredRequest.owner, messageId: deliveredRequest.messageId },
      hop: 2,
      idempotencyKey: 'scoped-reply',
    });
    assert.deepEqual(await workerCall(miniflare, bob, 'enqueue', { envelope: reply }), {
      ok: true, value: { messageId: reply.messageId, state: 'queued' },
    });

    await miniflare.dispose();
    miniflare = makeMiniflare(versions.current, persistencePath, principals);
    await miniflare.ready;
    const owners = await miniflare.getDurableObjectNamespace('OWNERS');
    const bobStub = owners.get(owners.idFromName(protocol.namespace(bob.p)));
    assert.deepEqual(await receiveCrossOwnerValue(bobStub, aliceRequest, aliceSender.d), {
      messageId: aliceRequest.messageId, state: 'queued',
    });
    assert.deepEqual(await receiveCrossOwnerValue(bobStub, carolRequest, carolSender.d), {
      messageId: carolRequest.messageId, state: 'queued',
    });
    assert.equal((await workerValue(miniflare, alice, 'status', {
      fromDevice: alice.p.agentId, messageId: deliveredRequest.messageId,
    })).state, 'claimed');
    assert.equal((await workerValue(miniflare, alice, 'enqueue', { envelope: deliveredRequest })).state, 'claimed');
    pending = await workerValue(miniflare, alice, 'pending', { deviceId: alice.p.agentId });
    assert.deepEqual(pending.envelopes.map(item => item.envelope.messageId), [reply.messageId]);
    await workerValue(miniflare, alice, 'observe', observation(protocol, alice, reply, 'delivered'));
    await workerValue(miniflare, alice, 'observe', observation(protocol, alice, reply, 'claimed'));
    assert.equal((await workerValue(miniflare, bob, 'status', {
      fromDevice: bob.p.agentId, messageId: reply.messageId,
    })).state, 'claimed');
    assert.equal((await workerValue(miniflare, bob, 'enqueue', { envelope: reply })).state, 'claimed');
    pending = await workerValue(miniflare, bob, 'pending', { deviceId: bob.p.agentId });
    assert.deepEqual(pending.envelopes, []);
    pending = await workerValue(miniflare, alice, 'pending', { deviceId: alice.p.agentId });
    assert.deepEqual(pending.envelopes, []);
  } finally {
    if (miniflare) await miniflare.dispose();
    await rm(persistencePath, { recursive: true, force: true });
  }
}

const previousSource = await archivePreviousCloudflare();
try {
  const versions = await createWorkerVersions(previousSource.packageRoot);
  const protocol = await protocolModule(previousSource.packageRoot);
  await mixedVersionRecovery(versions, protocol);
  await scopedWriteRollback(versions, protocol);
} finally {
  await previousSource.dispose();
}
console.log(`mixed Worker recovery passed with pinned prior source ${previousSourceCommit}`);
console.log('scoped-write rollback passed: enabled -> default dual-read on persisted storage; owner isolation, receipts, and reply recovered');
