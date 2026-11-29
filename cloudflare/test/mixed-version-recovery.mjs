import assert from 'node:assert/strict';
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

const require = createRequire(import.meta.url);
const packageRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const wrangler = require.resolve('wrangler/package.json');
const wranglerRequire = createRequire(wrangler);
const { build } = wranglerRequire('esbuild');
const { Miniflare, Log, LogLevel, convertV4MiniflareOptions } = wranglerRequire('miniflare');
const previousOwnerRelayHash = 'b620c9863b54f65a4635794b85c9e6d65b1c16c0cc83620757d106272f868919';
const previousIndexHash = '576f4bbb02cc58f77ba5eb623ed374ad6a6785b1134ad76e5a027d77fe7f714a';
const encoder = new TextEncoder();
const secret = n => new Uint8Array(32).fill(n);
const sign = (data, n) => Buffer.from(ed25519.sign(data, secret(n))).toString('hex');

function hash(value) {
  return createHash('sha256').update(value).digest('hex');
}

function replaceExactly(source, before, after, expected = 1) {
  const count = source.split(before).length - 1;
  assert.equal(count, expected, `legacy Worker transform expected ${expected} matches, found ${count}`);
  return source.split(before).join(after);
}

function previousOwnerRelay(source) {
  source = replaceExactly(source, "const scopedIdempotencyKey = (owner: string, key: string) => JSON.stringify([owner, key]);\n", '');
  source = replaceExactly(source, '  SCOPED_IDEMPOTENCY_WRITES?: string;\n', '');
  source = replaceExactly(source, '  #scopedIdempotencyWrites: boolean;\n\n', '');
  source = replaceExactly(source, "    this.#scopedIdempotencyWrites = env.SCOPED_IDEMPOTENCY_WRITES === 'enabled';\n", '');

  const methodsStart = source.indexOf('  #storedIdempotencyKey(');
  const methodsEnd = source.indexOf('  async fetch(request: Request): Promise<Response> {', methodsStart);
  assert.ok(methodsStart >= 0 && methodsEnd > methodsStart, 'legacy Worker methods are present');
  source = source.slice(0, methodsStart) + '\n' + source.slice(methodsEnd);

  source = replaceExactly(
    source,
    'const old = this.#idempotentAttempt(e.owner, e.fromDevice, e.idempotencyKey);',
    "const old = this.#row<Attempt>('SELECT * FROM attempts WHERE from_device=? AND idempotency_key=?', e.fromDevice, e.idempotencyKey);",
  );
  source = replaceExactly(
    source,
    'const old = this.#idempotentAttempt(owner, p.agentId, e.idempotencyKey);',
    "const old = this.#row<Attempt>('SELECT * FROM attempts WHERE from_device=? AND idempotency_key=?', p.agentId, e.idempotencyKey);",
    2,
  );
  source = replaceExactly(source, 'this.#storedIdempotencyKey(e.owner, e.idempotencyKey)', 'e.idempotencyKey');
  source = replaceExactly(source, 'this.#storedIdempotencyKey(owner, e.idempotencyKey)', 'e.idempotencyKey', 2);
  source = replaceExactly(
    source,
    'e.messageId, p.agentId, e.idempotencyKey,\n        requestDigest,',
    'e.messageId, p.agentId, e.idempotencyKey, requestDigest,',
  );
  return source;
}

async function bundleWorker(plugins = []) {
  return build({
    entryPoints: [resolve(packageRoot, 'src/index.ts')],
    bundle: true,
    write: false,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    external: ['cloudflare:workers'],
    plugins,
    logLevel: 'silent',
  });
}

async function protocolModule() {
  const result = await build({
    entryPoints: [resolve(packageRoot, 'src/protocol.ts')],
    bundle: true,
    write: false,
    format: 'esm',
    platform: 'node',
    target: 'node24',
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

async function createWorkerVersions() {
  const current = await readFile(resolve(packageRoot, 'src/owner-relay.ts'), 'utf8');
  const old = previousOwnerRelay(current);
  assert.equal(hash(old), previousOwnerRelayHash, 'previous OwnerRelay snapshot matches origin/main');
  const index = await readFile(resolve(packageRoot, 'src/index.ts'), 'utf8');
  assert.equal(hash(index), previousIndexHash, 'Worker entrypoint matches origin/main');
  const currentBundle = await bundleWorker();
  let loadedPrevious = false;
  const previousBundle = await bundleWorker([{
    name: 'previous-owner-relay-snapshot',
    setup(builder) {
      builder.onLoad({ filter: /owner-relay\.ts$/ }, () => {
        loadedPrevious = true;
        return { contents: old, loader: 'ts' };
      });
    },
  }]);
  assert.equal(loadedPrevious, true, 'previous OwnerRelay source was bundled');
  return { current: currentBundle.outputFiles[0].text, previous: previousBundle.outputFiles[0].text };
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

const versions = await createWorkerVersions();
const protocol = await protocolModule();
await mixedVersionRecovery(versions, protocol);
console.log('mixed Worker recovery passed: previous -> current -> previous on persisted Durable Object storage; retry, receipt, reply, and rollback verified');
